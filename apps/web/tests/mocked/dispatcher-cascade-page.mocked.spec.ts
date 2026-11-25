import { isPageWrite } from './_smokeMocks';
// /engineering/registry/dispatcher — every control the page audit counted, pinned
// (page-audit 2ee7cdfc, step `test`).
//
// The audit's inventory (controls_md, measured 2026-09-23 against
// 642c0171): 7 links (6 registry tabs and "Edit rules →"), 5 fixed
// buttons plus one "×" per selected trigger, 1 select, one clickable
// node per graph node, 0 forms, 1 read (`GET /api/dispatcher/rules`),
// 0 writes. Since then the registry tabs grew a Rules tab (0a98d93f), so
// there are 8 in-app links, and this spec counts three controls the
// inventory did not: the library's own "Svelte Flow" attribution link
// (external, a new tab), keyboard selection of a node, and Backspace on
// it, which measured deletes nothing.
//
// THIS SPEC PINS THE PAGE AS IT IS ON origin/main, INCLUDING OPEN GAPS,
// and names the item at each one, so the car that fixes a gap flips the
// assertion named for it:
//   gap 1 (cf13bd12, closed) jobs.job.closed and step.assigned.* had no
//                    inbound edge — FIXED server-side: the handler crate's
//                    system_edges carry both, and the loop through packet
//                    closure is drawn and lit red here;
//   gap 2 (ec40e269) 21 handlers no rule invokes were drawn and counted —
//                    FIXED on the page: only what a live rule invokes is
//                    drawn and counted (the item stays open for its
//                    server half);
//   gap 3 (4d9b09e0, closed) an empty registry painted a full picture —
//                    FIXED as a consequence of gap 2: an empty rule set
//                    with the server's real roster paints the empty line;
//   gap 4 (d3734028) the only filter could not reach a scheduled rule, and
//                    a filtered view dropped it — FIXED: each rule no
//                    event fires is an option of its own, and choosing it
//                    narrows to what its clock sets moving;
//   gap 5 (68162348) the rule panel shows why/source/authored/version,
//                    links to the rule and names an unread authored registry;
//   gap 6 (f0216f5e) the legend keys 3 of the 5 edge kinds;
//   covered A (cae1a377 / d7732e88) the failure line is marked — FIXED;
//                    the 503 and 200-with-error branches are pinned in
//                    dispatcher-failed-reads.mocked.spec.ts, and the two
//                    throw branches here.
//   gap 7 (db2ab40a) nodes painted at the library's 150px, not the
//                    240×54 the layout reserves, so neighbours overlapped
//                    — FIXED: each node is the page's own type, sized
//                    to its layout box;
//   covered B (3bfafd28): the stats use singular nouns for one rule
//                    and one handler, retaining plurals for zero and many.
//
// THE FIXTURE. The payload is the server's shape: rules, the handler
// roster as the dispatcher build declares it (boss-dispatcher-handlers
// cascade.rs — the four handlers here spelled as it spells them, plus two
// no rule invokes), and its eight system edges verbatim. Three rules are
// read from infra/dispatcher/rules/ (names, triggers, guards and handlers
// as the files spell them; args trimmed); `notify-on-task-done` is
// invented, so one rule listens on a concrete step.done topic and the
// wildcard `match` edge is drawn. What the page builds from it, by hand
// from cascadeToGraph.ts:
//   14 nodes: 7 events, 4 rules, 3 handlers;
//   15 edges: 3 trigger, 4 do, 2 emit, 5 system, 1 match (the job.updated
//             and two invoice system edges start from undrawn events);
//   1 cycle:  jobs.job.closed → resolve-subjob → jobs.subjob_resolve →
//             jobs.step.completed → (jobs-api) jobs.job.closed — 4 nodes,
//             4 edges;
//   8 ranks wide, which is why the viewport below is wide: at the
//             suite's 1 280 px, fitView stops at minZoom and the outer
//             ranks sit outside the flow, where no click can reach.

import { expect, test, type Locator, type Page, type Request, type Route } from './_test';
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

test.use({ viewport: { width: 2400, height: 1000 } });

const PAGE = '/engineering/registry/dispatcher';
const TITLE = 'Dispatcher rules — reactive cascade';
const RULES_PAGE = '/engineering/registry/rules';
const SUBTITLE =
  'The side-effect wiring the boss-dispatcher runs: a step completes or an event fires → a rule matches → handlers run → they emit events that re-trigger more rules. Red = a feedback cycle.';

/// The page's one read — anchored, so an editor's
/// `/api/dispatcher/rules/<name>/versions` is not it.
const RULES = /\/api\/dispatcher\/rules$/;

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const WHY = 'the recorded reason for this reaction';

const RESOLVE = {
  name: 'resolve-subjob-on-child-job-closed',
  on_event: 'jobs.job.closed',
  when: 'parent_step_id != null',
  do: [{ handler: 'jobs.subjob_resolve', args: {} }],
  version: 1,
  status: 'active',
  why: `A CROSS-PROTOCOL REACTOR — ${WHY}.`,
  authored: true,
  source: 'product',
};
const ASSIGNED = {
  name: 'notify-assignee-on-step-assigned',
  on_event: 'step.assigned.*',
  when: null,
  do: [{ handler: 'messages.notify', args: {} }],
  version: 1,
  status: 'active',
  why: `The other order of the same cross-domain fact — ${WHY}.`,
  authored: true,
  source: 'product',
};
const TASK_DONE = {
  name: 'notify-on-task-done',
  on_event: 'step.done.task',
  when: 'notify_on_done = true',
  do: [{ handler: 'messages.notify', args: { id_prefix: '"done"' } }],
  version: 4,
  status: 'active',
  why: null,
  authored: false,
  source: 'tenant:algedonic',
};
const PUBLISH = {
  name: 'publish-to-github-daily',
  schedule: { cadence: 'daily', anchor_date: '2026-08-15' },
  when: 'NOT open_publish_exists("github-mirror")',
  do: [{ handler: 'jobs.spawn', args: { kind: '"publish-to-github"', subject: '"github-mirror"' } }],
  version: 2,
  status: 'active',
  why: `A TIMER, the standing exemption — ${WHY}.`,
  authored: true,
  source: 'product',
};
const ROWS = [RESOLVE, ASSIGNED, TASK_DONE, PUBLISH];

/// The dispatcher build's roster: every handler it registers, whether or
/// not a rule invokes it. The last two are invoked by none of ROWS.
const HANDLER_EMITS = {
  'jobs.subjob_resolve': ['jobs.step.completed'],
  'messages.notify': [],
  'jobs.spawn': ['jobs.job.created'],
  'people.hire': ['people.employee.created'],
  'commerce.invoice.issue': ['commerce.invoice.created'],
};

/// boss-dispatcher-handlers cascade.rs `system_edges()`, verbatim.
const SYSTEM_EDGES = [
  { from: 'jobs.job.created', to: 'step.ready.*', kind: 'jobs-api', label: "a new Job's entry steps become ready" },
  { from: 'jobs.step.completed', to: 'step.done.*', kind: 'jobs-api', label: 'a completed step emits its done topic' },
  { from: 'jobs.step.completed', to: 'step.ready.*', kind: 'jobs-api', label: 'completing a step readies its dependents' },
  { from: 'jobs.job.updated', to: 'step.ready.*', kind: 'jobs-api', label: 'a metadata write wakes a metadata-gated step' },
  { from: 'jobs.step.completed', to: 'jobs.job.closed', kind: 'jobs-api', label: 'completing a terminal step closes its packet' },
  { from: 'step.ready.*', to: 'step.assigned.*', kind: 'jobs-api', label: 'the assignment loop places a ready step with an executor' },
  { from: 'commerce.invoice.created', to: 'commerce.invoice.paid', kind: 'external', label: 'the counterparty settles the invoice' },
  { from: 'commerce.invoice.created', to: 'commerce.invoice.past_due', kind: 'external', label: 'the invoice goes unpaid past terms' },
];

const payload = (rules: unknown[]) => ({
  rules,
  handler_emits: HANDLER_EMITS,
  system_edges: SYSTEM_EDGES,
  authored_registry: { dir: '/opt/boss/infra/dispatcher/rules', rules: 3, error: null },
});

const NODES = 14;
const EDGES = 15;

async function install(page: Page, rules: unknown[] = ROWS): Promise<void> {
  await installSmokeMocks(page);
  await page.route(RULES, (r) => json(r, payload(rules)));
}

/// The shell's own write: App.svelte posts one surface-open per
/// navigation. It is chrome, not a control of this page.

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
function catalogued(path: string): string | null {
  const section = sectionForRoute(parseRoute(path));
  return section in ROUTE_CATALOG ? section : null;
}

const node = (page: Page, id: string): Locator => page.locator(`.svelte-flow__node[data-id="${id}"]`);
const edges = (page: Page, prefix = ''): Locator => page.locator(`.svelte-flow__edge[data-id^="${prefix}"]`);
const panel = (page: Page): Locator => page.locator('aside.dx-panel');

async function mountGraph(page: Page): Promise<void> {
  await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
  await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
  await expect(page.locator('.svelte-flow__edge')).toHaveCount(EDGES);
}

/// The flow's zoom, read off its viewport transform.
async function zoom(page: Page): Promise<number> {
  const t = await page.locator('.svelte-flow__viewport').evaluate((el) => (el as HTMLElement).style.transform);
  const m = /scale\(([\d.]+)\)/.exec(t);
  return m ? Number(m[1]) : Number.NaN;
}

/// Click a node at its centre, where a user would. Playwright refuses the
/// click if another element covers that point, so this is itself an
/// overlap check. It used to hunt down the centre line for a point no
/// neighbour covered, because nodes overlapped (backlog db2ab40a).
async function clickNode(page: Page, id: string): Promise<void> {
  const target = node(page, id);
  await expect(target).toBeVisible();
  await target.click();
}

/// The box buildFlow reserves for every node (NODE_W × NODE_H in
/// DispatcherCascadePage.svelte), which dagre spaces 22px apart in a rank.
const NODE_W = 240;
const NODE_H = 54;

/// Every node paints at exactly the layout's box, its text fits inside
/// that box, and no two nodes' painted boxes intersect. Sizes are read in
/// CSS pixels (offsetWidth/offsetHeight ignore the viewport's zoom);
/// overlap is read off the painted rects, which one uniform zoom cannot
/// make or break.
async function expectLaidOut(page: Page, count: number): Promise<void> {
  await expect(page.locator('.svelte-flow__node')).toHaveCount(count);
  const boxes = await page.locator('.svelte-flow__node').evaluateAll((ns) =>
    ns.map((n) => {
      const el = n as HTMLElement;
      const r = el.getBoundingClientRect();
      return {
        id: el.dataset.id ?? '?',
        w: el.offsetWidth,
        h: el.offsetHeight,
        fits: el.scrollHeight <= el.clientHeight,
        x: r.x,
        y: r.y,
        rw: r.width,
        rh: r.height,
      };
    }),
  );
  expect(
    boxes.filter((b) => b.w !== NODE_W || b.h !== NODE_H).map((b) => `${b.id} ${b.w}×${b.h}`),
    `nodes not painted at the layout's ${NODE_W}×${NODE_H}`,
  ).toEqual([]);
  expect(
    boxes.filter((b) => !b.fits).map((b) => b.id),
    'nodes whose text overflows their box',
  ).toEqual([]);
  const overlapping = boxes.flatMap((a, i) =>
    boxes
      .slice(i + 1)
      .filter((b) => a.x < b.x + b.rw && b.x < a.x + a.rw && a.y < b.y + b.rh && b.y < a.y + a.rh)
      .map((b) => `${a.id} × ${b.id}`),
  );
  expect(overlapping, 'pairs of nodes that overlap').toEqual([]);
}

/// An empty corner of the flow — where `onpaneclick` fires.
async function clickPane(page: Page): Promise<void> {
  await page.locator('.svelte-flow__pane').click({ position: { x: 8, y: 8 } });
}

async function backHere(page: Page): Promise<void> {
  await page.goBack();
  await expect(page).toHaveURL((u) => u.pathname === PAGE);
  await expect(page.locator('h1').first()).toHaveText(TITLE);
  await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
}

test.describe('/engineering/registry/dispatcher — the picture', () => {
  test('header, stats, legend, and the graph the payload builds', async ({ page }) => {
    await install(page);
    await mountGraph(page);

    await expect(page.locator('.dx-head h1')).toHaveText(TITLE);
    await expect(page.locator('.dx-head p.dx-sub')).toHaveText(SUBTITLE);
    // GAP 2 (backlog ec40e269), fixed on the page: the handler stat
    // counts the 3 handlers a rule invokes, not the roster's 5.
    await expect(page.locator('.dx-stats span')).toHaveText(['4 rules', '3 handlers', '4 in cycles']);

    await expect(page.locator('.dx-legend .dx-key')).toHaveText(['event', 'rule', 'handler']);
    // Every drawn edge kind has a key (f0216f5e); feedback cycle is
    // an overlay, so it remains a separate entry.
    await expect(page.locator('.dx-legend .dx-edgekey')).toHaveText([
      'trigger',
      'do',
      'emits',
      'system (jobs-api / external)',
      'match',
      'feedback cycle',
    ]);
    await expect(edges(page, 't:')).toHaveCount(3);
    await expect(edges(page, 'd:')).toHaveCount(4);
    await expect(edges(page, 'm:')).toHaveCount(1);
    await expect(edges(page, 'e:')).toHaveCount(2);
    await expect(edges(page, 's:')).toHaveCount(5);

    // The legend's repeated color facts must agree with the graph.
    // These two edges are outside the red cycle overlay.
    for (const [label, edgeId] of [
      ['trigger', `t:${ASSIGNED.name}`],
      ['do', `d:${ASSIGNED.name}:0`],
    ]) {
      const key = page.locator('.dx-edgekey').filter({ hasText: new RegExp(`^${label}$`) }).locator('i');
      const color = await key.evaluate((el) => getComputedStyle(el).backgroundColor);
      const stroke = await page.locator(`.svelte-flow__edge[data-id="${edgeId}"] path.svelte-flow__edge-path`)
        .evaluate((el) => getComputedStyle(el).stroke);
      expect(color).toBe(stroke);
    }
    const match = page.locator('.dx-edgekey').filter({ hasText: /^match$/ }).locator('i');
    const image = await match.evaluate((el) => getComputedStyle(el).backgroundImage);
    expect(image).toContain('repeating-linear-gradient');
    const matchPath = edges(page, 'm:').locator('path.svelte-flow__edge-path');
    const matchStroke = await matchPath.evaluate((el) => getComputedStyle(el).stroke);
    expect(image).toContain(matchStroke);
    expect(await matchPath.evaluate((el) => getComputedStyle(el).strokeDasharray)).toBe('2px, 3px');

    await expect(page.locator('.svelte-flow__node.dx-event')).toHaveCount(7);
    await expect(page.locator('.svelte-flow__node.dx-rule')).toHaveCount(4);
    await expect(page.locator('.svelte-flow__node.dx-handler')).toHaveCount(3);

    // Each node's label and sublabel: the trigger in words and the guard
    // mark for a rule, the emit count or "sink" for a handler.
    await expect(node(page, `rule:${RESOLVE.name}`)).toHaveText(`${RESOLVE.name} on jobs.job.closed · when ⚲`);
    await expect(node(page, `rule:${ASSIGNED.name}`)).toHaveText(`${ASSIGNED.name} on step.assigned.*`);
    await expect(node(page, `rule:${PUBLISH.name}`)).toHaveText(`${PUBLISH.name} every day · from 2026-08-15 · when ⚲`);
    await expect(node(page, 'hdl:jobs.spawn')).toHaveText('jobs.spawn emits 1');
    await expect(node(page, 'hdl:messages.notify')).toHaveText('messages.notify sink');
    await expect(node(page, 'evt:step.done.*')).toHaveText('step.done.*');

    // GAP 2 (ec40e269), fixed: a roster handler no rule invokes is not
    // drawn, and neither is the event only it would emit.
    await expect(node(page, 'hdl:people.hire')).toHaveCount(0);
    await expect(node(page, 'hdl:commerce.invoice.issue')).toHaveCount(0);
    await expect(node(page, 'evt:people.employee.created')).toHaveCount(0);

    // GAP 1 (backlog cf13bd12), fixed server-side: packet closure is an
    // edge, so the loop through it is drawn — and it is the only red.
    await expect(page.getByText('completing a terminal step closes its packet')).toHaveCount(1);
    await expect(page.getByText('the assignment loop places a ready step with an executor')).toHaveCount(1);
    // A system edge whose source nothing draws is not drawn.
    await expect(page.getByText('a metadata write wakes a metadata-gated step')).toHaveCount(0);
    await expect(page.getByText('the counterparty settles the invoice')).toHaveCount(0);
    const cycle = page.locator('.svelte-flow__node.dx-cycle');
    await expect(cycle).toHaveCount(4);
    const lit = await cycle.evaluateAll((ns) => ns.map((n) => n.getAttribute('data-id')).sort());
    expect(lit).toEqual([
      'evt:jobs.job.closed',
      'evt:jobs.step.completed',
      'hdl:jobs.subjob_resolve',
      `rule:${RESOLVE.name}`,
    ]);
    await expect(page.locator('.svelte-flow__edge.animated')).toHaveCount(4);
  });

  test('nodes paint at the 240×54 the layout reserves, and no two overlap (db2ab40a)', async ({ page }) => {
    // Backlog db2ab40a, FIXED. buildFlow lays every node out as 240×54
    // (NODE_W, NODE_H), but @xyflow/svelte's `.svelte-flow__node-default`
    // (width 150px, padding 10px) tied the page's one-class rules on
    // specificity and came later in the bundle this suite serves, so it
    // won: nodes painted 150 wide, hyphenated names wrapped, nodes grew
    // past 54 and overran dagre's 22px gaps — measured every node 150
    // wide and taller than 54, with overlapping pairs, and a click on a
    // node's centre could select its neighbour. Once the width was right
    // the label's `white-space: pre-line` still painted the library
    // template's own newlines in this bundle (163px for a one-line
    // event). Now each node is the page's own type, handed its layout box.
    await install(page);
    await mountGraph(page);
    await expectLaidOut(page, NODES);
  });

  test('the registry’s longest real rule names, stacked in one rank, fit their boxes (db2ab40a)', async ({ page }) => {
    // The worst case the live registry holds: its three longest names
    // (infra/dispatcher/rules/, 54–60 characters, triggers, guards and
    // handler as the files spell them) all listen on jobs.job.closed, so
    // dagre stacks them in one rank 22px apart, beside the fixture's own
    // rule on the same topic. A name that wrapped past the box would push
    // its node into the next one here first.
    const LONG = [
      'complete-publish-read-checks-on-read-publish-checks-answered',
      'complete-feedback-design-review-on-design-doc-published',
      'complete-publish-pr-step-on-publish-github-pr-answered',
    ].map((name) => ({
      name,
      on_event: 'jobs.job.closed',
      when: 'kind = "ops-request" AND outcome = "answered"',
      do: [{ handler: 'jobs.complete_linked_step', args: {} }],
      version: 1,
      status: 'active',
      why: null,
      authored: true,
      source: 'product',
    }));
    await installSmokeMocks(page);
    await page.route(RULES, (r) =>
      json(r, {
        ...payload([RESOLVE, ...LONG]),
        handler_emits: { ...HANDLER_EMITS, 'jobs.complete_linked_step': ['jobs.step.completed'] },
      }),
    );
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    // 4 rules, 2 handlers, and jobs.job.closed, jobs.step.completed,
    // step.done.*, step.ready.* and step.assigned.* (the system edges).
    await expectLaidOut(page, 11);
  });
});

test.describe('/engineering/registry/dispatcher — the trigger filter', () => {
  test('options are the event topics and the scheduled rules; a chip narrows, × and show all widen', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page);
    await mountGraph(page);

    const select = page.locator('select.dx-filter-select');
    const options = select.locator('option');
    await expect(page.locator('.dx-filter-label')).toContainText('Trigger');
    // GAP 4 (backlog d3734028), fixed: the options are the three on_event
    // topics AND the scheduled publish-to-github-daily, which a clock
    // fires and which used to have no option at all.
    await expect(select.locator('optgroup')).toHaveCount(2);
    await expect(select.locator('optgroup').nth(0)).toHaveAttribute('label', 'on event');
    await expect(select.locator('optgroup').nth(1)).toHaveAttribute('label', 'on schedule');
    await expect(options).toHaveText([
      'filter cascade by trigger…',
      'jobs.job.closed',
      'step.assigned.*',
      'step.done.task',
      PUBLISH.name,
    ]);
    await expect(page.locator('.dx-chip')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'show all' })).toHaveCount(0);
    await expect(page.locator('.dx-filter-note')).toHaveCount(0);

    await select.selectOption('step.assigned.*');
    await expect(page.locator('.dx-chip')).toHaveText(['step.assigned.* ×']);
    await expect(select).toHaveValue('');
    await expect(options).toHaveText(['filter cascade by trigger…', 'jobs.job.closed', 'step.done.task', PUBLISH.name]);
    await expect(page.locator('.dx-filter-note')).toHaveText(`cascade from 1 trigger · 3/${NODES} nodes`);
    await expect(page.locator('.svelte-flow__node')).toHaveCount(3);

    await select.selectOption('jobs.job.closed');
    await expect(page.locator('.dx-chip')).toHaveText(['step.assigned.* ×', 'jobs.job.closed ×']);
    await expect(page.locator('.dx-filter-note')).toHaveText(`cascade from 2 triggers · 11/${NODES} nodes`);
    await expect(page.locator('.svelte-flow__node')).toHaveCount(11);
    // Two event triggers do not reach the scheduled rule or the chain only
    // it starts; choosing it (below) does.
    await expect(node(page, `rule:${PUBLISH.name}`)).toHaveCount(0);
    await expect(node(page, 'hdl:jobs.spawn')).toHaveCount(0);
    // The stats describe the whole registry, not the filtered view.
    await expect(page.locator('.dx-stats span')).toHaveText(['4 rules', '3 handlers', '4 in cycles']);

    // "×" (title "remove") drops its own trigger only.
    const x = page.locator('.dx-chip').filter({ hasText: 'step.assigned.*' }).getByRole('button', { name: '×' });
    await expect(x).toHaveAttribute('title', 'remove');
    await x.click();
    await expect(page.locator('.dx-chip')).toHaveText(['jobs.job.closed ×']);
    await expect(page.locator('.dx-filter-note')).toHaveText(`cascade from 1 trigger · 11/${NODES} nodes`);

    await page.getByRole('button', { name: 'show all' }).click();
    await expect(page.locator('.dx-chip')).toHaveCount(0);
    await expect(page.locator('.dx-filter-note')).toHaveCount(0);
    await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
    await expect(options).toHaveCount(5);

    // GAP 4 (d3734028), the reach: the scheduled rule alone narrows to what
    // its clock sets moving — the rule, jobs.spawn, jobs.job.created, then
    // through the jobs-api to step.ready.* and step.assigned.*, whose rule
    // fires messages.notify. 7 nodes, and nothing upstream of the clock.
    await select.selectOption({ label: PUBLISH.name });
    await expect(page.locator('.dx-chip')).toHaveText([`${PUBLISH.name} ×`]);
    await expect(page.locator('.dx-filter-note')).toHaveText(`cascade from 1 trigger · 7/${NODES} nodes`);
    await expect(page.locator('.svelte-flow__node')).toHaveCount(7);
    await expect(node(page, `rule:${PUBLISH.name}`)).toHaveCount(1);
    await expect(node(page, 'hdl:jobs.spawn')).toHaveCount(1);
    await expect(node(page, `rule:${ASSIGNED.name}`)).toHaveCount(1);
    await expect(node(page, `rule:${RESOLVE.name}`)).toHaveCount(0);
    await expect(options).toHaveText(['filter cascade by trigger…', 'jobs.job.closed', 'step.assigned.*', 'step.done.task']);

    await page.getByRole('button', { name: 'show all' }).click();
    await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
    await expect(options).toHaveCount(5);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });
});

test.describe('/engineering/registry/dispatcher — the side panel', () => {
  test('a rule node opens its trigger, guard and do list; the pane closes it', async ({ page }) => {
    await install(page);
    await mountGraph(page);
    await expect(panel(page)).toHaveCount(0);

    await clickNode(page, `rule:${RESOLVE.name}`);
    await expect(panel(page).locator('h2')).toHaveText(`rule · ${RESOLVE.name}`);
    await expect(panel(page).locator('dt')).toHaveText(['on event', 'when', 'do', 'why', 'source', 'authored', 'version']);
    await expect(panel(page).locator('dd').nth(0)).toHaveText('jobs.job.closed');
    await expect(panel(page).locator('dd').nth(1)).toHaveText('parent_step_id != null');
    await expect(panel(page).locator('dd ol > li')).toHaveText(['jobs.subjob_resolve']);
    await expect(node(page, `rule:${RESOLVE.name}`)).toHaveClass(/dx-selected/);

    // Gap5 (68162348): provenance comes from this row, not the graph.
    await expect(panel(page).getByText(RESOLVE.why, { exact: true })).toBeVisible();
    await expect(panel(page).getByText('product', { exact: true })).toBeVisible();
    await expect(panel(page).getByText('file', { exact: true })).toBeVisible();
    await expect(panel(page).locator('dd').last()).toHaveText('1');
    await expect(panel(page).getByRole('link', { name: 'Open rule →' })).toHaveAttribute('href', `${RULES_PAGE}/${RESOLVE.name}`);

    await clickPane(page);
    await expect(panel(page)).toHaveCount(0);

    // A scheduled rule says "on schedule" and its cadence; its args are
    // listed under the handler.
    await clickNode(page, `rule:${PUBLISH.name}`);
    await expect(panel(page).locator('h2')).toHaveText(`rule · ${PUBLISH.name}`);
    await expect(panel(page).locator('dt')).toHaveText(['on schedule', 'when', 'do', 'why', 'source', 'authored', 'version']);
    await expect(panel(page).locator('dd').nth(0)).toHaveText('every day · from 2026-08-15');
    await expect(panel(page).locator('dd').nth(1)).toHaveText('NOT open_publish_exists("github-mirror")');
    await expect(panel(page).locator('ul.dx-args > li')).toHaveText([
      'kind = "publish-to-github"',
      'subject = "github-mirror"',
    ]);
    await expect(panel(page).locator('dd').last()).toHaveText('2');
    await expect(panel(page).getByRole('link', { name: 'Open rule →' })).toHaveAttribute('href', `${RULES_PAGE}/${PUBLISH.name}`);
    await clickPane(page);

    // Tenant-declared is distinct from an unauthored product rule.
    await clickNode(page, `rule:${TASK_DONE.name}`);
    await expect(panel(page).locator('h2')).toHaveText(`rule · ${TASK_DONE.name}`);
    await expect(panel(page).getByText('tenant:algedonic', { exact: true })).toHaveCount(2);
    await expect(panel(page).locator('dd').last()).toHaveText('4');
    await expect(panel(page).getByText('Not recorded in this read', { exact: true })).toBeVisible();
    await clickPane(page);
    await expect(panel(page)).toHaveCount(0);
  });

  test('an unread authored registry stays visible and product provenance becomes unknown', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(RULES, (r) => json(r, {
      ...payload(ROWS.map((rule) => ({ ...rule, authored: false, why: null }))),
      authored_registry: { dir: '/opt/boss/infra/dispatcher/rules', rules: 0, error: 'private fixture: directory unreadable' },
    }));
    await mountGraph(page);
    await expect(page.locator('.dx-registry-unread')).toContainText('private fixture: directory unreadable');
    await clickNode(page, `rule:${RESOLVE.name}`);
    await expect(panel(page).getByText('unknown', { exact: true })).toBeVisible();
    await expect(panel(page).getByText('Unavailable — the authored registry could not be read', { exact: true })).toBeVisible();
    await expect(panel(page).getByText('live only', { exact: true })).toHaveCount(0);
  });

  test('a live-only product row and missing provenance stay distinct; its link navigates without writing', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page, ROWS.map((rule) => rule.name === RESOLVE.name ? { ...rule, authored: false, why: null } : rule));
    await mountGraph(page);
    await clickNode(page, `rule:${RESOLVE.name}`);
    await expect(panel(page).getByText('live only', { exact: true })).toBeVisible();
    await panel(page).getByRole('link', { name: 'Open rule →' }).click();
    await expect(page).toHaveURL((u) => u.pathname === `${RULES_PAGE}/${RESOLVE.name}`);
    await backHere(page);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('an older response never invents provenance or an unread-registry diagnostic', async ({ page }) => {
    await install(page, ROWS.map(({ source: _source, authored: _authored, why: _why, ...rule }) => rule));
    await mountGraph(page);
    await clickNode(page, `rule:${RESOLVE.name}`);
    await expect(panel(page).getByText('unknown', { exact: true })).toHaveCount(2);
    await expect(panel(page).getByText('Not recorded in this read', { exact: true })).toBeVisible();
    await expect(page.locator('.dx-registry-unread')).toHaveCount(0);
  });

  test('a handler node lists what it emits, or says it is a sink', async ({ page }) => {
    await install(page);
    await mountGraph(page);

    await clickNode(page, 'hdl:jobs.spawn');
    await expect(panel(page).locator('h2')).toHaveText('handler · jobs.spawn');
    await expect(panel(page).locator('dt')).toHaveText(['emits']);
    await expect(panel(page).locator('ul > li')).toHaveText(['jobs.job.created']);
    await clickPane(page);

    await clickNode(page, 'hdl:messages.notify');
    await expect(panel(page).locator('h2')).toHaveText('handler · messages.notify');
    await expect(panel(page).locator('p.dx-sink')).toHaveText('— sink (emits no event)');
    await clickPane(page);
    await expect(panel(page)).toHaveCount(0);
  });

  test('an event node names the rules it triggers and the handlers that emit it', async ({ page }) => {
    await install(page);
    await mountGraph(page);

    await clickNode(page, 'evt:jobs.job.closed');
    await expect(panel(page).locator('h2')).toHaveText('event · jobs.job.closed');
    await expect(panel(page).locator('dt')).toHaveText(['triggers rules', 'emitted by']);
    await expect(panel(page).locator('ul > li')).toHaveText([RESOLVE.name]);
    // Packet closure is a jobs-api consequence (the system edge), not a
    // handler's emit, and the panel says which of the two it is.
    await expect(panel(page).locator('p.dx-sink')).toHaveText('— (external / jobs-api origin)');
    await clickPane(page);

    await clickNode(page, 'evt:jobs.step.completed');
    await expect(panel(page).locator('h2')).toHaveText('event · jobs.step.completed');
    await expect(panel(page).locator('p.dx-sink')).toHaveText('— (no rule listens for this exact topic)');
    await expect(panel(page).locator('ul > li')).toHaveText(['jobs.subjob_resolve']);
    await clickPane(page);
    await expect(panel(page)).toHaveCount(0);
  });
});

test.describe('/engineering/registry/dispatcher — the graph controls', () => {
  test('zoom in, zoom out and fit view do what they say; there is no lock; the minimap is there', async ({ page }) => {
    await install(page);
    await mountGraph(page);

    const controls = page.locator('.svelte-flow__controls button');
    await expect(controls).toHaveCount(3);
    await expect(page.locator('.svelte-flow__controls-interactive')).toHaveCount(0);
    await expect(page.locator('.svelte-flow__minimap')).toHaveCount(1);

    // fitView framed the graph on mount (zoom leaves 1).
    await expect.poll(() => zoom(page)).toBeLessThan(1);
    const fitted = await zoom(page);

    await page.getByRole('button', { name: 'Zoom In' }).click();
    await expect.poll(() => zoom(page)).toBeCloseTo(fitted * 1.2, 3);
    await page.getByRole('button', { name: 'Zoom Out' }).click();
    await expect.poll(() => zoom(page)).toBeCloseTo(fitted, 3);
    await page.getByRole('button', { name: 'Zoom In' }).click();
    await page.getByRole('button', { name: 'Zoom In' }).click();
    await expect.poll(() => zoom(page)).toBeCloseTo(fitted * 1.44, 3);
    await page.getByRole('button', { name: 'Fit View' }).click();
    await expect.poll(() => zoom(page)).toBeCloseTo(fitted, 3);
  });

  test('a node can be dragged, and a drag writes nothing', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page);
    await mountGraph(page);

    const target = node(page, `rule:${PUBLISH.name}`);
    const before = await target.evaluate((el) => (el as HTMLElement).style.transform);
    const box = await target.boundingBox();
    expect(box).not.toBeNull();
    const x = box!.x + box!.width / 2;
    const y = box!.y + box!.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + 40, y + 60, { steps: 5 });
    await page.mouse.up();
    await expect
      .poll(() => target.evaluate((el) => (el as HTMLElement).style.transform))
      .not.toBe(before);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('the keyboard selects a node, and Backspace does not take it out of the picture', async ({ page }) => {
    // Not in the audit's inventory. The flow is elementsSelectable, and
    // the library's default deleteKey is Backspace, so a selected node
    // looked deletable from the drawing — a picture of the registry that
    // could omit a live rule. Measured here: a node selected from the
    // keyboard (focus, Enter — the library's a11y path) stays, with its
    // edges, and nothing is written. Pinned so a library upgrade that
    // starts deleting shows up as this test, not as a missing rule.
    const writes = watchWrites(page);
    await install(page);
    await mountGraph(page);

    const target = node(page, `rule:${ASSIGNED.name}`);
    await target.focus();
    await page.keyboard.press('Enter');
    await expect(target).toHaveClass(/(^|\s)selected(\s|$)/);
    await page.keyboard.press('Backspace');
    await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
    await expect(page.locator('.svelte-flow__edge')).toHaveCount(EDGES);
    await expect(target).toHaveCount(1);
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });
});

test.describe('/engineering/registry/dispatcher — links, reads and writes', () => {
  test('one unfiltered read, no forms, no writes, and the page’s links', async ({ page }) => {
    const writes = watchWrites(page);
    const reads: string[] = [];
    page.on('request', (r) => {
      if (RULES.test(new URL(r.url()).pathname)) reads.push(r.url());
    });
    await install(page);
    await mountGraph(page);

    expect(await settledReads(page, () => reads.length, 1)).toBe(1);
    expect(new URL(reads[0]!).search, 'the page reads every rule, unfiltered').toBe('');
    await expect(page.locator('.dx form')).toHaveCount(0);
    // The page's own buttons outside the flow: none until a trigger is
    // chosen ("×" and "show all" appear with the first chip).
    await expect(page.locator('.dx-head button, .dx-legend button, .dx-filter button')).toHaveCount(0);
    // "Edit rules →", and the library's attribution — external, a new
    // tab, not a route of this app.
    await expect(page.locator('.dx a')).toHaveCount(2);
    const attribution = page.getByRole('link', { name: 'Svelte Flow attribution' });
    await expect(attribution).toHaveAttribute('href', /^https:\/\/svelteflow\.dev/);
    await expect(attribution).toHaveAttribute('target', '_blank');
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  // The Engineering sidebar's registry rows: the IT tab strip's registry
  // tabs until backlog 92bfcb04, rows of their host station since.
  test('the registry rows land on catalogued routes, Dispatcher rules lit, and back returns here', async ({ page }) => {
    const writes = watchWrites(page);
    await install(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await mountGraph(page);

    const tabs = page.locator('.shell-sidebar a.shell-nav-item[href^="/engineering/registry"]');
    await expect(tabs).toHaveText(['Registry', 'Step plugins', 'Dispatcher rules', 'Subjects & Classes', 'Protocol drift', 'Agents', 'Rule authoring']);
    await expect(tabs.nth(2)).toHaveAttribute('href', PAGE);
    await expect(page.locator('.shell-sidebar a.shell-nav-item-active')).toHaveText('Dispatcher rules');
    expect(catalogued(PAGE)).toBe('system-dispatcher');
    const hrefs = await tabs.evaluateAll((as) => as.map((a) => a.getAttribute('href') ?? ''));
    for (const h of hrefs) {
      expect(catalogPaths().has(h), `${h} is a ROUTE_CATALOG path`).toBe(true);
      expect(catalogued(h), `${h} lights a catalogued section`).not.toBeNull();
    }
    for (const [i, h] of hrefs.entries()) {
      if (h === PAGE) continue;
      await tabs.nth(i).click();
      await expect(page).toHaveURL((u) => u.pathname === h);
      await backHere(page);
    }
    expect(writes.map((w) => `${w.method()} ${w.url()}`)).toEqual([]);
  });

  test('"Edit rules →" lands on the catalogued rule list, and back returns here', async ({ page }) => {
    await install(page);
    await mountGraph(page);

    const edit = page.getByRole('link', { name: 'Edit rules →' });
    await expect(edit).toHaveAttribute('href', RULES_PAGE);
    expect(catalogPaths().has(RULES_PAGE), `${RULES_PAGE} is a ROUTE_CATALOG path`).toBe(true);
    // The list lights the cascade's section, as the editor does.
    expect(catalogued(RULES_PAGE)).toBe('system-dispatcher');

    await edit.click();
    await expect(page).toHaveURL((u) => u.pathname === RULES_PAGE);
    await expect(page.locator('h1').first()).toHaveText('Rule authoring');
    await backHere(page);
  });
});

test.describe('/engineering/registry/dispatcher — loading, empty and failed are three paints', () => {
  test('while the read is in flight it says Loading… and nothing else claims a state', async ({ page }) => {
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

    await expect(page.locator('.dx-msg')).toHaveText('Loading dispatcher rules…');
    await expect(page.locator('.dx-stats')).toHaveCount(0);
    await expect(page.locator('.dx-filter')).toHaveCount(0);
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
    await expect(page.getByText('No dispatcher rules are loaded.')).toHaveCount(0);

    release();
    await expect(page.locator('.svelte-flow__node')).toHaveCount(NODES);
    await expect(page.locator('.dx-msg')).toHaveCount(0);
  });

  test('an empty rule set with the server’s real roster is the empty line, unmarked', async ({ page }) => {
    // GAP 3 (backlog 4d9b09e0), closed: the server always sends its
    // handler roster and system edges, and an empty registry used to
    // paint them as a full picture. Only invoked handlers are drawn now
    // (ec40e269), so nothing is.
    await install(page, []);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    await expect(page.locator('.dx-msg')).toHaveText('No dispatcher rules are loaded.');
    await expect(page.locator('.dx-stats span')).toHaveText(['0 rules', '0 handlers', '0 in cycles']);
    await expect(page.locator('.svelte-flow')).toHaveCount(0);
    await expect(page.locator('.dx-filter')).toHaveCount(0);
    await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
    await expect(page.getByRole('link', { name: 'Edit rules →' })).toHaveCount(1);
  });

  test('one rule and one handler use singular nouns', async ({ page }) => {
    await install(page, [ASSIGNED]);
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });
    await expect(page.locator('.svelte-flow__node')).toHaveCount(3);
    await expect(page.locator('.dx-stats span')).toHaveText(['1 rule', '1 handler', '0 in cycles']);
  });

  test('a read that never answers is a marked failure, not the empty line', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(RULES, (r) => r.abort('failed'));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const failure = page.locator(`.dx ${FAILURE_MARKER}[role=alert]`);
    await expect(failure).toHaveText('Couldn’t load rules: Failed to fetch');
    await expect(page.getByText('No dispatcher rules are loaded.')).toHaveCount(0);
    await expect(page.locator('.dx-stats')).toHaveCount(0);
    await expect(page.locator('.dx-filter')).toHaveCount(0);
    await expect(page.getByRole('link', { name: 'Edit rules →' })).toHaveCount(1);
  });

  test('a 200 whose body is not JSON is a marked failure, not the empty line', async ({ page }) => {
    await installSmokeMocks(page);
    await page.route(RULES, (r) => r.fulfill({ status: 200, contentType: 'application/json', body: 'not json' }));
    await mountPage(page, PAGE, { titleMatch: new RegExp(TITLE) });

    const failure = page.locator(`.dx ${FAILURE_MARKER}[role=alert]`);
    await expect(failure).toHaveCount(1);
    await expect(failure).toHaveText(/^Couldn’t load rules: .*JSON/);
    await expect(page.getByText('No dispatcher rules are loaded.')).toHaveCount(0);
    await expect(page.locator('.dx-stats')).toHaveCount(0);
  });
});
