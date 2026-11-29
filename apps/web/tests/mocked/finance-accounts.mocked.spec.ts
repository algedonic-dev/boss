// /finance?tab=accounts — the Financial accounts tab (design 02894662,
// backlog e955e8e9: Algedonic's first product outcome, "a live
// Financial Accounts view in the Finance station that shows our
// available Stripe balance").
//
// What the tab PROMISES, against a stub ledger: the available balance
// as the headline with pending beside it; a reading older than 30
// minutes or an unreadable key drawn as trouble, beside the old figure
// and never as a zero; and a ledger that cannot answer drawn as a
// failed read, never as "no accounts".

import { expect, test, type Page, type Route } from './_test';
import { mountPage } from './_helpers';
import { installSmokeMocks } from './_smokeMocks';
import { FAILURE_MARKER } from './_routes';

const PATH = '/finance?tab=accounts';

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const ACCOUNT = {
  id: 'stripe-balance',
  provider: 'stripe',
  label: 'Stripe balance',
  balances: [{ currency: 'usd', available_cents: 123_456, pending_cents: 4_200 }],
  observed_at: '2026-11-18T02:15:07Z',
  polled_at: '2026-11-18T02:15:00Z',
  stale: false,
  unreadable: null,
};

async function serve(page: Page, answer: (r: Route) => Promise<void>): Promise<void> {
  await installSmokeMocks(page);
  await page.route(/\/api\/ledger\/financial-accounts$/, answer);
}

const tab = (page: Page) => page.locator('.financial-accounts-tab');

test('the live balance: available as the headline, pending beside it, and when Stripe stated it', async ({ page }) => {
  await serve(page, (r) => json(r, { as_of: '2026-11-18T02:20:00Z', data: [ACCOUNT] }));
  await mountPage(page, PATH);
  await expect(page.getByRole('tab', { name: 'Financial accounts', exact: true })).toHaveAttribute('aria-selected', 'true');
  const account = tab(page).locator('[data-account="stripe-balance"]');
  await expect(account).toContainText('Stripe balance');
  await expect(account.locator('.financial-account-available')).toContainText('1,234.56');
  await expect(account.locator('.financial-account-pending')).toContainText('42.00');
  await expect(account).toContainText('As of Nov 18, 2026, 02:15 UTC');
  await expect(account.locator('.financial-account-trouble')).toHaveCount(0);
});

test('a stale reading is trouble beside its figure, never a live one', async ({ page }) => {
  await serve(page, (r) => json(r, { as_of: '2026-11-18T03:00:00Z', data: [{ ...ACCOUNT, stale: true }] }));
  await mountPage(page, PATH);
  const account = tab(page).locator('[data-account="stripe-balance"]');
  await expect(account.locator('.financial-account-trouble')).toContainText('Stale');
  await expect(account.locator('.financial-account-trouble')).toHaveAttribute('role', 'alert');
  await expect(account.locator('.financial-account-available')).toContainText('1,234.56');
});

test('an unreadable key names its alarm, and a never-read account shows no zero', async ({ page }) => {
  const why = 'the last poll at 2026-11-18T02:30:00+00:00 read no balance; the alarm sensor_unreadable:stripe-balance says why';
  await serve(page, (r) =>
    json(r, { as_of: '2026-11-18T02:31:00Z', data: [{ ...ACCOUNT, balances: [], observed_at: null, stale: true, unreadable: why }] }));
  await mountPage(page, PATH);
  const account = tab(page).locator('[data-account="stripe-balance"]');
  await expect(account.locator('.financial-account-trouble')).toContainText('sensor_unreadable:stripe-balance');
  await expect(account.locator('.financial-account-available')).toHaveCount(0);
  await expect(account).not.toContainText('$0');
});

test('a ledger that cannot answer is a failed read, never "no accounts"', async ({ page }) => {
  await serve(page, (r) => r.fulfill({ status: 502, contentType: 'text/plain', body: 'the sensor record is unreachable' }));
  await mountPage(page, PATH);
  await expect(page.locator(FAILURE_MARKER).filter({ hasText: 'Financial accounts unavailable.' })).toBeVisible();
  await expect(page.locator(FAILURE_MARKER).first()).toContainText('HTTP 502');
  await expect(tab(page)).not.toContainText('No financial accounts');
});
