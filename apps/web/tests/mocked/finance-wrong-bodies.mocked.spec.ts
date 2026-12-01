// /finance — a 200 that is not the statement the tab draws (backlog
// 5dbf54fa, found by the landed review of car 2f9c537a).
//
// finance/ledger.ts cast every answer to the type its caller named
// (`(await r.json()) as T`), and PO Approvals cast its list the same
// way. A statement whose total was null drew "—" where the money goes,
// and one with no rows threw in the template, outside the read's catch.
// Each read is now parsed at the fetch, as the invoice page's is (car
// 2f9c537a): a wrong body is the tab's failed read, naming the read and
// the first field that is wrong. The page-error guard in ./_test fails
// any test here whose tab throws.

import { expect, test, type Page, type Route } from './_test';
import { mountPage } from './_helpers';
import { emptyLedgerStatement, installSmokeMocks } from './_smokeMocks';
import { FAILURE_MARKER } from './_routes';

const PATH = '/finance';

const json = (r: Route, body: unknown): Promise<void> =>
  r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });

/// The whole answer of a ledger statement, from the floor every crawl
/// stands on, with what one test changes about it.
const statement = (path: string, change: Record<string, unknown> = {}): Record<string, unknown> =>
  ({ ...(emptyLedgerStatement(`http://fixture.invalid/api/ledger/${path}`) as Record<string, unknown>), ...change });

const LINE = { account_code: '4200', account_name: 'Sponsorship revenue', amount_cents: 100 };
const TEXT_MONEY = { ...LINE, amount_cents: '100' };
const TB_ROW = {
  account_code: '1000', account_name: 'Cash', kind: 'asset', normal_side: 'debit',
  debit_total_cents: 125_000, credit_total_cents: 0, balance_cents: 125_000, currency: 'USD',
};
const ENTRY = {
  id: 'ent-0001', fact_id: 'fact-0001', posted_on: '2026-09-02', memo: 'Opening cash',
  rule_version: 1, fact_kind: 'manual', fact_source_table: null, fact_source_id: null,
};
const DETAIL = {
  ...ENTRY, fact_payload: {},
  lines: [{ account_code: '1000', account_name: 'Cash', debit_cents: 125_000, credit_cents: 0,
    currency: 'USD', memo: null, sort_order: 0 }],
};
const PERIOD = {
  id: 'per-2026-09', kind: 'month', starts_on: '2026-09-01', ends_on: '2026-09-30', status: 'open',
  locked_at: null, locked_by: null, locked_rule_version: null, locked_checksum: null,
  entry_count: 1, total_debits: 100, total_credits: 100,
};
const FILING = {
  id: 'tf-0001', kind: 'sales', jurisdiction: 'US-CA', period_start: '2026-08-01', period_end: '2026-08-31',
  due_on: '2026-09-20', filed_on: null, amount_cents: 800, liability_account: '2300', status: 'accrued', provider: 'self',
};
const PO = {
  id: 'po-0001', vendor: 'vendor-0001', status: 'draft', placed_on: '2026-09-20', expected_on: '2026-09-30',
  received_on: null,
  lines: [{ part_sku: 'HOPS-CASCADE', qty: 4, unit_cost_cents: 2_500, currency: 'USD' }],
};

const panel = (page: Page) => page.locator('.tab-panel');
const failures = (page: Page) => page.locator(FAILURE_MARKER);

async function open(page: Page, tab: string, read: RegExp, body: unknown): Promise<void> {
  await installSmokeMocks(page);
  await page.route(read, (r) => json(r, body));
  await mountPage(page, `${PATH}?tab=${tab}`);
}

const READS = {
  income: /\/api\/ledger\/income-statement(\?|$)/,
  sheet: /\/api\/ledger\/balance-sheet(\?|$)/,
  runoff: /\/api\/ledger\/deferred-revenue-runoff(\?|$)/,
  cash: /\/api\/ledger\/cash-flow(\?|$)/,
  trial: /\/api\/ledger\/trial-balance(\?|$)/,
  periods: /\/api\/ledger\/periods$/,
  entries: /\/api\/ledger\/entries\?account_code=/,
  detail: /\/api\/ledger\/entries\/ent-0001$/,
  tax: /\/api\/ledger\/tax-liability$/,
  accounts: /\/api\/ledger\/accounts$/,
  orders: /\/api\/inventory\/orders$/,
} as const;

/// [what is wrong, tab, read, body, what the line starts with, what it names]
const CASES: ReadonlyArray<readonly [string, string, RegExp, unknown, string, string]> = [
  ['an income statement with no totals', 'income-statement', READS.income,
    statement('income-statement', { total_revenue_cents: null }),
    'Ledger unavailable.', 'the answer is not an income statement (total_revenue_cents: '],
  ['an income statement that is a list', 'income-statement', READS.income, [],
    'Ledger unavailable.', 'the answer is not an income statement'],
  ['a revenue line whose amount is text', 'income-statement', READS.income,
    statement('income-statement', { revenue: [TEXT_MONEY] }),
    'Ledger unavailable.', '(revenue.0.amount_cents: '],
  ['a balance sheet with no assets', 'balance-sheet', READS.sheet,
    statement('balance-sheet', { assets: undefined }),
    'Ledger unavailable.', 'the answer is not a balance sheet (assets: '],
  ['a balance sheet with no equity total', 'balance-sheet', READS.sheet,
    statement('balance-sheet', { total_equity_cents: null }),
    'Ledger unavailable.', '(total_equity_cents: '],
  ['a runoff month with no amount', 'balance-sheet', READS.runoff,
    statement('deferred-revenue-runoff', { months: [{ month: '2026-10-01' }] }),
    'Runoff projection unavailable.', 'the answer is not a runoff projection (months.0.amount_cents: '],
  ['a cash flow with no ending cash', 'cash-flow', READS.cash,
    statement('cash-flow', { cash_end_cents: null }),
    'Ledger unavailable.', 'the answer is not a cash flow statement (cash_end_cents: '],
  ['a trial balance with no debit total', 'trial-balance', READS.trial,
    statement('trial-balance', { total_debits_cents: null }),
    'Ledger unavailable.', 'the answer is not a trial balance (total_debits_cents: '],
  ['a trial balance row with no balance', 'trial-balance', READS.trial,
    statement('trial-balance', { rows: [{ ...TB_ROW, balance_cents: null }] }),
    'Ledger unavailable.', '(rows.0.balance_cents: '],
  ['a trial balance that is an error envelope', 'trial-balance', READS.trial, { error: 'ledger down' },
    'Ledger unavailable.', 'the answer is not a trial balance (as_of: '],
  ['periods that are not a list', 'trial-balance', READS.periods, { error: 'ledger down' },
    "Couldn't load ledger periods", 'the answer is not a list of periods'],
  ['a period with no debit total', 'trial-balance', READS.periods, [{ ...PERIOD, total_debits: null }],
    "Couldn't load ledger periods", '(0.total_debits: '],
  ['a tax summary with no filings', 'tax-liability', READS.tax,
    statement('tax-liability', { accrued_filings: undefined }),
    'Tax liability unavailable.', 'the answer is not a tax liability summary (accrued_filings: '],
  ['a tax liability with no balance', 'tax-liability', READS.tax,
    statement('tax-liability', { liabilities: [{ account_code: '2300', account_name: 'Sales tax', balance_cents: null }] }),
    'Tax liability unavailable.', '(liabilities.0.balance_cents: '],
  ['a next filing with no amount', 'tax-liability', READS.tax,
    statement('tax-liability', { next_due: { ...FILING, amount_cents: null } }),
    'Tax liability unavailable.', '(next_due.amount_cents: '],
  ['orders that are not a list', 'approvals', READS.orders, { error: 'inventory down' },
    "Couldn't load purchase orders", 'the answer is not a list of purchase orders'],
  ['an order with no lines', 'approvals', READS.orders, [{ ...PO, lines: null }],
    "Couldn't load purchase orders", '(0.lines: '],
  ['an order line with no cost', 'approvals', READS.orders,
    [{ ...PO, lines: [{ ...PO.lines[0], unit_cost_cents: null }] }],
    "Couldn't load purchase orders", '(0.lines.0.unit_cost_cents: '],
];

for (const [what, tab, read, body, opens, names] of CASES) {
  test(`${what} is a failed read naming the field`, async ({ page }) => {
    await open(page, tab, read, body);
    const failed = panel(page).locator(FAILURE_MARKER);
    await expect(failed).toHaveCount(1);
    await expect(failed).toContainText(opens);
    await expect(failed).toContainText(names);
    await expect(failed).toHaveAttribute('role', 'alert');
  });
}

test('a direct cash flow answered in the other shape is a failed read, never blank money', async ({ page }) => {
  // The one path answers two shapes. A server that does not know
  // `method=direct` answers the indirect one.
  await open(page, 'cash-flow', READS.cash, statement('cash-flow'));
  await expect(failures(page)).toHaveCount(0);
  await panel(page).getByRole('tab', { name: 'Direct', exact: true }).click();
  await expect(failures(page)).toContainText('the answer is not a direct cash flow statement (method: ');
});

test('entries that are not a list, and an entry with no lines, are failed reads', async ({ page }) => {
  await installSmokeMocks(page);
  await page.route(READS.trial, (r) => json(r, statement('trial-balance', { rows: [TB_ROW] })));
  let entries: unknown = { error: 'ledger down' };
  await page.route(READS.entries, (r) => json(r, entries));
  await page.route(READS.detail, (r) => json(r, { ...DETAIL, lines: null }));
  await mountPage(page, `${PATH}?tab=trial-balance`);

  await page.locator('tr.tb-row', { hasText: 'Cash' }).click();
  await expect(failures(page)).toContainText('the answer is not a list of entries');

  await page.locator('tr.tb-row', { hasText: 'Cash' }).click();
  entries = [ENTRY];
  await page.locator('tr.tb-row', { hasText: 'Cash' }).click();
  await page.locator('tr.tb-row', { hasText: 'Opening cash' }).click();
  await expect(failures(page)).toContainText('Entry unavailable.');
  await expect(failures(page)).toContainText('the answer is not a journal entry (lines: ');
  await expect(page.getByRole('button', { name: 'Reverse this entry' })).toHaveCount(0);
});

test('a linked fact whose entries are not a list is a failed read, never "no entry"', async ({ page }) => {
  await installSmokeMocks(page);
  await page.route(/\/api\/ledger\/entries\?fact_id=/, (r) => json(r, [{ ...ENTRY, id: null }]));
  await mountPage(page, `${PATH}?tab=trial-balance&fact=fact-0001`);
  await expect(failures(page)).toContainText('the answer is not a list of entries (0.id: ');
});

test('a new entry whose accounts cannot be read says so, never an empty account list', async ({ page }) => {
  await installSmokeMocks(page);
  await page.route(READS.accounts, (r) => json(r, { error: 'ledger down' }));
  await mountPage(page, '/finance/journal-entries/new');
  await expect(failures(page)).toContainText("Couldn't load the chart of accounts");
  await expect(failures(page)).toContainText('the answer is not a list of ledger accounts');
  await expect(page.locator('.ni-lines-table')).toHaveCount(0);
});

test('the monthly close package names why a statement was left out of the ZIP', async ({ page }) => {
  await installSmokeMocks(page);
  await page.route(READS.trial, (r) => json(r, statement('trial-balance', { total_debits_cents: null })));
  await mountPage(page, PATH);
  await page.getByRole('button', { name: 'Monthly close package' }).click();
  const dialog = page.getByRole('dialog', { name: 'Monthly close package' });
  await dialog.getByRole('button', { name: 'Download ZIP' }).click();
  await expect(dialog.locator('.mcp-warn-list li')).toHaveText([
    /^trial-balance failed to load — .*the answer is not a trial balance \(total_debits_cents: /,
  ]);
});

// What must stay readable: the shapes the servers do answer that a
// stricter reading would refuse.
test('two equity lines under one code are both drawn', async ({ page }) => {
  // A boss-ledger before backlog b3b70d59 added "Current-period net
  // income" under 3100 beside whatever the chart holds there.
  await open(page, 'balance-sheet', READS.sheet, statement('balance-sheet', { equity: [
    { account_code: '3100', account_name: 'Retained earnings', amount_cents: 12_300 },
    { account_code: '3100', account_name: 'Current-period net income', amount_cents: 45_600 },
  ] }));
  await expect(panel(page).locator('tr', { hasText: 'Retained earnings' })).toContainText('$123');
  await expect(panel(page).locator('tr', { hasText: 'Current-period net income' })).toContainText('$456');
  await expect(failures(page)).toHaveCount(0);
});

test('net income no account backs is drawn with no code beside its name', async ({ page }) => {
  await open(page, 'balance-sheet', READS.sheet, statement('balance-sheet', { equity: [
    { account_code: '3100', account_name: 'Retained earnings', amount_cents: 12_300 },
    { account_code: '', account_name: 'Current-period net income', amount_cents: 45_600 },
  ] }));
  const held = panel(page).locator('tr', { hasText: 'Retained earnings' });
  await expect(held.locator('.mono')).toHaveText('3100');
  const net = panel(page).locator('tr', { hasText: 'Current-period net income' });
  await expect(net).toContainText('$456');
  await expect(net.locator('.mono')).toHaveCount(0);
  await expect(failures(page)).toHaveCount(0);
});

test("a filing of a kind this page has no word for keeps the registry's word", async ({ page }) => {
  // tax_filings.kind is a tax_kinds row, open to every tenant.
  const excise = { ...FILING, kind: 'excise' };
  await open(page, 'tax-liability', READS.tax,
    statement('tax-liability', { accrued_filings: [excise], next_due: excise }));
  await expect(panel(page).locator('p', { hasText: 'Next due:' })).toContainText('excise');
  await expect(panel(page).locator('tbody tr', { hasText: 'tf-0001' })).toContainText('excise');
  await expect(failures(page)).toHaveCount(0);
});

test('a draft order with no vendor or date yet is listed, each unknown drawn as a dash', async ({ page }) => {
  // A draft may be a bare identity (boss-inventory PurchaseOrder).
  await open(page, 'approvals', READS.orders, [{ ...PO, vendor: null, placed_on: null, expected_on: null }]);
  const row = panel(page).locator('tbody tr');
  await expect(row.locator('td').nth(1)).toHaveText('—');
  await expect(row.locator('td').nth(4)).toHaveText('—');
  await expect(row.locator('td').nth(3)).toHaveText('$100');
  await expect(failures(page)).toHaveCount(0);
});
