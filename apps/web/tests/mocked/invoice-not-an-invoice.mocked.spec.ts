// /finance/invoices/<id> on a detail read that is not an Invoice
// (backlog 3998026a, from build run 2456e9db). The page cast any 2xx
// body to Invoice, so the template threw "Cannot read properties of
// undefined (reading 'reduce')" — outside the read's catch, so the page
// died on "Loading invoice…" instead of saying the read failed. No crawl
// ever opened an invoice page, so nothing had met it.
//
// _test.ts fails every spec here on an uncaught page error.

import { expect, test, type Page, type Route } from './_test';
import { FAILURE_MARKER } from './_routes';
import { installSmokeMocks, signInWithPolicy } from './_smokeMocks';

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const url = (id: string): string => `/api/commerce/invoices/${id}`;

const invoice = (id: string, amount_cents: number) => ({
  id, account_id: 'acct-1', issued_on: '2026-11-01', due_on: '2026-12-01', paid_on: null,
  status: 'outstanding', amount_cents, currency: 'USD', tax_cents: 0, tax_jurisdiction: null, payment_method: null,
  line_items: [{
    id: `${id}-l1`, invoice_id: id, revenue_category: 'sponsorship', amount_cents, currency: 'USD',
    description: `Line of ${id}`, ref_id: null,
  }],
});

async function answer(page: Page, id: string, body: unknown, status = 200): Promise<void> {
  await page.route((u) => u.pathname === url(id), (r) => json(r, body, status));
}

async function signIn(page: Page): Promise<void> {
  await installSmokeMocks(page);
  await signInWithPolicy(page);
}

const title = (page: Page) => page.locator('h1.detail-title');

test('control: a whole invoice renders its total and its lines', async ({ page }) => {
  await signIn(page);
  await answer(page, 'inv-1', invoice('inv-1', 4_250));
  await page.goto('/finance/invoices/inv-1');
  await expect(title(page)).toHaveText('$42.50');
  await expect(page.getByRole('cell', { name: 'Line of inv-1' })).toBeVisible();
  await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
});

test('control: a 404 says there is no such invoice', async ({ page }) => {
  await signIn(page);
  await answer(page, 'inv-1', { error: 'no invoice with ID inv-1' }, 404);
  await page.goto('/finance/invoices/inv-1');
  await expect(title(page)).toHaveText('Invoice not found');
  await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
});

for (const [what, body, why] of [
  ['an error envelope', { error: 'commerce is unavailable' }, '(id: '],
  ["the mocked floor's []", [], '('],
  ['null', null, '('],
  ['an invoice with no line_items', { ...invoice('inv-1', 100), line_items: undefined }, '(line_items: '],
] as const) {
  test(`${what} under a 200 is a failed read, named, and throws nothing`, async ({ page }) => {
    await signIn(page);
    await answer(page, 'inv-1', body);
    await page.goto('/finance/invoices/inv-1');
    await expect(title(page)).toHaveText('Failed to load invoice');
    const failed = page.locator(FAILURE_MARKER);
    await expect(failed).toContainText(`${url('inv-1')}: the answer is not an Invoice ${why}`);
    await expect(failed).toHaveAttribute('role', 'alert');
  });
}

test("a body that lands after the reader moved on is not drawn under the next invoice's address", async ({ page }) => {
  await signIn(page);
  await answer(page, 'inv-a', invoice('inv-a', 4_250));
  await answer(page, 'inv-b', invoice('inv-b', 7_500));
  // Hold inv-a between its headers and its body: the read was checked for
  // cancellation before the body, never after it.
  await page.addInitScript(() => {
    const original = Response.prototype.json;
    Response.prototype.json = async function (this: Response): Promise<unknown> {
      if (!this.url.endsWith('/api/commerce/invoices/inv-a')) return original.call(this);
      document.documentElement.dataset['heldBody'] = 'waiting';
      await new Promise<void>((resolve) => window.addEventListener('release-held-body', () => resolve(), { once: true }));
      const body: unknown = await original.call(this);
      setTimeout(() => { document.documentElement.dataset['heldBody'] = 'delivered'; }, 0);
      return body;
    };
  });
  await page.goto('/finance/invoices/inv-a');
  await expect(page.locator('html')).toHaveAttribute('data-held-body', 'waiting');
  await page.evaluate(() => {
    history.pushState({}, '', '/finance/invoices/inv-b');
    window.dispatchEvent(new PopStateEvent('popstate'));
  });
  await expect(title(page)).toHaveText('$75.00');
  await page.evaluate(() => window.dispatchEvent(new Event('release-held-body')));
  await expect(page.locator('html')).toHaveAttribute('data-held-body', 'delivered');
  await expect(title(page)).toHaveText('$75.00');
  await expect(page.getByRole('cell', { name: 'Line of inv-a' })).toHaveCount(0);
});
