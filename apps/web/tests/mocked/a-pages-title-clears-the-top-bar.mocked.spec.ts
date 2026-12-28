// Every page's first line stands clear of the bar above it (feedback
// bb56c862), measured in the browser because the space comes from two
// rules that meet only there: the page's own and the shell's.
//
// IT STARTS FROM THE ROUTES (backlog 81b33aec). It named nine repaired
// pages, and looked only inside `.theme-exec`, so five pages that never
// used that class stood 0 to 3px under the bar and it passed. Now each kind
// of route the router has is opened once, and the first line is whatever
// the page draws first, wherever it stands. States these mocks do not reach
// are src/page-padding.test.ts's, which reads every branch.

import { expect, test, type Page } from './_test';
import { mountPage, readsSettled, recordPageRequests } from './_helpers';
import { JOB_ID } from './_mockApi';
import { NOT_FOUND_ROW, ROUTES } from './_routes';
import { installSmokeMocks } from './_smokeMocks';
import { OWN_SPACE } from '../fixtures/page-space';
import { ADDRESSES } from '../fixtures/station-tree';
import { scaled } from '../../src/dev-load';
import { parseRoute, type Route } from '../../src/router';
import { ROUTE_KINDS } from '../../src/shell/sections';

/// The crawl's own roster, then one address for each kind it leaves out.
const PATHS: ReadonlyArray<string> = [
  ...ROUTES,
  '/search?q=x',
  '/ux/jobs/job-1',
  '/finance/invoices/new',
  '/finance/invoices/inv-1',
  '/finance/journal-entries/new',
  '/engineering/manual/overview',
  '/engineering/registry/step-plugins/checklist',
  `/engineering/registry/authoring/${JOB_ID}`,
  '/tree/engineering',
  '/tree/engineering/resources',
];

/// The kinds with no page under the bar to measure.
const NOT_MEASURED: ReadonlyMap<Route['kind'], string> = new Map([
  ['login', 'drawn outside the shell'],
  ['nativeHandoff', 'drawn outside the shell'],
  ['stepFocus', 'drawn outside the shell'],
  ['resolving', 'one line until the station tree answers; page-padding.test.ts holds it'],
]);

const kindOf = (path: string): Route['kind'] => {
  const url = new URL(path, 'http://boss.test');
  return parseRoute(url.pathname, url.search, ADDRESSES).kind;
};
const PAGES: ReadonlyMap<Route['kind'], string> = new Map([...PATHS].reverse().map((path) => [kindOf(path), path]));

/// Pixels from the lower edge of the bar to the first line, control or
/// picture the page draws. On a phone the sidebar is the bar's second row.
/// A line starts where its element does: a title's letters are set in a
/// box 3px taller than its line.
const gapUnder = (page: Page, bar: string) =>
  page.locator('.shell-content').evaluate((shell, selector) => {
    const tops: number[] = [];
    const see = (box: DOMRect) => { if (box.width > 1 && box.height > 1) tops.push(box.top); };
    const text = document.createTreeWalker(shell, NodeFilter.SHOW_TEXT);
    while (text.nextNode()) {
      const line = text.currentNode.parentElement;
      if (!text.currentNode.textContent?.trim() || !line?.checkVisibility()) continue;
      const range = document.createRange();
      range.selectNodeContents(text.currentNode);
      const box = range.getBoundingClientRect();
      const top = Math.max(box.top, line.getBoundingClientRect().top);
      see(new DOMRect(box.left, top, box.width, box.bottom - top));
    }
    for (const el of shell.querySelectorAll('input, select, button, svg, img')) if (el.checkVisibility()) see(el.getBoundingClientRect());
    const under = document.querySelector(selector)?.getBoundingClientRect().bottom;
    return under === undefined || tops.length === 0 ? null : Math.round(Math.min(...tops) - under);
  }, bar);

test('every kind of route is measured, or named with why not', () => {
  expect(ROUTE_KINDS.filter((kind) => !PAGES.has(kind)).sort()).toEqual([...NOT_MEASURED.keys()].sort());
  expect(PAGES.get('notFound'), 'a path above answers as not found').toBe(NOT_FOUND_ROW);
});

test("every page's first line stands 48px under the bar, 24px on a phone", async ({ page }) => {
  test.setTimeout(scaled(240_000));
  await recordPageRequests(page);
  await installSmokeMocks(page);
  // Three pages cannot read the mocks' `[]` answer; each has a refused state.
  await page.route(/\/api\/(search\?|content\/manual\/|jobs\/step-plugins\/)/, (r) => r.fulfill({ status: 503, body: 'down' }));
  const wrong: string[] = [];
  for (const [kind, path] of PAGES) {
    await page.setViewportSize({ width: 1920, height: 900 });
    await mountPage(page, path);
    await readsSettled(page).catch(() => undefined);
    const screen = await gapUnder(page, '.perspective-tabs');
    await page.setViewportSize({ width: 390, height: 900 });
    const phone = await gapUnder(page, '.shell-sidebar');
    const nested = await page.locator('.theme-exec .theme-exec').count();
    const clear = screen !== null && screen >= 48 && phone !== null && phone >= 24;
    if (clear === kind in OWN_SPACE) wrong.push(`${path} (${kind}): ${screen}px, phone ${phone}px${clear ? ', yet it is in OWN_SPACE' : ''}`);
    if (nested > 0) wrong.push(`${path} (${kind}): takes the shared space twice`);
  }
  expect(wrong).toEqual([]);
});
