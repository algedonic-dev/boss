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
import { nextFrame, openedRequests, recordPageRequests } from './_helpers';
import { RETIRED_ROUTES } from './_routes';
import { EMPLOYEE_DETAIL, YARD_REGIONS, YARD_STATUS, installSmokeMocks, signInWithPolicy } from './_smokeMocks';
import { notFoundBack } from '../../src/router';
import { onwardOf } from '../../src/it/yard/panel';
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

  test('Operations keeps its desk work and the Architecture station its reviews — as sidebar rows, no tab strip', async ({ page }) => {
    // The IT tab strip drew these as tabs until backlog 92bfcb04; each
    // is a row of the station that hosts it now.
    await mocks(page);
    // The sidebar draws rows for a signed-in role (AppShell `visible`).
    await signInWithPolicy(page);
    await page.goto('/operations/perf');
    await expect(page.locator('.shell-sidebar a.shell-nav-item')).toHaveText(['Audit Log', 'Performance']);
    await page.goto('/engineering/architecture');
    await expect(page.locator('.shell-sidebar a.shell-nav-item')).toHaveText(['Architecture']);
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
      await page.route(/\/api\/jobs\?kind=gate-run(?:&|$)/, (r) => json(r, { data: [], total: 0 }));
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

  test('a refused gate read shows unavailable while ops request signals remain visible', async ({ page }) => {
    await mocks(page);
    await page.route(/\/api\/jobs\?kind=gate-run(?:&|$)/, (r) => json(r, { error: 'read refused' }, 403));
    await page.route(/\/api\/jobs\?kind=ops-request(?:&|$)/, (r) => json(r, {
      data: [{
        id: 'ops-signal-1', kind: 'ops-request', status: 'open', title: 'Measure host',
        metadata: { verb: 'measure-host', host: 'worker', opened_at: '2026-09-19T04:00:00Z' },
        steps: [],
      }],
      total: 1,
    }));
    await page.goto('/alarms?at=track');
    const deck = board(page, 'deck');
    await expect(deck.getByText('Gate signals unavailable')).toBeVisible();
    await expect(deck.getByRole('button', { name: /measure-host requested on worker/ })).toBeVisible();
    await expect(deck.getByText('quiet — no stamped step in the window')).toHaveCount(0);
  });

  test('a refused gate read cannot make a panel with no other signals look quiet', async ({ page }) => {
    await mocks(page);
    await page.route(/\/api\/jobs\?kind=gate-run(?:&|$)/, (r) => json(r, { error: 'read refused' }, 403));
    await page.route(/\/api\/jobs\?kind=ops-request(?:&|$)/, (r) => json(r, { data: [], total: 0 }));
    await page.goto('/alarms?at=track');
    const deck = board(page, 'deck');
    await expect(deck.getByText('Gate signals unavailable')).toBeVisible();
    await expect(deck.getByText('quiet — no stamped step in the window')).toHaveCount(0);
  });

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

  // Design ad3989ff (feedback 2b713c5d): a row nobody can open leaves the
  // reader searching for its packet, where the doors are.
  test('every packet a station panel lists links to its page', async ({ page }) => {
    await mocks(page);
    const status = {
      ...STATUS,
      release_phase: [{ id: 'car-7', title: 'Release me', branch: 'fix/release-me', reasons: ['waits'] }],
      stranded: [
        { branch: 'fix/green-with-no-car', packet_id: 'gate-1', sha: 'abcdef0123456789', since: '2026-09-18' },
        { branch: 'fix/unnamed-green', since: '2026-09-18' },
      ],
      held: [{ ...STATUS.held[0], packet_id: 'gate-2', sha: '0123456789abcdef' }],
    };
    await page.route(YARD_STATUS, (r) => json(r, status));
    const lanes = { track: ['train-1', 'train-0'], dock: ['car-1111', 'car-7', 'car-9'], garage: ['gate-1', 'gate-2'] };
    for (const [station, ids] of Object.entries(lanes)) {
      await page.goto(`/alarms?at=${station}`);
      const links = board(page, 'yard-status').locator('a.ys-packet');
      await expect(links).toHaveCount(ids.length);
      const hrefs = await links.evaluateAll((all) => all.map((a) => a.getAttribute('href')));
      expect(hrefs).toEqual(ids.map((id) => `/ux/jobs/${id}`));
    }
    // The garage's greens carry their short head, and a green whose packet
    // the server did not name says so.
    const garage = board(page, 'yard-status');
    await expect(garage).toContainText('abcdef01');
    await expect(garage.locator('.ys-stranded li').nth(1)).toContainText('fix/unnamed-green (no packet named)');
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

  // UNDO A FOLD FROM ITS ROW (design 2f75d67d Q1: "`boss car fold <car>
  // --undo` (also a yard control)", backlog 6e6ab9ac). The control asks
  // for the reason, calls the one door, shows the door's own words, and
  // then says what the car reads as NOW: backlog d2940c88 measured that
  // door answering "Nothing was written" after it had cleared the mark.
  test.describe('a folded car is undone from its row', () => {
    const CARRIER = 'a4d3f84e-0000-4000-8000-000000000000';
    const FOLDED = {
      id: 'c0ffee00-0000-4000-8000-000000000000', title: 'Warm the cache', branch: 'fix/folded',
      reason: 'waiting on a node', red_trains: 0, parked_since: '2026-09-18T20:00:00Z', folded_into: CARRIER,
    };
    const UNFOLDED = {
      ...FOLDED, folded_into: null,
      release: { review: 'run-1', verdict: 'RELEASE', reviewed_sha: 'abc', head: 'abc', head_matches: true, releasable: true },
    };
    const WHY = 'the two changes no longer land together';

    async function signedInAs(page: Page, role: string): Promise<void> {
      await page.route(/\/api\/session$/, (r) => json(r, {
        username: 'a@demo', employee_id: 'emp-001', role, policy_user: { id: 'emp-001', role },
      }));
      await page.route(EMPLOYEE_DETAIL, (r) => json(r, {
        id: 'emp-001', name: 'A', email: 'a@demo', role, department: 'exec', hire_date: '2020-01-01',
        status: 'active', location: 'HQ', employment_type: 'full-time', skills: [], certifications: [],
      }));
    }

    /** The dock with FOLDED on it. `answer` is the door's, and the car
     *  reads as `after` once it has been asked. Returns what was posted. */
    async function dock(
      page: Page,
      role: string,
      answer: Readonly<{ status: number; body: string }>,
      after: unknown,
    ): Promise<unknown[]> {
      await mocks(page);
      await signedInAs(page, role);
      const asked: unknown[] = [];
      await page.route(YARD_STATUS, (r) => json(r, { ...STATUS, held_cars: [asked.length > 0 ? after : FOLDED] }));
      await page.route(/\/api\/jobs\/[^/]+\/unfold$/, (r) => {
        expect(r.request().method()).toBe('POST');
        expect(r.request().url()).toContain(`/api/jobs/${FOLDED.id}/unfold`);
        asked.push(JSON.parse(r.request().postData() ?? 'null'));
        return r.fulfill({ status: answer.status, body: answer.body });
      });
      await page.goto('/alarms?at=dock');
      await expect(board(page, 'yard-status').getByRole('row').filter({ hasText: FOLDED.branch })).toBeVisible();
      return asked;
    }
    const rowOf = (page: Page) => board(page, 'yard-status').getByRole('row').filter({ hasText: FOLDED.branch });

    test('the reason is asked for, the door is asked once, and the row reads unfolded and releasable', async ({ page }) => {
      const asked = await dock(page, 'platform-admin',
        { status: 200, body: JSON.stringify({ car: FOLDED.id, carrier: CARRIER, claim: 'withdrawn', hold: FOLDED.reason }) }, UNFOLDED);
      const row = rowOf(page);
      await row.getByRole('button', { name: 'Undo fold' }).click();
      const go = row.getByRole('button', { name: 'Undo this fold' });
      await expect(go).toBeDisabled();
      await row.getByRole('textbox').fill('   ');
      await expect(go).toBeDisabled();
      await row.getByRole('textbox').fill(WHY);
      await go.click();
      await expect(row).toContainText('fold into car a4d3f84e undone; its claim on that car: withdrawn');
      await expect(row).toContainText('the car now reads: not folded, and held (waiting on a node)');
      await expect(row.locator('.ys-fold')).toHaveCount(0);
      await expect(row.getByRole('button', { name: /undo/i })).toHaveCount(0);
      await expect(row.getByRole('button', { name: 'Release' })).toBeVisible();
      expect(asked).toEqual([{ why: WHY, folded_into: CARRIER }]);
    });

    test('a refusal is the door’s words, and the fold that still stands can be asked about again', async ({ page }) => {
      const refusal = 'boss car fold --undo: REFUSED — carrier car a4d3f84e is aboard train 11111111 with car c0ffee00\'s commits. Nothing was written.';
      await dock(page, 'platform-admin', { status: 409, body: refusal }, FOLDED);
      const row = rowOf(page);
      await row.getByRole('button', { name: 'Undo fold' }).click();
      await row.getByRole('textbox').fill(WHY);
      await row.getByRole('button', { name: 'Undo this fold' }).click();
      await expect(row).toContainText(`HTTP 409 — ${refusal}`);
      await expect(row).toContainText('the car now reads: folded into car a4d3f84e');
      await row.getByRole('button', { name: 'Undo fold' }).click();
      // The reason already typed is not typed twice.
      await expect(row.getByRole('textbox')).toHaveValue(WHY);
    });

    // Backlog d2940c88: the mark was cleared, and the answer says nothing
    // was written. The row states both, and the same ask can be sent
    // again, which is how the door finishes a stopped undo.
    test('an answer that nothing was written is shown beside a car that reads unfolded', async ({ page }) => {
      const asked = await dock(page, 'platform-admin', { status: 409, body: 'Nothing was written.' }, UNFOLDED);
      const row = rowOf(page);
      await row.getByRole('button', { name: 'Undo fold' }).click();
      await row.getByRole('textbox').fill(WHY);
      await row.getByRole('button', { name: 'Undo this fold' }).click();
      await expect(row).toContainText('HTTP 409 — Nothing was written.');
      await expect(row).toContainText('the car now reads: not folded, and held (waiting on a node)');
      await row.getByRole('button', { name: 'Send the same undo again' }).click();
      await expect.poll(() => asked).toEqual([
        { why: WHY, folded_into: CARRIER },
        { why: WHY, folded_into: CARRIER },
      ]);
    });

    test('the door’s answer outlives the row when the car leaves the held lane', async ({ page }) => {
      await dock(page, 'platform-admin', { status: 500, body: 'the undo was answered, but the car could not be read back' },
        { ...FOLDED, id: 'other-car', branch: 'fix/other', folded_into: null });
      await rowOf(page).getByRole('button', { name: 'Undo fold' }).click();
      await rowOf(page).getByRole('textbox').fill(WHY);
      await rowOf(page).getByRole('button', { name: 'Undo this fold' }).click();
      const status = board(page, 'yard-status');
      await expect(status).toContainText('HTTP 500 — the undo was answered, but the car could not be read back');
      await expect(status).toContainText('not among the held cars');
      await expect(rowOf(page)).toHaveCount(0);
    });

    test('a session without the release role is offered no undo, and still reads the fold', async ({ page }) => {
      await dock(page, 'ceo', { status: 500, body: '' }, FOLDED);
      await expect(rowOf(page).locator('.ys-fold')).toContainText('folded into car a4d3f84e');
      await expect(rowOf(page).getByRole('button')).toHaveCount(0);
    });

    test('only a folded car offers an undo', async ({ page }) => {
      await mocks(page);
      await signedInAs(page, 'platform-admin');
      await page.route(YARD_STATUS, (r) => json(r, { ...STATUS, held_cars: [FOLDED, { ...UNFOLDED, id: 'b', branch: 'fix/plain' }] }));
      await page.goto('/alarms?at=dock');
      await expect(rowOf(page).getByRole('button', { name: 'Undo fold' })).toBeVisible();
      const plain = board(page, 'yard-status').getByRole('row').filter({ hasText: 'fix/plain' });
      await expect(plain.getByRole('button', { name: 'Release' })).toBeVisible();
      await expect(plain.getByRole('button', { name: /undo/i })).toHaveCount(0);
    });

    // A poll begun before the undo can answer after the read that follows
    // it. Drawn last, it would put the fold back on a row that has none.
    test('a yard read begun before the undo does not draw over the one after it', async ({ page }) => {
      await recordPageRequests(page);
      await page.clock.install();
      const asked = await dock(page, 'platform-admin', { status: 200, body: JSON.stringify({ carrier: CARRIER, claim: 'withdrawn' }) }, UNFOLDED);
      let answerOld!: () => void;
      const old = new Promise<void>((resolve) => { answerOld = resolve; });
      let polled = false;
      await page.route(YARD_STATUS, async (r) => {
        if (polled) return json(r, { ...STATUS, held_cars: [asked.length > 0 ? UNFOLDED : FOLDED] });
        polled = true;
        await old;
        return json(r, { ...STATUS, held_cars: [FOLDED] });
      });
      await page.clock.runFor(15_001);
      await expect.poll(() => polled).toBe(true);
      await rowOf(page).getByRole('button', { name: 'Undo fold' }).click();
      await rowOf(page).getByRole('textbox').fill(WHY);
      await rowOf(page).getByRole('button', { name: 'Undo this fold' }).click();
      await expect(rowOf(page)).toContainText('the car now reads: not folded');
      answerOld();
      // The late answer's body has been read and a frame painted since.
      await expect.poll(async () =>
        (await openedRequests(page)).filter((e) => YARD_STATUS.test(e.path)).every((e) => e.read),
      ).toBe(true);
      await nextFrame(page);
      // One look, not a retried one: the next poll would repair the row
      // before a retrying expectation gave up.
      const now = await rowOf(page).innerText();
      expect(now).toContain('the car now reads: not folded');
      expect(now).not.toContain('folded into car');
    });

    // A held-car link focuses its row (focusHeldRow). The 15 s poll must
    // not take the focus back out of the reason being typed.
    test('a poll leaves the focus in the reason of a deep-linked car', async ({ page }) => {
      await page.clock.install();
      await dock(page, 'platform-admin', { status: 409, body: '' }, FOLDED);
      let reads = 0;
      await page.route(YARD_STATUS, (r) => { reads += 1; return json(r, { ...STATUS, held_cars: [FOLDED] }); });
      await page.goto(needHref(FOLDED, { id: 'review', act: 'release' }));
      await expect(rowOf(page)).toBeFocused();
      await rowOf(page).getByRole('button', { name: 'Undo fold' }).click();
      await rowOf(page).getByRole('textbox').fill(WHY);
      for (const n of [2, 3]) {
        await page.clock.runFor(15_001);
        await expect.poll(() => reads).toBeGreaterThanOrEqual(n);
      }
      await expect(rowOf(page).getByRole('textbox')).toBeFocused();
      await expect(rowOf(page).getByRole('textbox')).toHaveValue(WHY);
    });

    for (const width of [390, 1280]) {
      test(`the reason and both buttons can be used at ${width}px`, async ({ page }) => {
        await page.setViewportSize({ width, height: 844 });
        await dock(page, 'platform-admin', { status: 409, body: 'Nothing was written.' }, FOLDED);
        const row = rowOf(page);
        await row.getByRole('button', { name: 'Undo fold' }).click();
        const box = row.getByRole('textbox');
        await expect(box).toBeFocused();
        for (const el of [box, row.getByRole('button', { name: 'Undo this fold' }), row.getByRole('button', { name: 'Cancel' })]) {
          const at = (await el.boundingBox())!;
          expect(at.x).toBeGreaterThanOrEqual(0);
          expect(at.x + at.width).toBeLessThanOrEqual(width);
        }
        expect((await box.boundingBox())!.width).toBeGreaterThanOrEqual(200);
        await row.getByRole('button', { name: 'Cancel' }).click();
        await expect(box).toHaveCount(0);
      });
    }
  });

  for (const station of ['gates', 'shed', 'arrivals', 'receiving', 'marshalling', 'shop-floor', 'publish', 'sensors']) {
    test(`${station} has no board here, and its panel leads on or says why not`, async ({ page }) => {
      await mocks(page);
      await page.goto(`/alarms?at=${station}`);
      await expect(page.locator(`${PANEL} [data-station-board]`)).toHaveCount(0);
      await expect(page.locator(`${PANEL} [data-no-boards]`)).toBeVisible();
      const on = onwardOf(station);
      const link = page.locator(`${PANEL} [data-onward]`);
      if (on.kind === 'none') {
        await expect(link).toHaveCount(0);
        await expect(page.locator(`${PANEL} [data-no-way-on]`)).toHaveText(on.why);
        return;
      }
      await expect(link).toHaveText(on.label);
      await link.click();
      await expect(page.locator(PANEL)).toHaveCount(0);
      await expect(page.getByRole('heading', { level: 1 })).not.toHaveText('No page at this address');
    });
  }

  test('an alarm for a region this page does not know is text with its reason, never a link back to the board', async ({ page }) => {
    await mocks(page);
    await page.route(YARD_REGIONS, (r) => json(r, {
      ...REGIONS,
      regions: [...REGIONS.regions, { name: 'siding', count: 1, state: 'troubled', why: 'a wagon stands here', trend: trend('x', 'hours') }],
    }));
    await page.goto('/alarms');
    const alarm = page.locator('[data-alarm="siding"]');
    await expect(alarm).toContainText('a wagon stands here');
    await expect(alarm.locator('[data-no-way-on]')).toBeVisible();
    await expect(page.locator('a[data-alarm="siding"]')).toHaveCount(0);
    await expect(page.locator('a[data-alarm="sensors"]')).toHaveCount(1);
  });
});
