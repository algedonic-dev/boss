// Purchase orders, vendor invoices and vendors — a 200 that is not the
// list the page reads (backlog d0900959; one PurchaseOrder type,
// d32ef6e0).
//
// Each of these pages read its lists with
// `Array.isArray(body) ? body : (body.data ?? [])`, so an error object
// answered with 200 was no rows: "Purchase order not found", "0 open
// POs", "$0.00 outstanding", stated as fact. A row that was not the row
// the type claimed threw in the template, outside the read's catch. Each
// list is now parsed once, at its fetch, as the finance tabs' are
// (5dbf54fa). The page-error guard in ./_test fails any test here whose
// page throws.

import { expect, test, type Page, type Route } from './_test';
import { mountPage } from './_helpers';
import { installSmokeMocks, signInWithPolicy } from './_smokeMocks';
import { FAILURE_MARKER } from './_routes';

const VENDOR = {
  id: 'vnd-1', name: 'Cascade Hop Farm', contact_name: null, contact_email: null, city: 'Yakima',
  state: 'WA', lead_time_days: 14, payment_terms: null, category: null, behavior: null,
};
const PO = {
  id: 'PO-1', vendor: 'vnd-1', status: 'submitted', placed_on: '2026-09-20', expected_on: '2026-09-30',
  received_on: null, lines: [{ part_sku: 'HOPS-CASCADE', qty: 4, unit_cost_cents: 2_500, currency: 'USD' }],
};
const BILL = {
  id: 'BILL-1', po_id: 'PO-1', vendor: 'vnd-1', vendor_invoice_no: 'INV-9', amount_cents: 10_000,
  currency: 'USD', received_on: '2026-09-25', matched_on: null, approved_on: null, paid_on: null,
  status: 'received', discrepancy_cents: null, discrepancy_kind: null, lines: [],
};
const ERROR_BODY = { error: 'inventory is unavailable' };

const ORDERS = '/api/inventory/orders';
const BILLS = '/api/inventory/vendor-invoices';
const VENDORS = '/api/inventory/vendors';
const PO_PAGE = '/finance/purchase-orders/PO-1';
const BILL_PAGE = '/finance/vendor-invoices/BILL-1';
const VENDOR_PAGE = '/finance/vendors/vnd-1';
const LIST_PAGE = '/finance/vendors';

type Answer = unknown | ((r: Route) => Promise<void>);

async function open(page: Page, path: string, answers: Readonly<Record<string, Answer>> = {}): Promise<void> {
  await installSmokeMocks(page);
  await signInWithPolicy(page);
  const bodies: Record<string, Answer> = { [ORDERS]: [PO], [BILLS]: [BILL], [VENDORS]: [VENDOR], ...answers };
  for (const [url, answer] of Object.entries(bodies)) {
    await page.route(new RegExp(`${url}$`), (r) =>
      typeof answer === 'function'
        ? (answer as (r: Route) => Promise<void>)(r)
        : r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(answer) }));
  }
  await mountPage(page, path);
}

const failures = (page: Page) => page.locator(`${FAILURE_MARKER}[role=alert]`);
const meta = (page: Page, label: string) =>
  page.locator('.detail-meta-item')
    .filter({ has: page.locator('.detail-meta-label', { hasText: new RegExp(`^${label}$`) }) })
    .locator('.detail-meta-value');
const fact = (page: Page, label: string) =>
  page.locator('dl.kv dt', { hasText: new RegExp(`^${label}$`) }).first().locator('xpath=following-sibling::dd[1]');

// ---------------------------------------------------------------- whole

test('a whole purchase order and its bill are drawn, nothing failed', async ({ page }) => {
  await open(page, PO_PAGE);
  await expect(page.locator('h1.detail-title')).toHaveText('vnd-1');
  await expect(meta(page, 'Total')).toHaveText('$100');
  await expect(meta(page, 'Bills')).toHaveText('1');
  await expect(meta(page, 'Billed')).toHaveText('$100');
  await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
});

test('a whole vendor invoice is drawn, nothing failed', async ({ page }) => {
  await open(page, BILL_PAGE);
  await expect(page.locator('h1.detail-title')).toHaveText('$100');
  await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
});

// --------------------------------------------- a primary read, every page

const PRIMARY: ReadonlyArray<readonly [string, string, string, unknown, string, string]> = [
  // [what, page, read, body, names, the claim it must not make]
  ['orders that are an error object', PO_PAGE, ORDERS, ERROR_BODY,
    `${ORDERS}: the answer is not a list of purchase orders (`, 'Purchase order not found'],
  ['orders that are null', PO_PAGE, ORDERS, null,
    `${ORDERS}: the answer is not a list of purchase orders (`, 'Purchase order not found'],
  ['orders in an envelope', PO_PAGE, ORDERS, { data: [PO] },
    `${ORDERS}: the answer is not a list of purchase orders (`, 'Purchase order not found'],
  ['an order with no lines', PO_PAGE, ORDERS, [{ ...PO, lines: null }], '(0.lines: ', 'Purchase order not found'],
  ['an order line with no cost', PO_PAGE, ORDERS, [{ ...PO, lines: [{ ...PO.lines[0], unit_cost_cents: null }] }],
    '(0.lines.0.unit_cost_cents: ', 'Purchase order not found'],
  ['invoices that are an error object', BILL_PAGE, BILLS, ERROR_BODY,
    `${BILLS}: the answer is not a list of vendor invoices (`, 'Vendor invoice not found'],
  ['an invoice with no amount', BILL_PAGE, BILLS, [{ ...BILL, amount_cents: null }],
    '(0.amount_cents: ', 'Vendor invoice not found'],
  ['vendors that are an error object', VENDOR_PAGE, VENDORS, ERROR_BODY,
    `${VENDORS}: the answer is not a list of vendors (`, 'Vendor not found'],
  ['a vendor with no lead time', VENDOR_PAGE, VENDORS, [{ ...VENDOR, lead_time_days: null }],
    '(0.lead_time_days: ', 'Vendor not found'],
  ['vendors that are an error object', LIST_PAGE, VENDORS, ERROR_BODY,
    `${VENDORS}: the answer is not a list of vendors (`, 'No vendors yet.'],
  ['a vendor with no lead time', LIST_PAGE, VENDORS, [{ ...VENDOR, lead_time_days: null }],
    '(0.lead_time_days: ', 'No vendors yet.'],
];

for (const [what, path, read, body, names, claim] of PRIMARY) {
  test(`${path}: ${what} is a failed read naming it, never "${claim}"`, async ({ page }) => {
    await open(page, path, { [read]: body });
    await expect(failures(page)).toHaveCount(1);
    await expect(failures(page)).toContainText(names);
    await expect(page.getByText(claim, { exact: true })).toHaveCount(0);
  });
}

// ------------------------------------------- a side read, its own failure

const SIDE_FAILURES: ReadonlyArray<readonly [string, Answer]> = [
  ['an error object', ERROR_BODY],
  ['not JSON', (r: Route) => r.fulfill({ status: 200, contentType: 'application/json', body: 'not json' })],
  ['unreachable', (r: Route) => r.abort('connectionrefused')],
  ['a 503', (r: Route) => r.fulfill({ status: 503, body: 'down' })],
];

for (const [what, answer] of SIDE_FAILURES) {
  test(`${PO_PAGE}: invoices that are ${what} fail alone, and the order's bills are unknown, not 0`, async ({ page }) => {
    await open(page, PO_PAGE, { [BILLS]: answer });
    await expect(page.locator('h1.detail-title')).toHaveText('vnd-1');
    await expect(meta(page, 'Total')).toHaveText('$100');
    await expect(failures(page)).toHaveCount(1);
    await expect(failures(page)).toContainText(`Couldn't load vendor invoices — ${BILLS}`);
    await expect(meta(page, 'Bills')).toHaveText('?');
    await expect(meta(page, 'Billed')).toHaveText('?');
    await expect(page.getByRole('heading', { name: 'Vendor invoices (?)' })).toBeVisible();
    await expect(page.getByText('No invoices received against this PO.')).toHaveCount(0);
  });

  test(`${VENDOR_PAGE}: orders that are ${what} fail alone, and the PO figures are unknown`, async ({ page }) => {
    await open(page, VENDOR_PAGE, { [ORDERS]: answer });
    await expect(page.locator('h1.detail-title')).toHaveText('Cascade Hop Farm');
    await expect(failures(page)).toHaveCount(1);
    await expect(failures(page)).toContainText(`Couldn't load purchase orders — ${ORDERS}`);
    await expect(meta(page, 'Open POs')).toHaveText('?');
    await expect(meta(page, 'Outstanding')).toHaveText('$100');
    await expect(page.getByText('No purchase orders for this vendor yet.')).toHaveCount(0);
  });

  test(`${VENDOR_PAGE}: invoices that are ${what} fail alone, and the bill figures are unknown`, async ({ page }) => {
    await open(page, VENDOR_PAGE, { [BILLS]: answer });
    await expect(failures(page)).toHaveCount(1);
    await expect(failures(page)).toContainText(`Couldn't load vendor invoices — ${BILLS}`);
    await expect(meta(page, 'Open POs')).toHaveText('1');
    await expect(meta(page, 'Outstanding')).toHaveText('?');
    await expect(page.getByText('No invoices received from this vendor yet.')).toHaveCount(0);
  });

  test(`${LIST_PAGE}: orders and invoices that are ${what} fail alone, and their columns are unknown`, async ({ page }) => {
    await open(page, LIST_PAGE, { [ORDERS]: answer, [BILLS]: answer });
    await expect(failures(page)).toHaveCount(2);
    await expect(failures(page).nth(0)).toContainText(`Couldn't load purchase orders — ${ORDERS}`);
    await expect(failures(page).nth(1)).toContainText(`Couldn't load vendor invoices — ${BILLS}`);
    const cells = page.locator('table.data-table tbody tr td');
    for (const column of [5, 6, 7]) await expect(cells.nth(column)).toHaveText('?');
  });
}

test('a pending invoices read holds no figure on the order, and is not "none"', async ({ page }) => {
  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => { release = resolve; });
  await open(page, PO_PAGE, { [BILLS]: async (r: Route) => { await held; await r.fulfill({ json: [BILL] }); } });
  await expect(meta(page, 'Bills')).toHaveText('?');
  await expect(page.getByText('No invoices received against this PO.')).toHaveCount(0);
  release();
  await expect(meta(page, 'Bills')).toHaveText('1');
});

// ------------------------------------------------ what a PO may leave out

test('a draft with no vendor or date is drawn with a dash for each', async ({ page }) => {
  // A draft may be a bare identity (boss-inventory PurchaseOrder).
  await open(page, PO_PAGE, { [ORDERS]: [{ ...PO, status: 'draft', vendor: null, placed_on: null, expected_on: null, lines: [] }] });
  await expect(page.locator('h1.detail-title')).toHaveText('No vendor yet');
  await expect(page.locator('.detail-tagline')).toHaveText('Placed — · expected —');
  for (const label of ['Vendor', 'Placed', 'Expected', 'Received']) await expect(fact(page, label)).toHaveText('—');
  await expect(page.locator(FAILURE_MARKER)).toHaveCount(0);
});

test("the vendor page draws a dash for an order's missing dates", async ({ page }) => {
  await open(page, VENDOR_PAGE, { [ORDERS]: [{ ...PO, status: 'draft', placed_on: null, expected_on: null }], [BILLS]: [] });
  const cells = page.locator('table.data-table tbody tr', { hasText: 'PO-1' }).locator('td');
  for (const column of [2, 3, 4]) await expect(cells.nth(column)).toHaveText('—');
});

test('an order that buys one part on two lines draws both', async ({ page }) => {
  // The server asks nothing about a repeated part, so it is an answer.
  await open(page, PO_PAGE, { [ORDERS]: [{ ...PO, lines: [PO.lines[0], { ...PO.lines[0], qty: 2 }] }] });
  await expect(meta(page, 'Lines')).toHaveText('2');
  await expect(meta(page, 'Total')).toHaveText('$150');
  await expect(page.locator('td.mono', { hasText: 'HOPS-CASCADE' })).toHaveCount(2);
});

// -------------------------------------------------- a refusal is worded

test('a refused vendors read says the server refused, with its reason', async ({ page }) => {
  await open(page, LIST_PAGE, { [VENDORS]: (r: Route) => r.fulfill({ status: 403, body: 'emp-x may read no vendors' }) });
  await expect(failures(page)).toHaveText(
    `Couldn't load vendors — the server refused this session: ${VENDORS}: HTTP 403: emp-x may read no vendors`);
});

// ------------------------------------------------------------- the guest

for (const [what, body] of [['an error object', ERROR_BODY], ['a list', []], ['null', null]] as const) {
  test(`a guest's feedback read that answers ${what} is said, never an empty track`, async ({ page }) => {
    await page.route('**/api/**', (r) => r.fulfill({ json: [] }));
    await page.route(/\/api\/session$/, (r) => r.fulfill({ json: { username: 'guest', role: 'audit-readonly' } }));
    await page.route(/\/api\/jobs\/live$/, (r) => r.fulfill({ json: { counts: {}, open_total: 0, recent: [], sim_clock: {} } }));
    await page.route(/\/api\/jobs\/summary(\?|$)/, (r) => r.fulfill({ json: { counts: {}, total: 0 } }));
    await page.route(/\/api\/jobs\?kind=user-feedback/, (r) =>
      r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) }));
    await page.goto('/me');
    await expect(page.getByText('Welcome to Algedonic Ales')).toBeVisible();
    await expect(page.locator(`p${FAILURE_MARKER}[role=alert]`)).toContainText(
      /Couldn't load the feedback track — \/api\/jobs\?kind=user-feedback.*not a \{data: \[\.\.\.\]\} envelope/);
  });
}
