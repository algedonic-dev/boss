import { expect, test, type Page, type Route } from './_test';
import { mountPage } from './_helpers';
import { installSmokeMocks, signInWithPolicy } from './_smokeMocks';

const WORKFLOW_KIND = 'seasonal-release';
const SPEND_READ = /\/api\/agent-runs\/cost(?:\?|$)/;
const SINCE = '2026-11-19T14:00:00.000Z';

function bucket(key: string, runs: number, usd_micros: number | null, unpriced_runs = 0) {
  return { key, runs, usd_micros, unpriced_runs, pricing_basis: usd_micros === null ? null : 'metered', blended_runs: 0 };
}

async function openWorkflow(page: Page, spend: (route: Route) => Promise<void>) {
  await page.clock.setFixedTime(new Date('2026-11-26T14:00:00Z'));
  await installSmokeMocks(page);
  await signInWithPolicy(page);
  await page.route(SPEND_READ, spend);
  await mountPage(page, `/engineering/registry/${WORKFLOW_KIND}`, { titleMatch: /^Seasonal Release$/ });
  return page.locator('section').filter({ has: page.getByRole('heading', { name: 'Direct agent spend' }) });
}

test('the workflow shows only its recorded direct spend by step and the cutoff it requested', async ({ page }) => {
  const panel = await openWorkflow(page, async (route) => {
    const query = new URL(route.request().url()).searchParams;
    expect(query.get('workflow_kind')).toBe(WORKFLOW_KIND);
    expect(query.get('since')).toBe(SINCE);
    await route.fulfill({ json: {
      workflow_kind: WORKFLOW_KIND,
      since: '2026-11-19T14:00:00Z',
      summary: { runs: 5 },
      protocols: { by_protocol: [{
        workflow_kind: WORKFLOW_KIND,
        spend: bucket(WORKFLOW_KIND, 5, null, 2),
        by_step: [
          { ...bucket('finish', 2, 125, 0), pricing_basis: 'blended', blended_runs: 1 },
          bucket('former-step', 1, 0),
          bucket('start', 1, null, 1),
        ],
        no_step: bucket('no-step', 1, null, 1),
      }] },
    } });
  });

  await expect(panel).toContainText('2026-11-19 14:00:00 UTC');
  await expect(panel.getByRole('row', { name: /Workflow total/ })).toHaveText(/5\s*Unknown\s*2 unpriced/);
  await expect(panel.getByRole('row', { name: /finish/ })).toHaveText(/\$0\.000125\s+Blended estimate\s+\(1 blended\)/);
  await expect(panel.getByRole('row', { name: /former-step/ })).toHaveText(/\$0\.00\s+Metered/);
  await expect(panel.getByRole('row', { name: /start/ })).toHaveText(/Unknown\s*1 unpriced/);
  await expect(panel.getByRole('row', { name: /Step unrecorded/ })).toHaveText(/Unknown\s*1 unpriced/);
});

test('a successful scoped read with no runs has its own empty state', async ({ page }) => {
  const panel = await openWorkflow(page, (route) => route.fulfill({ json: {
    workflow_kind: WORKFLOW_KIND, since: SINCE, summary: { runs: 0 }, protocols: { by_protocol: [] },
  } }));
  await expect(panel.getByText('No recorded runs in this period.')).toBeVisible();
});

test('an older response that ignored workflow scope cannot be displayed as empty', async ({ page }) => {
  const panel = await openWorkflow(page, (route) => route.fulfill({ json: { summary: { runs: 0 } } }));
  await expect(panel.getByRole('alert')).toContainText('Direct agent spend unavailable');
  await expect(panel.getByText('No recorded runs in this period.')).toHaveCount(0);
});

test('a refused spend read leaves the workflow available', async ({ page }) => {
  const panel = await openWorkflow(page, (route) => route.fulfill({ status: 403 }));
  await expect(panel.getByRole('alert')).toContainText('HTTP 403');
  await expect(page.getByRole('heading', { name: 'Seasonal Release' })).toBeVisible();
});
