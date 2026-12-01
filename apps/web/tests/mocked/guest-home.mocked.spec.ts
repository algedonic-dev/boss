// A visitor's Home at /me gets the front door, not an employee board.
// The company root at / is its station, including for a guest: no
// persona exception in the router (backlog 474e2c1c).
//
// The regression this pins is what David actually saw: a guest session
// resolves, so My Day renders — and for someone with no assignments
// that is three empty employee panels ("Nothing in your personal
// queue", "Nothing waiting on your role's queue", a watchlist that
// fails to load) under a header reading "audit-readonly · 0.0 years ·
// visitor". Every one of those is true and none of it is for them.
//
// Two properties worth holding: the guest branch is taken at all, and
// the feedback track reports what is real rather than what flatters.

import { expect, test, type Page, type Route } from './_test';
import { STATIONS_TREE } from './_smokeMocks';
import { nameOf, stationList, treeRead } from '../fixtures/station-tree';

const FEEDBACK = [
  // Nobody has picked this one up yet.
  { id: 'f1', kind: 'user-feedback', status: 'open', opened_on: '2026-08-15',
    subject: { subject_kind: 'custom', id: '/shop/FP-HAZY-6PK' }, simulated: false,
    steps: [{ spec_slug: 'triage', status: 'ready' }] },
  { id: 'f2', kind: 'user-feedback', status: 'open', opened_on: '2026-08-14',
    subject: { subject_kind: 'custom', id: '/ux/orders' }, simulated: false,
    steps: [{ spec_slug: 'triage', status: 'completed' },
            { spec_slug: 'build', status: 'active' }] },
  { id: 'f3', kind: 'user-feedback', status: 'closed', opened_on: '2026-08-11',
    subject: { subject_kind: 'custom', id: '/' }, simulated: false,
    steps: [{ spec_slug: 'closed', status: 'completed' }] },
  { id: 'f4', kind: 'user-feedback', status: 'open', opened_on: '2026-08-13',
    subject: { subject_kind: 'custom', id: '/shop' }, simulated: false,
    steps: [{ spec_slug: 'triage', status: 'completed' },
            { spec_slug: 'design-review', status: 'ready' }] },
  // Read and turned down — counted, never shown as progress.
  { id: 'f5', kind: 'user-feedback', status: 'closed', opened_on: '2026-08-10',
    subject: { subject_kind: 'custom', id: '/ux/jobs' }, simulated: false,
    steps: [{ spec_slug: 'declined', status: 'completed' }] },
  // The demo tenant's synthetic work must not inflate the numbers.
  { id: 'f6', kind: 'user-feedback', status: 'open', opened_on: '2026-08-15',
    subject: { subject_kind: 'custom', id: '/sim' }, simulated: true,
    steps: [{ spec_slug: 'triage', status: 'ready' }] },
];

async function guestSession(page: Page): Promise<void> {
  const json = (r: Route, b: unknown) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(b) });

  // Catch-all FIRST: Playwright matches in reverse registration order,
  // so everything registered below takes precedence over it.
  await page.route('**/api/**', (r) => json(r, []));
  // No employee matches, and the role is audit-readonly — which is
  // exactly how `classifyProbe` recognises the guest persona.
  await page.route(/\/api\/people$/, (r) => json(r, []));
  await page.route(/\/api\/session$/, (r) =>
    json(r, { username: 'guest', role: 'audit-readonly' }));
  await page.route(/\/api\/jobs\/live$/, (r) =>
    json(r, { counts: {}, open_total: 0, recent: [], sim_clock: {} }));
  await page.route(/\/api\/jobs\/summary(\?|$)/, (r) => json(r, { counts: {}, total: 0 }));
  await page.route(/\/api\/jobs\?kind=user-feedback/, (r) =>
    json(r, { data: FEEDBACK, total: FEEDBACK.length }));
}

test('a guest Home keeps the brewery front door, not empty employee panels', async ({ page }) => {
  await guestSession(page);
  await page.goto('/me');

  await expect(page.getByText('Welcome to Algedonic Ales')).toBeVisible();
  // The employee board's own words. If any of these come back, a
  // visitor is being shown an operator's empty queue again.
  await expect(page.getByText('Nothing in your personal queue')).toHaveCount(0);
  await expect(page.getByText("Nothing waiting on your role's queue")).toHaveCount(0);
  await expect(page.getByText("Couldn't load your watchlist")).toHaveCount(0);
});

test('the feedback track reports what is real, not what flatters', async ({ page }) => {
  await guestSession(page);
  await page.goto('/me');

  const track = page.locator('.guest-track');
  await expect(track).toBeVisible();

  // Five simulated-free packets: one built, one turned down. Asserted
  // on the element's whole text — Svelte splits a text node at every
  // interpolation, so a regex spanning `{track.done}` matches none of
  // the fragments individually.
  const foot = await page.locator('.guest-track-foot').innerText();
  expect(foot).toMatch(/5 pieces of feedback so far/);
  expect(foot).toMatch(/1 of them\s+built and shipped/);
  expect(foot).toMatch(/1 we\s+read and didn't take up/);

  // The synthetic one never reaches the track.
  await expect(track.getByText('/sim')).toHaveCount(0);

  // Each packet stands at the stop its live step says it reached.
  await expect(track.getByText('/shop/FP-HAZY-6PK')).toBeVisible();
  await expect(track.getByText('/ux/orders')).toBeVisible();
  // The one we turned down is counted in the footer, never on the track.
  await expect(track.getByText('/ux/jobs')).toHaveCount(0);
});

test('a full window of feedback says its counts cover only the newest', async ({ page }) => {
  // 421437e5: the read asks for the newest 100 and the foot said "so
  // far" whatever it got back.
  await guestSession(page);
  const rows = Array.from({ length: 100 }, (_, i) => ({ ...FEEDBACK[i % 2 === 0 ? 2 : 0], id: `w${i}` }));
  await page.route(/\/api\/jobs\?kind=user-feedback/, (r) =>
    r.fulfill({ json: { data: rows, total: 140 } }));
  await page.goto('/me');

  const foot = page.locator('.guest-track-foot');
  await expect(foot).toContainText(/100 pieces of feedback among the newest 100\s+packets, 50 of them\s+built and shipped/);
  await expect(foot).not.toContainText('so far');
});

test('a guest at / sees the registry company station, with a working personal Home link', async ({ page }) => {
  await guestSession(page);
  await page.route(STATIONS_TREE, (r) => {
    const under = new URL(r.request().url()).searchParams.get('under');
    return r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(under === null ? stationList() : treeRead(nameOf(under))) });
  });
  await page.goto('/');
  await expect(page.locator('[data-station-page="company"]')).toBeVisible();
  await expect(page.locator('[data-page-failed]')).toHaveCount(0);
  await expect(page.locator('[data-trail-stop="company"]')).toHaveAttribute('aria-current', 'page');
  await expect(page.getByText('Nothing in your personal queue')).toHaveCount(0);
  await expect(page.getByText("Nothing waiting on your role's queue")).toHaveCount(0);
  const home = page.locator('[data-trail-home]');
  await expect(home).toHaveAttribute('href', '/me');
  await home.click();
  await expect(page).toHaveURL(/\/me$/);
  await expect(page.getByText('Welcome to Algedonic Ales')).toBeVisible();
});

for (const response of [
  { name: 'empty', status: 200, body: { data: [], total: 0 }, why: 'the station rows name no single root' },
  { name: 'denied', status: 403, body: {}, why: 'GET /api/stations answered 403' },
  { name: 'unavailable', status: 503, body: {}, why: 'GET /api/stations answered 503' },
]) {
  test(`a guest root with a ${response.name} registry discloses it and keeps Home usable`, async ({ page }) => {
    await guestSession(page);
    await page.route(STATIONS_TREE, (r) => r.fulfill({ status: response.status, contentType: 'application/json', body: JSON.stringify(response.body) }));
    await page.goto('/');
    await expect(page.locator('[data-not-found-why]')).toContainText(response.why);
    await expect(page.locator('[data-station-page]')).toHaveCount(0);
    await expect(page.getByText('Nothing in your personal queue')).toHaveCount(0);
    const home = page.locator('[data-trail-home]');
    await expect(home).toHaveAttribute('href', '/me');
    await home.click();
    await expect(page.getByText('Welcome to Algedonic Ales')).toBeVisible();
  });
}
