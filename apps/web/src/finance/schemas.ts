// Runtime schemas for the finance reads: the overview's two (backlog
// 9045a570), the invoice page's one (backlog 3998026a), and the ledger's
// (backlog 5dbf54fa).
//
// loadCommerceSummary and loadApAging cast their bodies, so a 200 that
// was not the shape rendered `undefined.toLocaleString()` and the tab
// died mid-render — seen on every mocked run of 2026-09-25 while the
// mocked floor answered ap-aging with `[]`. Parsed here, a wrong shape
// is the "unavailable" line the page already paints for a failed read.
//
// Each schema is typed against the api.ts type it validates, so the two
// cannot drift apart: a field added to the type and not here fails to
// compile (CLAUDE.md §9a).

import { bodyParser, code, keyed, z } from '../data/parseResponse';
import type { ApAging, CommerceSummary } from './api';
import type {
  Account,
  BalanceSheet,
  CashFlowStatement,
  DeferredRevenueRunoff,
  DirectCashFlowStatement,
  IncomeStatement,
  LedgerEntry,
  LedgerEntryDetail,
  Period,
  StatementLine,
  TaxFiling,
  TaxLiabilitySummary,
  TrialBalanceResponse,
} from './ledger';
import type {
  Invoice,
  InvoiceLineItem,
  InvoiceStatus,
  PaymentMethod,
} from './types';

const AgingBucketSchema = z.object({
  label: z.string(),
  count: z.number(),
  total_cents: z.number(),
});

export const ApAgingSchema: z.ZodType<ApAging> = z.object({
  buckets: z.array(AgingBucketSchema),
  total_outstanding_cents: z.number(),
  total_invoice_count: z.number(),
  currency: z.string(),
});

export const CommerceSummarySchema: z.ZodType<CommerceSummary> = z.object({
  revenue_ttm: z.array(
    z.object({
      category: z.string(),
      revenue_cents: z.number(),
      cogs_cents: z.number(),
      gross_margin_cents: z.number(),
      margin_pct: z.number(),
    }),
  ),
  total_revenue_ttm_cents: z.number(),
  total_cogs_ttm_cents: z.number(),
  total_gross_margin_ttm_cents: z.number(),
  ar_aging: z.array(AgingBucketSchema),
  total_outstanding_cents: z.number(),
  total_invoice_count: z.number(),
  revenue_by_month: z.array(
    z.object({
      month: z.string(),
      revenue_cents: z.number(),
      invoice_count: z.number(),
    }),
  ),
  currency: z.string(),
});

const InvoiceLineItemSchema: z.ZodType<InvoiceLineItem> = z.object({
  id: z.string(),
  invoice_id: z.string(),
  revenue_category: z.string(),
  amount_cents: z.int(),
  currency: z.string(),
  description: z.string(),
  ref_id: z.string().nullable(),
});

export const InvoiceSchema: z.ZodType<Invoice> = z.object({
  id: z.string(),
  account_id: z.string(),
  issued_on: z.string(),
  due_on: z.string(),
  paid_on: z.string().nullable(),
  status: code<InvoiceStatus>(),
  amount_cents: z.int(),
  currency: z.string(),
  tax_cents: z.int().optional(),
  tax_jurisdiction: z.string().nullable().optional(),
  payment_method: code<PaymentMethod>().nullable().optional(),
  line_items: keyed(InvoiceLineItemSchema, (l) => l.id, 'a line id'),
});

export const parseInvoice = bodyParser(InvoiceSchema, 'an Invoice');

// ---------------------------------------------------------------------------
// boss-ledger (src/http/). Cents are i64 there and whole numbers here.
// ---------------------------------------------------------------------------

const StatementLineSchema: z.ZodType<StatementLine> = z.object({
  account_code: z.string(),
  account_name: z.string(),
  amount_cents: z.int(),
});

const statementLines = keyed(StatementLineSchema, (l) => l.account_code, 'an account code');

const IncomeStatementSchema: z.ZodType<IncomeStatement> = z.object({
  from: z.string(),
  to: z.string(),
  revenue: statementLines,
  total_revenue_cents: z.int(),
  cogs: statementLines,
  total_cogs_cents: z.int(),
  gross_profit_cents: z.int(),
  operating_expenses: statementLines,
  total_operating_expenses_cents: z.int(),
  net_income_cents: z.int(),
  currency: z.string(),
});

const BalanceSheetSchema: z.ZodType<BalanceSheet> = z.object({
  as_of: z.string(),
  assets: statementLines,
  total_assets_cents: z.int(),
  liabilities: statementLines,
  total_liabilities_cents: z.int(),
  // Not `keyed`: a server older than backlog b3b70d59 adds "Current-period
  // net income" under a code the chart may also hold, so a code may repeat
  // and the tab keys these rows by position. Now that line's code is empty.
  equity: z.array(StatementLineSchema),
  total_equity_cents: z.int(),
  imbalance_cents: z.int(),
  balanced: z.boolean(),
  currency: z.string(),
});

const CashFlowSchema: z.ZodType<CashFlowStatement> = z.object({
  from: z.string(),
  to: z.string(),
  net_income_cents: z.int(),
  operating_activities: statementLines,
  working_capital_adjustments: statementLines,
  non_cash_adjustments: statementLines,
  cash_from_operations_cents: z.int(),
  investing_activities: statementLines,
  cash_from_investing_cents: z.int(),
  financing_activities: statementLines,
  cash_from_financing_cents: z.int(),
  net_change_in_cash_cents: z.int(),
  cash_start_cents: z.int(),
  cash_end_cents: z.int(),
  reconciliation_gap_cents: z.int(),
  reconciled: z.boolean(),
  currency: z.string(),
});

const DirectCashFlowSchema: z.ZodType<DirectCashFlowStatement> = z.object({
  from: z.string(),
  to: z.string(),
  method: z.literal('direct'),
  cash_in_from_customers_cents: z.int(),
  cash_out_to_vendors_cents: z.int(),
  cash_out_to_employees_cents: z.int(),
  cash_out_to_authorities_cents: z.int(),
  net_change_in_cash_cents: z.int(),
  gl_cash_pool_delta_cents: z.int(),
  gl_cash_1000_delta_cents: z.int(),
  reconciliation_gap_cents: z.int(),
  reconciled: z.boolean(),
  currency: z.string(),
});

const TrialBalanceSchema: z.ZodType<TrialBalanceResponse> = z.object({
  as_of: z.string().nullable(),
  rows: keyed(
    z.object({
      account_code: z.string(),
      account_name: z.string(),
      kind: z.string(),
      normal_side: code<TrialBalanceResponse['rows'][number]['normal_side']>(),
      debit_total_cents: z.int(),
      credit_total_cents: z.int(),
      balance_cents: z.int(),
      currency: z.string(),
    }),
    (r) => r.account_code,
    'an account code',
  ),
  total_debits_cents: z.int(),
  total_credits_cents: z.int(),
  balanced: z.boolean(),
  currency: z.string(),
});

const DeferredRevenueRunoffSchema: z.ZodType<DeferredRevenueRunoff> = z.object({
  as_of: z.string(),
  horizon_months: z.int(),
  deferred_account_balance_cents: z.int(),
  schedules_remaining_cents: z.int(),
  drift_cents: z.int(),
  months: keyed(z.object({ month: z.string(), amount_cents: z.int() }), (m) => m.month, 'a month'),
  beyond_horizon_cents: z.int(),
  currency: z.string(),
});

const TaxFilingSchema: z.ZodType<TaxFiling> = z.object({
  id: z.string(),
  kind: z.string(),
  jurisdiction: z.string(),
  period_start: z.string(),
  period_end: z.string(),
  due_on: z.string(),
  filed_on: z.string().nullable(),
  amount_cents: z.int(),
  liability_account: code<TaxFiling['liability_account']>(),
  status: code<TaxFiling['status']>(),
  provider: z.string(),
});

const TaxLiabilitySchema: z.ZodType<TaxLiabilitySummary> = z.object({
  as_of: z.string(),
  liabilities: keyed(
    z.object({
      account_code: z.string(),
      account_name: z.string(),
      account_description: z.string().nullable().optional(),
      balance_cents: z.int(),
    }),
    (r) => r.account_code,
    'an account code',
  ),
  accrued_filings: keyed(TaxFilingSchema, (f) => f.id, 'a filing id'),
  next_due: TaxFilingSchema.nullable(),
  currency: z.string(),
});

const PeriodSchema: z.ZodType<Period> = z.object({
  id: z.string(),
  kind: z.string(),
  starts_on: z.string(),
  ends_on: z.string(),
  status: code<Period['status']>(),
  locked_at: z.string().nullable(),
  locked_by: z.string().nullable(),
  locked_rule_version: z.int().nullable(),
  locked_checksum: z.string().nullable(),
  entry_count: z.int(),
  total_debits: z.int(),
  total_credits: z.int(),
});

const entryFields = {
  id: z.string(),
  fact_id: z.string(),
  posted_on: z.string(),
  memo: z.string().nullable(),
  rule_version: z.int(),
  fact_kind: z.string(),
  fact_source_table: z.string().nullable(),
  fact_source_id: z.string().nullable(),
};

const LedgerEntrySchema: z.ZodType<LedgerEntry> = z.object(entryFields);

const LedgerEntryDetailSchema: z.ZodType<LedgerEntryDetail> = z.object({
  ...entryFields,
  // The fact's own JSON, drawn as it came.
  fact_payload: z.unknown(),
  lines: z.array(
    z.object({
      account_code: z.string(),
      account_name: z.string(),
      debit_cents: z.int(),
      credit_cents: z.int(),
      currency: z.string(),
      memo: z.string().nullable(),
      sort_order: z.int(),
    }),
  ),
});

const AccountSchema: z.ZodType<Account> = z.object({
  id: z.string(),
  code: z.string(),
  name: z.string(),
  description: z.string().nullable().optional(),
  kind: code<Account['kind']>(),
  normal_side: code<Account['normal_side']>(),
  is_active: z.boolean(),
});

export const parseIncomeStatement = bodyParser(IncomeStatementSchema, 'an income statement');
export const parseBalanceSheet = bodyParser(BalanceSheetSchema, 'a balance sheet');
export const parseCashFlow = bodyParser(CashFlowSchema, 'a cash flow statement');
export const parseDirectCashFlow = bodyParser(DirectCashFlowSchema, 'a direct cash flow statement');
export const parseTrialBalance = bodyParser(TrialBalanceSchema, 'a trial balance');
export const parseDeferredRevenueRunoff = bodyParser(DeferredRevenueRunoffSchema, 'a runoff projection');
export const parseTaxLiability = bodyParser(TaxLiabilitySchema, 'a tax liability summary');
export const parsePeriods = bodyParser(keyed(PeriodSchema, (p) => p.id, 'a period id'), 'a list of periods');
export const parseEntries = bodyParser(keyed(LedgerEntrySchema, (e) => e.id, 'an entry id'), 'a list of entries');
export const parseEntryDetail = bodyParser(LedgerEntryDetailSchema, 'a journal entry');
export const parseAccounts = bodyParser(keyed(AccountSchema, (a) => a.code, 'an account code'), 'a list of ledger accounts');
