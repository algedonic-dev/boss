// THE STATIONS' PANELS THAT STAY — step 1 of design 01fa5bdf (David,
// 2026-11-17: "IT disappears, the old map is pulled out"; when unsure,
// remove).
//
// The Department Map's panels (design e765b3fc, car N3) carried every
// retired page's content under its station. Step 1 pulled the map out
// and kept, at /it, only the alarms board and the boards that hold a
// write no other page offers yet: the track's deck, where a troubled
// train is cancelled, and the yard status board's lanes, where a held
// car is released (panel.ts `STATION_BOARDS`). The station page takes
// both in that design's step 4. This pins that the three stations still
// draw them, that every other station's panel says its boards went, and
// that every retired path renders not-found with the one door the
// router names for it.

import { expect, test, type Page, type Route } from './_test';
import { RETIRED_ROUTES } from './_routes';
import { YARD_REGIONS, YARD_STATUS, installSmokeMocks, signInWithPolicy } from './_smokeMocks';
import { notFoundBack } from '../../src/router';
import { HELD_CARS_HREF, needHref } from '../../src/it/yard/human-needs';

const json = (r: Route, b: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });

const trend = (metric: string, unit: string) => ({
  metric, unit, current: 1, previous: 1, samples: 3, previous_samples: 3,
});

const REGIONS = {
  window_hours: 24,
  now: '2026-09-19T05:00:00Z',
  regions: [
    { name: 'dock', count: 2, bound: 5, state: 'clear', why: '2 cars parked', trend: trend('dock wait', 'hours') },
    { name: 'gates', count: 0, bound: 3, state: 'clear', why: 'no bay in use', trend: trend('gate duration', 'minutes') },
    { name: 'track', count: 0, bound: 1, state: 'clear', why: 'no train in transit', trend: trend('time at CI', 'minutes') },
    { name: 'shed', count: 0, state: 'clear', why: 'nothing awaits a probe', trend: trend('time to proven', 'hours') },
    { name: 'arrivals', count: 0, state: 'clear', why: 'nothing landed', trend: trend('arrivals', 'per day') },
    { name: 'garage', count: 0, state: 'clear', why: 'nothing gated red', trend: trend('reds', 'per day') },
    { name: 'receiving', count: 0, state: 'clear', why: 'nothing inbound', trend: trend('inbound', 'per day') },
    { name: 'marshalling', count: 0, state: 'clear', why: 'nothing waiting', trend: trend('served', 'per day') },
    { name: 'shop-floor', count: 0, bound: 6, state: 'clear', why: 'no run in flight, no crew on the floor', trend: trend('build duration', 'minutes') },
    { name: 'publish', count: 0, state: 'clear', why: 'no pull request awaiting a merge', trend: trend('publishes', 'per day') },
  ],
};

async function mocks(page: Page): Promise<void> {
  await installSmokeMocks(page);
  await page.route(YARD_REGIONS, (r) => json(r, REGIONS));
}

const PANEL = 'section[data-map-panel]';
const board = (page: Page, name: string) => page.locator(`${PANEL} [data-station-board="${name}"]`);

test('a station retries a transient render failure on the next successful regions read', async ({ page }) => {
  await mocks(page);
  let reads = 0;
  await page.route(YARD_REGIONS, (r) => {
    reads += 1;
    return json(r, REGIONS);
  });
  // Throw once from an actual DOM operation inside the station boundary.
  // The failed snippet must catch it; there is no production test hook.
  await page.addInitScript(() => {
    const original = Element.prototype.setAttribute;
    let thrown = false;
    Element.prototype.setAttribute = function (name: string, value: string): void {
      if (!thrown && name === 'data-station-board' && value === 'yard-status') {
        thrown = true;
        throw new Error('one-shot station render fault');
      }
      original.call(this, name, value);
    };
  });
  await page.goto('/alarms?at=dock');
  const failure = page.locator(`${PANEL} [data-region="dock"].load-failed`);
  await expect(failure).toContainText('one-shot station render fault');
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Alarms');
  await expect.poll(() => reads).toBeGreaterThan(1);
  await expect(failure).toHaveCount(0);
  await expect(board(page, 'yard-status')).toBeVisible();
  await expect(page).toHaveURL(/\/alarms\?at=dock$/);
});

test('a successful regions poll preserves a healthy station subtree', async ({ page }) => {
  await mocks(page);
  let reads = 0;
  await page.route(YARD_REGIONS, (r) => {
    reads += 1;
    return json(r, REGIONS);
  });
  await page.goto('/alarms?at=dock');
  const status = board(page, 'yard-status');
  await expect(status).toBeVisible();
  const original = await status.elementHandle();
  expect(original).not.toBeNull();
  await expect.poll(() => reads).toBeGreaterThan(1);
  await expect(status).toBeVisible();
  expect(await original!.evaluate((node) => node.isConnected)).toBe(true);
});

test('a persistent station render failure retries once per successful poll', async ({ page }) => {
  await mocks(page);
  let reads = 0;
  await page.route(YARD_REGIONS, (r) => {
    reads += 1;
    return json(r, REGIONS);
  });
  await page.addInitScript(() => {
    const original = Element.prototype.setAttribute;
    Element.prototype.setAttribute = function (name: string, value: string): void {
      if (name === 'data-station-board' && value === 'yard-status') {
        const attempts = Number(document.documentElement.dataset['stationAttempts'] ?? '0') + 1;
        document.documentElement.dataset['stationAttempts'] = String(attempts);
        throw new Error('persistent station render fault');
      }
      original.call(this, name, value);
    };
  });
  await page.goto('/alarms?at=dock');
  const failure = page.locator(`${PANEL} [data-region="dock"].load-failed`);
  await expect(failure).toContainText('persistent station render fault');
  await expect(page.locator('html')).toHaveAttribute('data-station-attempts', '1');
  await expect.poll(() => reads).toBeGreaterThan(1);
  await expect(page.locator('html')).toHaveAttribute('data-station-attempts', '2');
  await expect(failure).toContainText('persistent station render fault');
});

// ---------------------------------------------------------------------
// The retired pages: not found, each with the door the router names
// ---------------------------------------------------------------------

test.describe('the retired pages', () => {
  for (const path of RETIRED_ROUTES) {
    const door = notFoundBack(path);
    test(`${path} is not found, and its one door is ${door.href}`, async ({ page }) => {
      await mocks(page);
      await page.goto(path);
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('No page at this address');
      await expect(page.locator('code', { hasText: path })).toHaveCount(1);
      const link = page.getByRole('link', { name: `← ${door.label}` });
      await expect(link).toHaveAttribute('href', door.href);
      // An /it path's door was the alarms board, in the IT chrome, until
      // backlog 92bfcb04 retired the prefix: every door is My Day's now,
      // and the bar stands at the company root (backlog 474e2c1c).
      expect(door.href).toBe('/me');
      await expect(page.locator('.perspective-tabs [aria-current="page"]')).toHaveAttribute('data-trail-stop', 'company');
    });
  }

  test('Operations keeps its desk work and the design station its reviews — as sidebar rows, no tab strip', async ({ page }) => {
    // The IT tab strip drew these as tabs until backlog 92bfcb04; each
    // is a row of the station that hosts it now.
    await mocks(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await page.goto('/operations/perf');
    await expect(page.locator('.shell-sidebar a.shell-nav-item')).toHaveText(['Audit Log', 'Performance']);
    await page.goto('/engineering/design');
    await expect(page.locator('.shell-sidebar a.shell-nav-item')).toHaveText(['Design']);
  });
});

// ---------------------------------------------------------------------
// The release and cancel controls, in the panels that keep them
// ---------------------------------------------------------------------

const TRAIN = {
  id: 'train-1', title: 'PR train 2026-09-19 04:30', phase: 'awaiting-ci', at_step: 'ci', block: null,
  ci_result: null, pr_url: null, car_count: 2, channel: null, boarded_at: '2026-09-19T04:30:00Z',
  eta: { kind: 'unknown', reason: 'too few arrivals to say' },
};

const STATUS = {
  trains: [TRAIN],
  dock: [{ id: 'car-1111', title: 'Teach the dock to breathe', branch: 'fix/dock-breathes', parked_since: '2026-09-19T04:00:00Z', red_trains: 0 }],
  held_cars: [{ id: 'car-9', branch: 'fix/held-for-reds', reason: 'two red trains', red_trains: 2, parked_since: '2026-09-18T20:00:00Z' }],
  recent: [{ id: 'train-0', title: 'PR train 2026-09-19 03:00', outcome: 'arrived', journey_seconds: 1500 }],
  stranded: [{ branch: 'fix/green-with-no-car' }],
  held: [{ branch: 'fix/held-green', reason: 'waiting on the migration', since: '2026-09-18T22:00:00Z' }],
  boarding: {
    dock_threshold: 4, cooldown_minutes: 45, at_times: [], dock_depth: 1, threshold_met: false,
    summary: 'Boards at 4 parked cars; 1 car parked now — below the dock threshold.',
  },
  gates: { capacity: 3, active: [] },
  garage: [],
  policy: { stall_hours: 2, max_red_trains: 2 },
  now: '2026-09-19T05:00:00Z',
};

test.describe('the boards that hold the release and cancel controls', () => {
  for (const response of ['refused', 'empty'] as const) {
    test(`the signals panel distinguishes an ops request read that is ${response}`, async ({ page }) => {
      await mocks(page);
      await page.route(/\/api\/jobs\?kind=ops-request(?:&|$)/, (r) =>
        response === 'refused' ? json(r, { error: 'read refused' }, 403) : json(r, { data: [], total: 0 }));
      await page.goto('/alarms?at=track');
      const deck = board(page, 'deck');
      await expect(deck.getByRole('heading', { name: /Signals · what fired what/ })).toBeVisible();
      const unavailable = deck.getByText('Ops request signals unavailable');
      const quiet = deck.getByText('quiet — no stamped step in the window');
      if (response === 'refused') {
        await expect(unavailable).toBeVisible();
        await expect(quiet).toHaveCount(0);
      } else {
        await expect(quiet).toBeVisible();
        await expect(unavailable).toHaveCount(0);
      }
    });
  }

  test('the track carries its deck and the trains in flight and the recent trains', async ({ page }) => {
    await mocks(page);
    await page.route(YARD_STATUS, (r) => json(r, STATUS));
    await page.goto('/alarms?at=track');
    await expect(board(page, 'deck').locator('.yard-deck').first()).toBeVisible();
    const status = board(page, 'yard-status');
    await expect(status.locator('.ys-section')).toHaveText(['IN FLIGHT', 'RECENT TRAINS']);
    await expect(status).toContainText('PR train 2026-09-19 04:30');
    await expect(status).toContainText('PR train 2026-09-19 03:00');
    // The dock's and the garage's lanes are theirs, not the track's.
    await expect(status).not.toContainText('HELD CARS');
    await expect(status).not.toContainText('STRANDED GREENS');
  });

  test('the dock carries its cars, its boarding sentence and the held cars', async ({ page }) => {
    await mocks(page);
    await page.route(YARD_STATUS, (r) => json(r, STATUS));
    await page.goto('/alarms?at=dock');
    const status = board(page, 'yard-status');
    await expect(status.locator('.ys-section')).toHaveText(['THE DOCK', 'HELD CARS']);
    await expect(status.locator('.ys-boarding')).toHaveText(STATUS.boarding.summary);
    await expect(status).toContainText('fix/dock-breathes');
    await expect(status).toContainText('fix/held-for-reds');
    await expect(status).toContainText('two red trains');
    await expect(board(page, 'deck')).toHaveCount(0);
  });

  // A reserved release on a needs-you board links HELD_CARS_HREF (design
  // 58c72d95 D5). A bare /it#held-cars opened no panel and showed no held
  // car (David, 2026-11-20), so this follows the board's own href and
  // reads the lane with the car in it.
  test('a needs-you release line opens the dock panel on the HELD CARS lane, with the car', async ({ page }) => {
    await mocks(page);
    await page.route(YARD_STATUS, (r) => json(r, STATUS));
    await page.goto(HELD_CARS_HREF);
    const status = board(page, 'yard-status');
    await expect(status.locator('#held-cars')).toHaveText('HELD CARS');
    await expect(status.locator('#held-cars')).toBeVisible();
    await expect(status).toContainText('fix/held-for-reds');
    await expect(page).toHaveURL(/\/alarms\?at=dock#held-cars$/);
    // The href the design first named opens no panel: no lane, no car.
    await page.goto('/alarms#held-cars');
    await expect(page.locator('section[data-map-panel]')).toHaveCount(0);
    await expect(page.locator('#held-cars')).toHaveCount(0);
  });

  test('the garage carries the stranded and the held greens', async ({ page }) => {
    await mocks(page);
    await page.route(YARD_STATUS, (r) => json(r, STATUS));
    await page.goto('/alarms?at=garage');
    const status = board(page, 'yard-status');
    await expect(status.locator('.ys-section')).toHaveText(['STRANDED GREENS', 'HELD GREENS']);
    await expect(status).toContainText('fix/green-with-no-car');
    await expect(status).toContainText('waiting on the migration');
  });

  test('a held-car deep link focuses the exact row when the yard read arrives', async ({ page }) => {
    await mocks(page);
    const car = { ...STATUS.held_cars[0], id: 'car-10', title: 'Review the worker receipt', branch: 'fix/review-worker-receipt' };
    let releaseYardRead!: () => void;
    const read = new Promise<void>((resolve) => { releaseYardRead = resolve; });
    await page.route(YARD_STATUS, async (r) => {
      await read;
      await json(r, { ...STATUS, held_cars: [...STATUS.held_cars, car] });
    });
    await page.goto(needHref(car, { id: 'review', act: 'release' }));
    const status = board(page, 'yard-status');
    try {
      await expect(status.getByText('Reading the yard status…')).toBeVisible();
    } finally {
      releaseYardRead();
    }
    const row = status.getByRole('row').filter({ hasText: car.title });
    await expect(row).toContainText(car.branch);
    await expect(row).toBeFocused();
    await expect(row).toBeInViewport();
    await expect(status.getByRole('row').filter({ hasText: 'fix/held-for-reds' })).not.toBeFocused();
  });

  for (const station of ['gates', 'shed', 'arrivals', 'receiving', 'marshalling', 'shop-floor', 'sensors']) {
    test(`${station}'s boards went with the map, and its panel says so`, async ({ page }) => {
      await mocks(page);
      await page.goto(`/alarms?at=${station}`);
      await expect(page.locator(`${PANEL} [data-station-board]`)).toHaveCount(0);
      await expect(page.locator(`${PANEL} [data-no-boards]`)).toBeVisible();
    });
  }
});
