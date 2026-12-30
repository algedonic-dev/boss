// The Live work strip on the job page (feedback a4e440f3, design
// 5763e2ca): the lines of the agent working on this packet, at a phone's
// and a desk's width, and one connection that is closed when it ends.

import { expect, test, type Page, type Route } from './_test';
import { servePeopleRows } from './_smokeMocks';

const EMP = { id: 'emp-david', name: 'David', email: 'd@a', role: 'platform-admin',
  department: 'it', hire_date: '2023-01-01', status: 'active', location: 'loc-hq',
  employment_type: 'full-time', skills: [], certifications: [] };
const ITEM = '00000000-0000-0000-0000-00000000000a';
const RUN = '00000000-0000-0000-0000-00000000000b';

const step = (status: string) => ({
  id: '00000000-0000-0000-0000-00000000000c', job_id: ITEM, kind: 'task', title: 'Build the change',
  spec_slug: 'build', status, assignee_id: 'agent-codex', sort_order: 0, blocked_by: [],
  completed_on: null, metadata: { agent_run: RUN },
});
const json = (r: Route, b: unknown) =>
  r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(b) });
const event = (name: string, data: unknown, id?: number) =>
  `event: ${name}\n${id === undefined ? '' : `id: ${id}\n`}data: ${JSON.stringify(data)}\n\n`;
const says = (seq: number, kind: string, line: string) =>
  event('line', { seq, at: '2026-12-29T02:00:00Z', kind, line }, seq);

type Stream = string | ((nth: number) => Promise<string>);

async function open(page: Page, status: string, stream: Stream): Promise<() => number> {
  let opened = 0;
  await page.route('**/api/**', (r) => json(r, { data: [], total: 0 }));
  await page.route(/\/api\/people$/, (r) => json(r, [EMP]));
  await servePeopleRows(page, [EMP]);
  await page.route(/\/api\/session$/, (r) =>
    json(r, { username: 'david', employee_id: 'emp-david', role: 'platform-admin' }));
  await page.route(/\/api\/jobs\/job-edges$/, (r) => json(r, []));
  await page.route(new RegExp(`/api/jobs/${ITEM}$`), (r) => json(r, {
    id: ITEM, kind: 'backlog-item', title: 'A change being built', status: 'open',
    subject: { subject_kind: 'custom', id: 'x' }, owner_id: 'emp-david', priority: 'standard',
    opened_on: '2026-12-29', due_on: null, closed_on: null, metadata: {}, tags: [],
    steps: [step(status)],
  }));
  await page.route(new RegExp(`/api/agent-runs/${RUN}/stream$`), async (r) => {
    opened += 1;
    const body = typeof stream === 'string' ? stream : await stream(opened);
    return r.fulfill({ status: 200, contentType: 'text/event-stream', body });
  });
  await page.goto(`/jobs/${ITEM}`);
  await expect(page.locator('h1')).toContainText('A change being built');
  return () => opened;
}

const LONG = `Reading ${'crates/core/boss-jobs/src/http/run_progress.rs'.repeat(3)}`;

for (const width of [390, 1440]) {
  test(`an agent's lines are shown as it works, at ${width}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    const opened = await open(page, 'active',
      'retry: 10\n\n' + event('open', { held: 2, lines: 'held' }) +
      says(1, 'text', LONG) + says(2, 'tool', 'Run the tests') + event('ended', { held: 2 }));
    const strip = page.getByRole('list', { name: 'What the agent is doing' });
    await expect(strip.getByRole('listitem')).toHaveCount(2);
    await expect(strip).toContainText('Run the tests');
    await expect(page.getByText('The agent has stopped work. These were its last lines.')).toBeVisible();
    // A long word widens neither the page nor the list, which would hide
    // its end behind a scroll of its own.
    const wider = (el: Element) => el.scrollWidth - el.clientWidth;
    expect(await page.locator('html').evaluate(wider)).toBeLessThanOrEqual(0);
    expect(await strip.evaluate(wider)).toBeLessThanOrEqual(0);
    // An ended stream is not opened again, as a browser would after `retry`.
    await page.waitForTimeout(500); // short on purpose: nothing may happen in it
    expect(opened()).toBe(1);
  });
}

test('a broken connection says so until it is open again, and draws no line twice', async ({ page }) => {
  let mend = (): void => {};
  const mended = new Promise<void>((resolve) => { mend = resolve; });
  // The first stream ends with no closing event, as a dropped one does.
  // The second is not answered until the page has been read.
  const opened = await open(page, 'active', async (nth) => {
    const held = event('open', { held: nth, lines: 'held' }) + says(1, 'text', 'Reading the job');
    if (nth === 1) return 'retry: 10\n\n' + held;
    await mended;
    return held + says(2, 'tool', 'Run the tests') + event('unavailable', {}) +
      event('available', {}) + event('ended', { held: 2 });
  });
  const lines = page.getByRole('list', { name: 'What the agent is doing' }).getByRole('listitem');
  await expect(page.getByText('Reconnecting… These are the last lines received.')).toBeVisible();
  await expect(lines).toHaveCount(1);
  mend();
  await expect(page.getByText('The agent has stopped work. These were its last lines.')).toBeVisible();
  await expect(lines).toHaveCount(2);
  expect(opened()).toBe(2);
});

test('a step nobody is working shows no strip', async ({ page }) => {
  const opened = await open(page, 'completed', '');
  await expect(page.getByText('Build the change').first()).toBeVisible();
  await expect(page.getByText('Live work')).toHaveCount(0);
  expect(opened()).toBe(0);
});
