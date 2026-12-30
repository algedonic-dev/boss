// THE ETA ON EVERY ALARM (David, feedback 67ad35e5: "ETAs on all the
// alarms that have been looked into and ditto for attention items";
// design 1ef7c771). One line under each entry, for troubled and attention
// alike, and a link to the plan's packet in the station's panel.

import { expect, test, type Page } from './_test';
import { YARD_REGIONS, installSmokeMocks } from './_smokeMocks';
import { REGION_NAMES } from '../../src/it/yard/regions';

const NOW = '2026-11-08T15:00:00Z';
const PACKET = '67ad35e5-35e3-476f-a454-d988b9a1141b';

const PLANS: Readonly<Record<string, Readonly<{ state: string; plan: unknown }>>> = {
  gates: { state: 'troubled', plan: { plans: 1, packet: PACKET, owner: 'agent-claude', eta_utc: '2026-11-08T17:30:00Z', eta_ok: true } },
  dock: { state: 'attention', plan: { plans: 2, packet: PACKET, owner: 'agent-codex', eta_utc: '2026-11-08T12:00:00Z', eta_ok: true } },
  shed: { state: 'attention', plan: { plans: 0, eta_ok: false } },
};

async function open(page: Page, path: string): Promise<void> {
  await installSmokeMocks(page);
  await page.addInitScript('window.__BOSS_FLIGHTS__ = { flights: [] }');
  await page.route(YARD_REGIONS, (r) => r.fulfill({ json: {
    window_hours: 24, now: NOW, plans_unplaced: [{ packet: PACKET, alarm_region: 'station waits' }],
    regions: REGION_NAMES.map((name) => ({
      name, count: 1, unit: 'things', state: 'clear', why: 'fine', ...PLANS[name],
      trend: { metric: 'crossings', unit: 'per day', current: 4, previous: 4, samples: 4, previous_samples: 4 },
    })),
  } }));
  await page.goto(path);
}

for (const width of [390, 800, 1280]) {
  test(`every alarm says who has looked into it and by when, at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, '/alarms');
    const line = (name: string) => page.locator(`[data-alarm="${name}"] [data-plan]`);
    await expect(line('gates')).toHaveText('ETA 8 Nov 17:30Z · agent-claude');
    await expect(line('gates')).toHaveAttribute('data-tone', 'ok');
    await expect(line('dock')).toHaveText('ETA passed 3h ago · agent-codex · +1 plan');
    await expect(line('dock')).toHaveAttribute('data-tone', 'err');
    await expect(line('shed')).toHaveText('no plan found in the work this page reads');
    // A passed promise leaves the station's state as the server judged it.
    await expect(page.locator('[data-alarm="dock"]')).toHaveAttribute('data-state', 'attention');
    const over = await page.locator('[data-alarms]').evaluate((e) => e.scrollWidth - e.clientWidth);
    expect(over).toBeLessThanOrEqual(0);
  });
}

test('a plan naming no station is said, with its packet', async ({ page }) => {
  await open(page, '/alarms');
  const said = page.locator('[data-plan-unplaced]');
  await expect(said).toContainText('A plan names “station waits”, which is no station here');
  await expect(said.locator('a')).toHaveAttribute('href', `/ux/jobs/${PACKET}`);
});

test("the open station's panel links to the plan's packet, and an alarm with no plan found links to none", async ({ page }) => {
  await open(page, '/alarms?at=dock');
  await expect(page.locator('[data-plan-packet] a')).toHaveAttribute('href', `/ux/jobs/${PACKET}`);
  await open(page, '/alarms?at=shed');
  await expect(page.locator('[data-map-panel]')).toBeVisible();
  await expect(page.locator('[data-plan-packet]')).toHaveCount(0);
});
