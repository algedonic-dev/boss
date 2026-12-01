// The invoice read is parsed, not cast (backlog 3998026a). InvoicePage
// cast any 2xx body to Invoice, so a body that was not one reached the
// template and threw `line_items.reduce` on undefined there, outside the
// read's own catch.

import { describe, expect, test } from 'bun:test';
import {
  parseAccounts,
  parseBalanceSheet,
  parseCashFlow,
  parseDeferredRevenueRunoff,
  parseDirectCashFlow,
  parseEntries,
  parseEntryDetail,
  parseIncomeStatement,
  parseInvoice,
  parsePeriods,
  parseTaxLiability,
  parseTrialBalance,
} from './schemas';

const READ = '/api/commerce/invoices/inv-1';

const line = {
  id: 'inv-1-l1', invoice_id: 'inv-1', revenue_category: 'sponsorship',
  amount_cents: 10_000, currency: 'USD', description: 'Hosting', ref_id: null,
};

/// The detail read as boss-commerce serializes it.
const invoice = {
  id: 'inv-1', account_id: 'acct-1', issued_on: '2026-11-01', due_on: '2026-12-01', paid_on: null,
  status: 'outstanding', amount_cents: 10_000, currency: 'USD', tax_cents: 0, tax_jurisdiction: null,
  payment_method: null, line_items: [line],
};

describe('parseInvoice', () => {
  test('reads a whole invoice', () => {
    expect(parseInvoice(READ, invoice)).toEqual(invoice as ReturnType<typeof parseInvoice>);
  });

  test('keeps what an invoice may leave out, inventing nothing', () => {
    const { tax_cents: _t, tax_jurisdiction: _j, payment_method: _m, ...bare } = invoice;
    expect(parseInvoice(READ, { ...bare, line_items: [] })).toEqual({ ...bare, line_items: [] } as never);
  });

  test("a paid, taxed invoice keeps its date, its tax and its line's reference", () => {
    const paid = {
      ...invoice, status: 'paid', paid_on: '2026-11-20', payment_method: 'ach', amount_cents: 10_825,
      tax_cents: 825, tax_jurisdiction: 'US-CA', line_items: [{ ...line, ref_id: 'opp-1' }],
    };
    expect(parseInvoice(READ, paid)).toEqual(paid as ReturnType<typeof parseInvoice>);
  });

  test("a status the SPA does not name is the Class registry's, not a bad body", () => {
    expect(parseInvoice(READ, { ...invoice, status: 'disputed' }).status as string).toBe('disputed');
  });

  for (const [what, body] of [
    ['null', null],
    ['a list', []],
    ['a string', 'no invoice with ID inv-1'],
    ['an error envelope', { error: 'commerce is unavailable' }],
  ] as const) {
    test(`refuses ${what}, naming the read`, () => {
      expect(() => parseInvoice(READ, body)).toThrow(`${READ}: the answer is not an Invoice`);
    });
  }

  const { line_items: _lines, ...noLines } = invoice;
  for (const [what, field, body] of [
    ['with no lines', 'line_items', noLines],
    ['whose lines are null', 'line_items', { ...invoice, line_items: null }],
    ['whose lines are an object', 'line_items', { ...invoice, line_items: {} }],
    ['holding a null line', 'line_items.0', { ...invoice, line_items: [null] }],
    ['whose line amount is text', 'line_items.0.amount_cents', { ...invoice, line_items: [{ ...line, amount_cents: '10000' }] }],
    // The template keys its rows by line id, so a repeat throws there.
    ['repeating a line id', 'line_items', { ...invoice, line_items: [line, line] }],
    ['with no amount', 'amount_cents', { ...invoice, amount_cents: null }],
    ['whose tax is text', 'tax_cents', { ...invoice, tax_cents: '0' }],
    ['with no account', 'account_id', { ...invoice, account_id: undefined }],
    ['with no currency', 'currency', { ...invoice, currency: null }],
  ] as const) {
    test(`refuses an invoice ${what}, naming ${field}`, () => {
      expect(() => parseInvoice(READ, body)).toThrow(`${READ}: the answer is not an Invoice (${field}: `);
    });
  }
});

// The ledger's reads, parsed the same way (backlog 5dbf54fa). Each whole
// body below is its server's own answer, field for field (boss-ledger
// src/http/), and every field of it is checked: a body with any one of
// them null is refused by name, unless the server's own type lets it be
// null. The PO list's are in po/schemas.test.ts.
describe('the ledger reads', () => {
  const stmtLine = { account_code: '4200', account_name: 'Sponsorship revenue', amount_cents: 100 };
  const entry = {
    id: 'ent-1', fact_id: 'fact-1', posted_on: '2026-09-02', memo: null, rule_version: 1,
    fact_kind: 'manual', fact_source_table: null, fact_source_id: null,
  };
  const filing = {
    id: 'tf-1', kind: 'sales', jurisdiction: 'US-CA', period_start: '2026-08-01', period_end: '2026-08-31',
    due_on: '2026-09-20', filed_on: null, amount_cents: 800, liability_account: '2300', status: 'accrued',
    provider: 'self',
  };

  type Parse = (url: string, raw: unknown) => unknown;
  /// [parser, its name for the answer, a whole body, the fields that may be null]
  const ONE: ReadonlyArray<readonly [Parse, string, Record<string, unknown>, ReadonlyArray<string>]> = [
    [parseIncomeStatement, 'an income statement', {
      from: '2026-01-01', to: '2026-12-01', revenue: [stmtLine], total_revenue_cents: 100, cogs: [],
      total_cogs_cents: 0, gross_profit_cents: 100, operating_expenses: [], total_operating_expenses_cents: 0,
      net_income_cents: 100, currency: 'USD',
    }, []],
    [parseBalanceSheet, 'a balance sheet', {
      as_of: '2026-12-01', assets: [stmtLine], total_assets_cents: 100, liabilities: [], total_liabilities_cents: 0,
      equity: [], total_equity_cents: 100, imbalance_cents: 0, balanced: true, currency: 'USD',
    }, []],
    [parseCashFlow, 'a cash flow statement', {
      from: '2026-01-01', to: '2026-12-01', net_income_cents: 100, operating_activities: [stmtLine],
      working_capital_adjustments: [], non_cash_adjustments: [], cash_from_operations_cents: 100,
      investing_activities: [], cash_from_investing_cents: 0, financing_activities: [],
      cash_from_financing_cents: 0, net_change_in_cash_cents: 100, cash_start_cents: 0, cash_end_cents: 100,
      reconciliation_gap_cents: 0, reconciled: true, currency: 'USD',
    }, []],
    [parseDirectCashFlow, 'a direct cash flow statement', {
      from: '2026-01-01', to: '2026-12-01', method: 'direct', cash_in_from_customers_cents: 0,
      cash_out_to_vendors_cents: 0, cash_out_to_employees_cents: 0, cash_out_to_authorities_cents: 0,
      net_change_in_cash_cents: 0, gl_cash_pool_delta_cents: 100, gl_cash_1000_delta_cents: 200,
      reconciliation_gap_cents: 100, reconciled: false, currency: 'USD',
    }, []],
    [parseTrialBalance, 'a trial balance', {
      as_of: null,
      rows: [{ account_code: '1000', account_name: 'Cash', kind: 'asset', normal_side: 'debit',
        debit_total_cents: 200, credit_total_cents: 0, balance_cents: 200, currency: 'USD' }],
      total_debits_cents: 200, total_credits_cents: 200, balanced: true, currency: 'USD',
    }, ['as_of']],
    [parseDeferredRevenueRunoff, 'a runoff projection', {
      as_of: '2026-12-01', horizon_months: 12, deferred_account_balance_cents: 0, schedules_remaining_cents: 0,
      drift_cents: 0, months: [{ month: '2026-12-01', amount_cents: 0 }], beyond_horizon_cents: 0, currency: 'USD',
    }, []],
    [parseTaxLiability, 'a tax liability summary', {
      as_of: '2026-12-01',
      liabilities: [{ account_code: '2300', account_name: 'Sales Tax Payable', account_description: null, balance_cents: 0 }],
      accrued_filings: [filing], next_due: filing, currency: 'USD',
    }, ['next_due']],
    [parseEntryDetail, 'a journal entry', {
      ...entry, fact_payload: { amount_cents: 100 },
      lines: [{ account_code: '1000', account_name: 'Cash', debit_cents: 100, credit_cents: 0, currency: 'USD',
        memo: null, sort_order: 0 }],
    }, ['memo', 'fact_payload', 'fact_source_table', 'fact_source_id']],
  ];
  const LIST: ReadonlyArray<readonly [Parse, string, Record<string, unknown>, ReadonlyArray<string>]> = [
    [parsePeriods, 'a list of periods', {
      id: 'p-1', kind: 'month', starts_on: '2026-10-01', ends_on: '2026-10-31', status: 'locked',
      locked_at: '2026-11-04T05:52:48Z', locked_by: 'emp-david', locked_rule_version: 1,
      locked_checksum: 'sha256:6f20', entry_count: 1, total_debits: 100, total_credits: 100,
    }, ['locked_at', 'locked_by', 'locked_rule_version', 'locked_checksum']],
    [parseEntries, 'a list of entries', entry, ['memo', 'fact_source_table', 'fact_source_id']],
    [parseAccounts, 'a list of ledger accounts', {
      id: 'a-1', code: '1000', name: 'Cash', description: null, kind: 'asset', normal_side: 'debit', is_active: true,
    }, ['description']],
  ];
  const URL = '/api/ledger/x';

  for (const [parse, what, whole, nullable] of ONE) {
    test(`${what}: a whole body is read as sent`, () => {
      expect(parse(URL, whole)).toEqual(whole);
    });
    test(`${what}: null, a list and an error envelope are refused, naming the read`, () => {
      for (const body of [null, [], 'ledger down', { error: 'ledger down' }]) {
        expect(() => parse(URL, body)).toThrow(`${URL}: the answer is not ${what}`);
      }
    });
    for (const field of Object.keys(whole)) {
      test(`${what}: a null ${field} is ${nullable.includes(field) ? 'an answer' : 'refused by name'}`, () => {
        const body = { ...whole, [field]: null };
        if (nullable.includes(field)) expect(parse(URL, body)).toEqual(body);
        else expect(() => parse(URL, body)).toThrow(`${URL}: the answer is not ${what} (${field}: `);
      });
    }
  }

  for (const [parse, what, row, nullable] of LIST) {
    test(`${what}: none, and one whole row, are read as sent`, () => {
      expect(parse(URL, [])).toEqual([]);
      expect(parse(URL, [row])).toEqual([row]);
    });
    test(`${what}: null and an error envelope are refused, naming the read`, () => {
      for (const body of [null, { error: 'ledger down' }, 'ledger down']) {
        expect(() => parse(URL, body)).toThrow(`${URL}: the answer is not ${what}`);
      }
    });
    // Its table keys each row by this, and a repeated key throws there.
    test(`${what}: a repeated row is refused`, () => {
      expect(() => parse(URL, [row, row])).toThrow('is repeated');
    });
    for (const field of Object.keys(row)) {
      test(`${what}: a row's null ${field} is ${nullable.includes(field) ? 'an answer' : 'refused by name'}`, () => {
        const body = [{ ...row, [field]: null }];
        if (nullable.includes(field)) expect(parse(URL, body)).toEqual(body);
        else expect(() => parse(URL, body)).toThrow(`${URL}: the answer is not ${what} (0.${field}: `);
      });
    }
  }

  const [, , sheet] = ONE[1]!;
  test('an asset code repeated is refused, as the table keys its rows by it', () => {
    expect(() => parseBalanceSheet(URL, { ...sheet, assets: [stmtLine, stmtLine] }))
      .toThrow('(assets: an account code is repeated)');
  });

  test('current-period net income carries no account code, as no account backs it', () => {
    const equity = [{ ...stmtLine, account_code: '3100' }, { ...stmtLine, account_code: '' }];
    expect(parseBalanceSheet(URL, { ...sheet, equity }).equity).toEqual(equity);
  });

  test('an equity code may repeat: a server before b3b70d59 adds net income under 3100', () => {
    const equity = [{ ...stmtLine, account_code: '3100' }, { ...stmtLine, account_code: '3100' }];
    expect(parseBalanceSheet(URL, { ...sheet, equity }).equity).toEqual(equity);
  });

  test('money that is not whole cents is refused', () => {
    for (const bad of [1.5, '100', 2 ** 60]) {
      expect(() => parseBalanceSheet(URL, { ...sheet, total_assets_cents: bad })).toThrow('(total_assets_cents: ');
    }
  });
});
