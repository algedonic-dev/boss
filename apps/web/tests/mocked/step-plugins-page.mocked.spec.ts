import { isPageWrite } from './_smokeMocks';
// /engineering/registry/step-plugins — every control the page audit counted,
// pinned (page-audit 5ff999f8, step `test`).
//
// The audit's inventory (controls_md, measured 2026-09-23 against
// c49ed647): 6 tab links + one Kind link per plugin row, 0 buttons,
// 0 forms, 1 read (`GET /api/jobs/step-plugins`, no query), 0 writes.
// Before this spec the route was reached only by the three crawls:
// route-smoke paints it, interaction-crawl follows its links, and
// outage-crawl holds it in SILENT. Nothing asserted what a row says,
// how the rows are grouped and ordered, or what the header claims when
// the read fails.
//
// This spec first pinned the page as it was, including two filed
// defects, and one car closed both on 2026-09-24 by flipping the
// assertions named for them: gap 1 (backlog 7267f9ce), the failure line
// had no FAILURE_MARKER and no role=alert; gap 2 (backlog 044f55e4),
// under a failed read the header counted "0 active plugins across 0
// categories" — the same words the empty backend paints.
//
// The fixture is four of the twelve live rows (read 2026-09-23 through
// boss-api), listed out of order so the per-category sort is visible.
// Every live row is owned by `platform`; marketing-brief is given
// `marketing` here, because the page has a second Owner branch and no
// live row reaches it.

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
// The router reads a hosted page's address off the station tree
// (backlog 0bc2eb68); this spec reads it off the tree the floor serves.
const parseRoute = (path: string, search = '') => parseRouteAt(path, search, ADDRESSES);

const PAGE = '/engineering/registry/step-plugins';
const TITLE = 'Step UX plugins';

/// The page's one read, as StepPluginsPage.svelte spells it — anchored,
/// so the detail page's `/api/jobs/step-plugins/<kind>` is not it.
const PLUGINS = /\/api\/jobs\/step-plugins$/;

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const plugin = (
  kind: string,
  label: string,
  category: string,
  version: number,
  owning_team = 'platform',
) => ({
  kind,
  version,
  status: 'active',
  label,
  description: `${label} — description the page does not render`,
  category,
  metadata_schema: {},
  frontend_url: `${kind}.js`,
  owning_team,
  authoring_job_id: null,
  created_at: '2026-09-16T23:54:53.174029Z',
});

const ROWS = [
  plugin('sign-off', 'Sign off', 'coordination', 3),
  plugin('review-design', 'Review Design', 'platform', 1),
  plugin('answer-question', 'Answer a question', 'coordination', 1),
  plugin('marketing-brief', 'Marketing Brief', 'admin', 1, 'marketing'),
];

async function install(page: Page, rows: unknown = ROWS): Promise<void> {
  await installSmokeMocks(page);
  await page.route(PLUGINS, (r) => json(r, rows));
  await page.route(/\/api\/workflows$/, (r) => json(r, []));
  await page.route(/\/api\/jobs\/step-plugins\/[^/]+\/in-flight-count$/, (r) => {
    const kind = new URL(r.request().url()).pathname.split('/').at(-2)!;
    return json(r, {kind, in_flight: 0});
  });
}

/// The shell's own write: App.svelte posts one surface-open per
/// navigation (shell/surface-opens.ts), on every route alike. It is
/// chrome, not a control of this page, so the page's write count
/// excludes it — and only it.

/// Every non-GET the page issues, from the moment it is installed.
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

/// One table per category, top to bottom: [section title, kinds in order].
/// textContent, not innerText: the stylesheet upper-cases a section
/// title, and the words are the category code as the registry spells it.
async function sections(page: Page): Promise<Array<[string, string[]]>> {
  return page.locator('.catalog section.tab-section').evaluateAll((els) =>
    els.map(
      (s) =>
        [
          (s.querySelector('h3')?.textContent ?? '').trim(),
          [...s.querySelectorAll('tbody tr td:first-child')].map((td) => (td.textContent ?? '').trim()),
        ] as [string, string[]],
    ),
  );
}

/// Is `path` a catalogued route: the router serves it and the section it
/// lights is a ROUTE_CATALOG key. Read from nav-catalog.ts and
/// sections.ts, never from a second list here.
function catalogued(path: string): string | null {
  const section = sectionForRoute(parseRoute(path));
  return section in ROUTE_CATALOG ? section : null;
}

test.describe('/engineering/registry/step-plugins — the rows', () => {
  test('shows recorded creation and genuine authoring job without inventing missing provenance', async ({ page }) => {
    const author = '9ce24f0b-c784-424c-b4eb-197748d04d05';
    await install(page, [{...ROWS[0], authoring_job_id: author}, ROWS[1]]);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    const authored = page.locator('.catalog tbody tr').filter({hasText: 'sign-off'});
    const unknown = page.locator('.catalog tbody tr').filter({hasText: 'review-design'});
    await expect(authored.locator('td[data-provenance="created"]')).toHaveText('Sep 16, 2026');
    await expect(authored.locator('td[data-provenance="author"] a')).toHaveAttribute('href', new RegExp(author));
    await expect(unknown.locator('td[data-provenance="author"]')).toHaveText('Not recorded');
    await expect(unknown.locator('td[data-provenance="author"] a')).toHaveCount(0);
  });
  test('groups rows by category, sorts each by kind, and renders registry and usage columns', async ({ page }) => {
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const header = page.locator('header.exec-header');
    await expect(header.locator('.exec-eyebrow')).toHaveText('Platform · Step plugins');
    await expect(header.locator('p')).toHaveText('4 active plugins across 3 categories');

    await expect.poll(() => sections(page)).toEqual([
      ['admin', ['marketing-brief']],
      ['coordination', ['answer-question', 'sign-off']],
      ['platform', ['review-design']],
    ]);

    const heads = await page.locator('.catalog table').first().locator('thead th').allTextContents();
    expect(heads.map((h) => h.trim())).toEqual(['Kind', 'Label', 'Owner', 'Version', 'Frontend bundle', 'Active workflow steps', 'In flight (all packets)', 'Created', 'Authoring job']);

    const row = (kind: string) => page.locator('.catalog tbody tr').filter({ hasText: kind });
    await expect(row('sign-off').locator('td')).toHaveText(['sign-off', 'Sign off', 'system', '3', 'sign-off.js', 'None in active workflows', '0', 'Sep 16, 2026', 'Not recorded']);
    // The second Owner branch: a team that is not `platform` is named.
    await expect(row('marketing-brief').locator('td').nth(2)).toHaveText('marketing');
    // The bundle is text, not a link to /plugins/<url>.
    await expect(page.locator('.catalog a[href*="/plugins/"]')).toHaveCount(0);
    // Received and not rendered (gap 5, 9ce24f0b names provenance).
    await expect(page.getByText('description the page does not render')).toHaveCount(0);
  });

  test('one row says plugin and category in the singular', async ({ page }) => {
    await install(page, [ROWS[0]]);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    await expect(page.locator('header.exec-header p')).toHaveText('1 active plugin across 1 category');
  });
});

test.describe('/engineering/registry/step-plugins — the controls', () => {
  test('one registry read plus usage reads, no buttons, no forms, no writes', async ({ page }) => {
    const writes = watchWrites(page);
    const reads: string[] = [];
    page.on('request', (r) => {
      if (PLUGINS.test(new URL(r.url()).pathname)) reads.push(r.url());
    });
    await install(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    expect(await settledReads(page, () => reads.length, 1)).toBe(1);
    expect(new URL(reads[0]!).search, 'the page reads every category, unfiltered').toBe('');
    await expect(page.locator('.catalog button')).toHaveCount(0);
    await expect(page.locator('.catalog form')).toHaveCount(0);
    await expect(page.locator('.shell-sidebar .shell-nav button')).toHaveCount(0);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  // The Engineering sidebar's registry rows: the IT tab strip's eight
  // registry tabs until backlog 92bfcb04, rows of their host station
  // since (Credentials is the vault's).
  test('the registry rows land on catalogued routes, and back returns here', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    // Rules joined the registry beside Dispatcher (backlog 0a98d93f).
    const tabs = page.locator('.shell-sidebar a.shell-nav-item[href^="/engineering/registry"]');
    await expect(tabs).toHaveText(['Registry', 'Step plugins', 'Dispatcher rules', 'Subjects & Classes', 'Protocol drift', 'Agents', 'Rule authoring']);
    const hrefs = await tabs.evaluateAll((as) => as.map((a) => a.getAttribute('href') ?? ''));
    const catalogPaths = new Set(Object.values(ROUTE_CATALOG).map((r) => pagePath(r as NavItem, ADDRESSES) ?? `unplaced:${r.id}`));
    for (const h of hrefs) {
      expect(catalogPaths.has(h), `${h} is a ROUTE_CATALOG path`).toBe(true);
      expect(catalogued(h), `${h} lights a catalogued section`).not.toBeNull();
    }
    await expect(tabs.nth(1)).toHaveClass(/shell-nav-item-active/);
    await expect(tabs.nth(1)).toHaveAttribute('href', PAGE);

    for (const [i, h] of hrefs.entries()) {
      if (h === PAGE) continue;
      await tabs.nth(i).click();
      await expect(page).toHaveURL((u) => u.pathname === h);
      await page.goBack();
      await expect(page).toHaveURL((u) => u.pathname === PAGE);
      await expect(page.locator('h1').first()).toHaveText(TITLE);
      await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
    }
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('each Kind links to its catalogued detail page, and back returns here', async ({ page }) => {
    await install(page);
    const signOff = ROWS[0]!;
    await page.route(/\/api\/jobs\/step-plugins\/sign-off$/, (r) => json(r, signOff));
    await page.route(/\/api\/jobs\/step-plugins\/sign-off\/versions$/, (r) => json(r, [signOff]));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const links = page.locator('.catalog a');
    await expect(links).toHaveCount(ROWS.length);
    const hrefs = (await links.evaluateAll((as) => as.map((a) => a.getAttribute('href') ?? ''))).sort();
    expect(hrefs).toEqual(ROWS.map((p) => `${PAGE}/${p.kind}`).sort());
    for (const h of hrefs) {
      const route = parseRoute(h);
      expect(route.kind, h).toBe('systemStepPluginDetail');
      expect(catalogued(h), `${h} lights the Step plugins row`).toBe('system-step-plugins');
    }

    await page.getByRole('link', { name: 'sign-off', exact: true }).click();
    await expect(page).toHaveURL((u) => u.pathname === `${PAGE}/sign-off`);
    await expect(page.locator('h1').first()).toHaveText('Sign off');
    await page.goBack();
    await expect(page).toHaveURL((u) => u.pathname === PAGE);
    await expect(page.locator('h1').first()).toHaveText(TITLE);
    await expect(page.locator('.catalog tbody tr')).toHaveCount(ROWS.length);
  });
});

test.describe('/engineering/registry/step-plugins — empty and failed are never the same paint', () => {
  const EMPTY =
    'No plugins installed yet. Declare a row in infra/platform/step-plugins/ and add its JavaScript bundle. ' +
    'Land the car; boss-platform-workflow-seed publishes the row on the next start. ' +
    'See infra/step-plugins/README.md for the shape and delivery steps.';

  test('an empty registry says so, with no failure line and no tables', async ({ page }) => {
    await install(page, []);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.catalog p.empty')).toHaveText(EMPTY);
    await expect(page.locator('header.exec-header p')).toHaveText('0 active plugins across 0 categories');
    await expect(page.locator('.catalog table')).toHaveCount(0);
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
    await expect(page.getByText('Failed to load')).toHaveCount(0);
  });

  test('a failed read says "Failed to load" and never the empty-state copy', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(PLUGINS, (r) => r.fulfill({ status: 503, contentType: 'text/plain', body: 'jobs down' }));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const failure = page.locator('.catalog p.empty');
    await expect(failure).toHaveText('Failed to load: HTTP 503: jobs down');
    await expect(page.getByText('No plugins installed yet')).toHaveCount(0);
    await expect(page.locator('.catalog table')).toHaveCount(0);

    // GAP 1 (backlog 7267f9ce), closed: the failure line carries the
    // shared FAILURE_MARKER and role=alert, so outage-crawl asserts this
    // route instead of holding it in SILENT.
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(1);
    await expect(page.locator('.catalog [role=alert]')).toHaveCount(1);
    await expect(page.locator(`.catalog ${FAILURE_MARKER}[role=alert]`)).toHaveText(
      'Failed to load: HTTP 503: jobs down',
    );

    // GAP 2 (backlog 044f55e4), closed: a failed read leaves the count
    // unknown, and the header says so rather than counting nothing as
    // "0 active plugins across 0 categories" — the empty registry's
    // words, asserted by the test above.
    const subtitle = page.locator('header.exec-header p');
    await expect(subtitle).toHaveText('Plugin count unknown — the registry read failed');
    await expect(subtitle).not.toContainText(/\d/);
  });
});


test('usage binds actual active workflow steps independently of native in-flight counts', async ({ page }) => {
  await install(page);
  await page.route(/\/api\/workflows$/, (r) => json(r, [
    {kind: 'incident', version: 7, status: 'active', steps: [{kind: 'review-design', title: 'review-cause'}]},
    {kind: 'approval', version: 3, status: 'active', steps: [{kind: 'sign-off', title: 'approve'}, {kind: 'sign-off', title: 'confirm'}]},
  ]));
  await page.route(/\/api\/jobs\/step-plugins\/[^/]+\/in-flight-count$/, (r) => {
    const kind = new URL(r.request().url()).pathname.split('/').at(-2)!;
    return json(r, {kind, in_flight: kind === 'sign-off' ? 23 : 0});
  });
  await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
  const review = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'review-design', exact: true})});
  await expect(review.getByRole('link', {name: 'incident v7 · review-cause', exact: true})).toHaveAttribute('href', '/engineering/registry/incident');
  await expect(review.locator('[data-usage="in-flight"]')).toHaveText('0');
  const signoff = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'sign-off', exact: true})});
  await expect(signoff.locator('[data-usage="bindings"] a')).toHaveText(['approval v3 · approve', 'approval v3 · confirm']);
  await expect(signoff.locator('[data-usage="in-flight"]')).toHaveText('23');
  await expect(page.getByRole('columnheader', {name: 'In flight (all packets)', exact: true})).toHaveCount(3);
});


test('usage failure stays unknown without hiding installed plugins or a known zero', async ({page}) => {
  await install(page);
  await page.route(/\/api\/workflows$/, (r) => r.fulfill({status: 503, body: 'registry unavailable'}));
  await page.route(/\/api\/jobs\/step-plugins\/sign-off\/in-flight-count$/, (r) => r.fulfill({status: 403, body: 'all-packets scope required'}));
  await mountPage(page, PAGE, {titleMatch: new RegExp(TITLE)});
  await expect(page.locator('.catalog tbody tr')).toHaveCount(4);
  await expect(page.locator('[data-usage="bindings"]')).toHaveText(['Unknown', 'Unknown', 'Unknown', 'Unknown']);
  const signoff = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'sign-off', exact: true})});
  await expect(signoff.locator('[data-usage="in-flight"]')).toHaveText('Unknown');
  await expect(signoff.locator('[data-usage="in-flight"] span')).toHaveAttribute('title', 'HTTP 403: all-packets scope required');
  const review = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'review-design', exact: true})});
  await expect(review.locator('[data-usage="in-flight"]')).toHaveText('0');
  await expect(page.locator('header.exec-header p')).toHaveText('4 active plugins across 3 categories');
});

test('usage malformed replies remain unknown while the independent binding read stays known', async ({page}) => {
  await install(page, [ROWS[0]!]);
  await page.route(/\/api\/jobs\/step-plugins\/sign-off\/in-flight-count$/, (r) => json(r, {kind: 'sign-off', in_flight: '0'}));
  await mountPage(page, PAGE, {titleMatch: new RegExp(TITLE)});
  await expect(page.locator('[data-usage="bindings"]')).toHaveText('None in active workflows');
  await expect(page.locator('[data-usage="in-flight"]')).toHaveText('Unknown');
});


for (const {name, status, response, message} of [
  {
    name: 'an unavailable count', status: 503, response: {error: 'count service unavailable'},
    message: 'The in-flight Step count is unavailable. Any in-flight Steps will keep rendering the current bundle.',
  },
  {
    name: 'a missing count', status: 200, response: {kind: 'sign-off'},
    message: 'The in-flight Step count is unavailable. Any in-flight Steps will keep rendering the current bundle.',
  },
  {
    name: 'a genuine zero', status: 200, response: {kind: 'sign-off', in_flight: 0},
    message: '0 in-flight Steps will keep rendering the current bundle.',
  },
  {
    name: 'a singular count', status: 200, response: {kind: 'sign-off', in_flight: 1},
    message: '1 in-flight Step will keep rendering the current bundle.',
  },
]) {
  test(`retirement confirmation reports ${name}`, async ({page}) => {
    await install(page);
    const signOff = ROWS[0]!;
    await page.route('**/api/jobs/step-plugins/sign-off', (r) => json(r, signOff));
    await page.route('**/api/jobs/step-plugins/sign-off/versions', (r) => json(r, [signOff]));
    await page.route('**/api/jobs/step-plugins/sign-off/in-flight-count', (r) => json(r, response, status));
    await page.route('**/api/jobs/step-plugins/sign-off/retire', (r) => r.abort());
    await mountPage(page, `${PAGE}/sign-off`, {titleMatch: /Sign off/});
    const writes = watchWrites(page);

    let confirmation: string | undefined;
    page.once('dialog', (dialog) => {
      confirmation = dialog.message();
      void dialog.dismiss();
    });
    const retire = page.getByRole('button', {name: 'Retire', exact: true});
    await retire.click();
    await expect(retire).toBeEnabled();
    expect(confirmation).toBe(`Retire plugin "sign-off"?\n\n${message} No new Steps of this kind can be created.`);
    expect(writes).toEqual([]);
  });
}

test('usage loading is explicit and one slow count does not block another plugin', async ({page}) => {
  await install(page, [ROWS[0]!, ROWS[1]!]);
  let release: (() => void) | undefined;
  const pending = new Promise<void>((resolve) => { release = resolve; });
  await page.route(/\/api\/workflows$/, async (r) => { await pending; await json(r, []); });
  await page.route(/\/api\/jobs\/step-plugins\/sign-off\/in-flight-count$/, async (r) => {
    await pending; await json(r, {kind: 'sign-off', in_flight: 8});
  });
  await mountPage(page, PAGE, {titleMatch: new RegExp(TITLE)});
  const signoff = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'sign-off', exact: true})});
  const review = page.locator('.catalog tbody tr').filter({has: page.getByRole('link', {name: 'review-design', exact: true})});
  try {
    await expect(signoff.locator('[data-usage="bindings"]')).toHaveText('Loading…');
    await expect(signoff.locator('[data-usage="in-flight"]')).toHaveText('Loading…');
    await expect(review.locator('[data-usage="in-flight"]')).toHaveText('0');
  } finally { release?.(); }
  await expect(signoff.locator('[data-usage="bindings"]')).toHaveText('None in active workflows');
  await expect(signoff.locator('[data-usage="in-flight"]')).toHaveText('8');
});
