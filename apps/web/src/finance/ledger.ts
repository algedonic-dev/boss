// Plain async fetchers + mutators for the boss-ledger API. Port of
// apps/web/src/finance/ledger.ts, sans the React hook wrappers.

import { formatMoney } from '@boss/web-kit/ui/money';
import { appToday } from '@boss/web-kit/sim-clock';
import { failedRead, failedWithReason, okRead, type ReadState } from '../data/readState';
import { fetchRemote, type Remote } from '../data/remote';
import {
  parseAccounts,
  parseBalanceSheet,
  parseCashFlow,
  parseDeferredRevenueRunoff,
  parseDirectCashFlow,
  parseEntries,
  parseEntryDetail,
  parseIncomeStatement,
  parsePeriods,
  parseTaxLiability,
  parseTrialBalance,
} from './schemas';

const API_BASE = '/api/ledger';

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export type TrialBalanceRow = {
  account_code: string;
  account_name: string;
  kind: string;
  normal_side: 'debit' | 'credit';
  debit_total_cents: number;
  credit_total_cents: number;
  balance_cents: number;
  currency: string;
};

export type TrialBalanceResponse = {
  as_of: string | null;
  rows: ReadonlyArray<TrialBalanceRow>;
  total_debits_cents: number;
  total_credits_cents: number;
  balanced: boolean;
  currency: string;
};

export type Period = {
  id: string;
  kind: string;
  starts_on: string;
  ends_on: string;
  status: 'open' | 'locked';
  locked_at: string | null;
  locked_by: string | null;
  locked_rule_version: number | null;
  locked_checksum: string | null;
  entry_count: number;
  total_debits: number;
  total_credits: number;
};

export type LedgerEntry = {
  id: string;
  fact_id: string;
  posted_on: string;
  memo: string | null;
  rule_version: number;
  fact_kind: string;
  fact_source_table: string | null;
  fact_source_id: string | null;
};

export type LedgerEntryLine = {
  account_code: string;
  account_name: string;
  debit_cents: number;
  credit_cents: number;
  currency: string;
  memo: string | null;
  sort_order: number;
};

export type LedgerEntryDetail = {
  id: string;
  fact_id: string;
  posted_on: string;
  memo: string | null;
  rule_version: number;
  fact_kind: string;
  fact_payload: unknown;
  fact_source_table: string | null;
  fact_source_id: string | null;
  lines: ReadonlyArray<LedgerEntryLine>;
};

export type StatementLine = {
  account_code: string;
  account_name: string;
  amount_cents: number;
};

export type IncomeStatement = {
  from: string;
  to: string;
  revenue: ReadonlyArray<StatementLine>;
  total_revenue_cents: number;
  cogs: ReadonlyArray<StatementLine>;
  total_cogs_cents: number;
  gross_profit_cents: number;
  operating_expenses: ReadonlyArray<StatementLine>;
  total_operating_expenses_cents: number;
  net_income_cents: number;
  currency: string;
};

export type CashFlowStatement = {
  from: string;
  to: string;
  net_income_cents: number;
  // GL-attribution operating breakdown (the AR/AP/inventory/tax/revenue
  // offsets that drove operating cash). Working-capital / non-cash ship
  // empty on this path — the detail lives here.
  operating_activities: ReadonlyArray<StatementLine>;
  working_capital_adjustments: ReadonlyArray<StatementLine>;
  non_cash_adjustments: ReadonlyArray<StatementLine>;
  cash_from_operations_cents: number;
  investing_activities: ReadonlyArray<StatementLine>;
  cash_from_investing_cents: number;
  financing_activities: ReadonlyArray<StatementLine>;
  cash_from_financing_cents: number;
  net_change_in_cash_cents: number;
  cash_start_cents: number;
  cash_end_cents: number;
  reconciliation_gap_cents: number;
  reconciled: boolean;
  currency: string;
};

export type DirectCashFlowStatement = {
  from: string;
  to: string;
  method: 'direct';
  cash_in_from_customers_cents: number;
  cash_out_to_vendors_cents: number;
  cash_out_to_employees_cents: number;
  cash_out_to_authorities_cents: number;
  net_change_in_cash_cents: number;
  gl_cash_pool_delta_cents: number;
  gl_cash_1000_delta_cents: number;
  reconciliation_gap_cents: number;
  reconciled: boolean;
  currency: string;
};

export type BalanceSheet = {
  as_of: string;
  assets: ReadonlyArray<StatementLine>;
  total_assets_cents: number;
  liabilities: ReadonlyArray<StatementLine>;
  total_liabilities_cents: number;
  equity: ReadonlyArray<StatementLine>;
  total_equity_cents: number;
  imbalance_cents: number;
  balanced: boolean;
  currency: string;
};

export type DeferredRevenueRunoffMonth = {
  month: string;
  amount_cents: number;
};

export type DeferredRevenueRunoff = {
  as_of: string;
  horizon_months: number;
  deferred_account_balance_cents: number;
  schedules_remaining_cents: number;
  drift_cents: number;
  months: ReadonlyArray<DeferredRevenueRunoffMonth>;
  beyond_horizon_cents: number;
  currency: string;
};

export type TaxFiling = {
  id: string;
  /// A tax_kinds row: open to every tenant, so any word may come.
  kind: string;
  jurisdiction: string;
  period_start: string;
  period_end: string;
  due_on: string;
  filed_on: string | null;
  amount_cents: number;
  liability_account: '2300' | '2310' | '2150';
  status: 'accrued' | 'filed' | 'paid';
  provider: string;
};

export type TaxLiabilityRow = {
  account_code: string;
  account_name: string;
  account_description?: string | null;
  balance_cents: number;
};

export type TaxLiabilitySummary = {
  as_of: string;
  liabilities: ReadonlyArray<TaxLiabilityRow>;
  accrued_filings: ReadonlyArray<TaxFiling>;
  next_due: TaxFiling | null;
  currency: string;
};

export type Account = {
  id: string;
  code: string;
  name: string;
  description?: string | null;
  kind: 'asset' | 'liability' | 'equity' | 'revenue' | 'expense';
  normal_side: 'debit' | 'credit';
  is_active: boolean;
};

export type ManualEntryLineInput = {
  account_code: string;
  debit_cents: number;
  credit_cents: number;
  memo: string | null;
};

/// No author field: the ledger records the signed caller as the entry's
/// author and refuses a body naming anyone else (backlog 7bf42e2b).
export type ManualEntryInput = {
  posted_on: string;
  memo: string | null;
  lines: ReadonlyArray<ManualEntryLineInput>;
};

export type ManualEntryResponse = {
  fact_id: string;
  entry_id: string;
  posted_on: string;
};

// ---------------------------------------------------------------------------
// Fetchers
// ---------------------------------------------------------------------------

/// A statement read: null when the ledger refused it, which every tab
/// draws as its failure line, else what it read or why it could not.
export type StatementRead<T> = Exclude<Remote<T>, { kind: 'loading' }> | null;

/// One GET whose body is checked before any page draws it. Until backlog
/// 5dbf54fa this cast a 2xx body to whatever the caller named, so a
/// statement missing a total drew "—" where the money goes. A refusal
/// stays the null it was: that site is a judged allowance of the lint
/// a-failed-read-is-not-an-empty-one, and not this item's.
async function getParsed<T>(
  url: string,
  parse: (url: string, raw: unknown) => T,
): Promise<StatementRead<T>> {
  try {
    const r = await fetch(url);
    if (!r.ok) return null;
    return { kind: 'ready', data: parse(url, await r.json()) };
  } catch (e) {
    return { kind: 'failed', error: e instanceof Error ? e.message : String(e) };
  }
}

/// Why a statement could not be read, where the read says.
export function whyFailed(read: StatementRead<unknown>): string {
  return read?.kind === 'failed' ? read.error : '';
}

export function loadIncomeStatement(
  from: string | null,
  to: string | null,
): Promise<StatementRead<IncomeStatement>> {
  const params = new URLSearchParams();
  if (from) params.set('from', from);
  if (to) params.set('to', to);
  const qs = params.toString();
  return getParsed(`${API_BASE}/income-statement${qs ? `?${qs}` : ''}`, parseIncomeStatement);
}

/// The /finance headline's figures, read from the ledger's income
/// statement. Until backlog 801b6a7a (page audit 3f964c57 gap 3, design
/// c2820008 D1) the headline was boss-commerce's trailing revenue, which
/// no Algedonic protocol writes — revenue reaches the ledger through
/// receive-a-sponsorship and receive-a-payout packets — so it could not
/// agree with the Income statement tab on the same page. One source
/// cannot disagree with itself (design 72ccb3b2).
export type Headline = Readonly<{
  revenue: number;
  grossProfit: number;
  netIncome: number;
  currency: string;
}>;

const isCents = (v: unknown): v is number => Number.isSafeInteger(v);

/// A statement missing a total is a failed read, never a NaN headline.
function parseHeadline(raw: unknown): Headline {
  const s = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  if (!isCents(s.total_revenue_cents) || !isCents(s.gross_profit_cents)
      || !isCents(s.net_income_cents) || typeof s.currency !== 'string') {
    throw new Error(`${API_BASE}/income-statement: the statement answered no totals`);
  }
  return {
    revenue: s.total_revenue_cents,
    grossProfit: s.gross_profit_cents,
    netIncome: s.net_income_cents,
    currency: s.currency,
  };
}

/// One read, over the window the caller names (the page passes the
/// trailing year, `trailingYear` in ./window).
export function loadHeadline(
  window: Readonly<{ from: string; to: string }>,
): Promise<Exclude<Remote<Headline>, { kind: 'loading' }>> {
  const qs = new URLSearchParams({ from: window.from, to: window.to }).toString();
  return fetchRemote(`${API_BASE}/income-statement?${qs}`, parseHeadline);
}

/// The header's two lines for each state of the read.
export function headlineText(read: Remote<Headline>): Readonly<{ title: string; subtitle: string }> {
  if (read.kind === 'loading') return { title: 'Finance', subtitle: 'Loading…' };
  if (read.kind === 'failed') return { title: 'Finance', subtitle: 'Income statement unavailable' };
  const { revenue, grossProfit, netIncome, currency } = read.data;
  const glance = (amount_cents: number): string =>
    formatMoney({ amount_cents, currency }, { precision: 'compact' });
  const marginPct = revenue > 0 ? (grossProfit / revenue) * 100 : 0;
  return {
    title: `${glance(revenue)} trailing revenue`,
    subtitle: `${glance(grossProfit)} gross profit (${marginPct.toFixed(1)}%) · ${glance(netIncome)} net income`,
  };
}

export function loadBalanceSheet(asOf: string | null): Promise<StatementRead<BalanceSheet>> {
  const url = asOf
    ? `${API_BASE}/balance-sheet?as_of=${encodeURIComponent(asOf)}`
    : `${API_BASE}/balance-sheet`;
  return getParsed(url, parseBalanceSheet);
}

export function loadDeferredRevenueRunoff(
  asOf: string | null,
  months: number,
): Promise<StatementRead<DeferredRevenueRunoff>> {
  const params = new URLSearchParams();
  if (asOf) params.set('as_of', asOf);
  params.set('months', String(months));
  return getParsed(
    `${API_BASE}/deferred-revenue-runoff?${params.toString()}`,
    parseDeferredRevenueRunoff,
  );
}

export function loadCashFlow(
  from: string | null,
  to: string | null,
): Promise<StatementRead<CashFlowStatement>> {
  const params = new URLSearchParams();
  if (from) params.set('from', from);
  if (to) params.set('to', to);
  const qs = params.toString();
  return getParsed(`${API_BASE}/cash-flow${qs ? `?${qs}` : ''}`, parseCashFlow);
}

export function loadCashFlowDirect(
  from: string | null,
  to: string | null,
): Promise<StatementRead<DirectCashFlowStatement>> {
  const params = new URLSearchParams();
  params.set('method', 'direct');
  if (from) params.set('from', from);
  if (to) params.set('to', to);
  return getParsed(`${API_BASE}/cash-flow?${params.toString()}`, parseDirectCashFlow);
}

export function loadTrialBalance(asOf: string | null): Promise<StatementRead<TrialBalanceResponse>> {
  const url = asOf ? `${API_BASE}/trial-balance?as_of=${asOf}` : `${API_BASE}/trial-balance`;
  return getParsed(url, parseTrialBalance);
}

/// One GET whose failure is kept beside its rows, reason and all:
/// folding a failed list into [] is how a ledger outage read "No periods
/// yet." (backlog 1a2b67c9, page audit 3f964c57). A 2xx body that is not
/// the list is a failed read too (backlog 5dbf54fa). Same shape as
/// WarehousePage's read.
async function readParsed<T>(
  url: string,
  parse: (url: string, raw: unknown) => T,
): Promise<{ read: ReadState; body: T | null }> {
  try {
    const r = await fetch(url);
    if (!r.ok) return { read: failedWithReason(r.status, await r.text()), body: null };
    return { read: okRead, body: parse(url, await r.json()) };
  } catch (e) {
    return { read: failedRead(e instanceof Error ? e.message : String(e)), body: null };
  }
}

/// The periods list and whether the read that built it worked — an
/// empty `periods` means "no periods" only when `read` is ok.
export type PeriodsRead = Readonly<{ read: ReadState; periods: ReadonlyArray<Period> }>;

export async function loadPeriods(): Promise<PeriodsRead> {
  const { read, body } = await readParsed(`${API_BASE}/periods`, parsePeriods);
  return { read, periods: body ?? [] };
}

/// The journal entry a financial fact posted, for /finance?fact=
/// (entity-href's `fact` kind; backlog 2ab44d55). `entryId` null is "this
/// fact posted no entry" only when `read` is ok.
export async function loadEntryIdForFact(
  factId: string,
): Promise<Readonly<{ read: ReadState; entryId: string | null }>> {
  const { read, body } = await readParsed(
    `${API_BASE}/entries?fact_id=${encodeURIComponent(factId)}&limit=1`,
    parseEntries,
  );
  return { read, entryId: body?.[0]?.id ?? null };
}

/// The chart of accounts and whether the read that built it worked, as
/// `loadPeriods` answers: until backlog 5dbf54fa a failure was [], an
/// account picker with nothing in it.
export type AccountsRead = Readonly<{ read: ReadState; accounts: ReadonlyArray<Account> }>;

export async function loadAccounts(): Promise<AccountsRead> {
  const { read, body } = await readParsed(`${API_BASE}/accounts`, parseAccounts);
  return { read, accounts: body ?? [] };
}

export function loadTaxLiability(): Promise<StatementRead<TaxLiabilitySummary>> {
  return getParsed(`${API_BASE}/tax-liability`, parseTaxLiability);
}

export const ENTRIES_PER_ACCOUNT_CAP = 200;

export type EntriesPage = Readonly<{
  data: ReadonlyArray<LedgerEntry>;
  /// True when the response hit the per-account cap, signalling that
  /// older entries exist beyond this window. The `/api/ledger/entries`
  /// endpoint does not expose a total count today, so we infer "more
  /// available" from "we received exactly the cap" — an over-fetch by
  /// one row sharpens the signal (cap+1 → trim and mark capped).
  capped: boolean;
  /// Whether the read worked. An empty `data` is "no entries for this
  /// account" only when this is ok (backlog 1a2b67c9).
  read: ReadState;
}>;

export async function loadEntriesForAccount(
  accountCode: string | null,
): Promise<EntriesPage> {
  if (!accountCode) return { data: [], capped: false, read: okRead };
  const probe = ENTRIES_PER_ACCOUNT_CAP + 1;
  const { read, body } = await readParsed(
    `${API_BASE}/entries?account_code=${accountCode}&limit=${probe}`,
    parseEntries,
  );
  const rows = body ?? [];
  if (rows.length > ENTRIES_PER_ACCOUNT_CAP) {
    return { data: rows.slice(0, ENTRIES_PER_ACCOUNT_CAP), capped: true, read };
  }
  return { data: rows, capped: false, read };
}

export function loadEntryDetail(entryId: string): Promise<StatementRead<LedgerEntryDetail>> {
  return getParsed(`${API_BASE}/entries/${entryId}`, parseEntryDetail);
}

// ---------------------------------------------------------------------------
// Mutations
// ---------------------------------------------------------------------------

export async function createManualEntry(input: ManualEntryInput): Promise<ManualEntryResponse> {
  const resp = await fetch(`${API_BASE}/journal-entries`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
  });
  if (!resp.ok) throw new Error(`${resp.status}: ${await resp.text()}`);
  return resp.json();
}

export async function reverseEntry(
  source: LedgerEntryDetail,
): Promise<ManualEntryResponse> {
  const today = appToday();
  const lines: ReadonlyArray<ManualEntryLineInput> = source.lines.map((l) => ({
    account_code: l.account_code,
    debit_cents: l.credit_cents,
    credit_cents: l.debit_cents,
    memo: l.memo,
  }));
  const memo =
    `Reverses entry ${source.id}` + (source.memo ? ` — ${source.memo}` : '');
  return createManualEntry({ posted_on: today, memo, lines });
}

/// Format a USD cent value for display. Delegates to the shared
/// `formatMoney` helper so finance tables follow the same
/// precision conventions as the rest of the SPA.
///
/// - `formatUsd(192_000_00)` → `"$192,000"` (auto: ≥$100 rounds)
/// - `formatUsd(4_250)` → `"$42.50"` (auto: <$100 keeps cents)
/// - `formatUsd(192_000_00, 'cents')` → `"$192,000.00"` (force cents)
///
/// Pass `'cents'` on entry-detail / edit views where the cent
/// precision is load-bearing; the default is the right shape for
/// listings, tiles, and totals where cents add visual noise.
export function formatUsd(
  amount_cents: number,
  precision: 'auto' | 'cents' | 'whole' = 'auto',
): string {
  if (!Number.isFinite(amount_cents)) return '—';
  return formatMoney(
    { amount_cents, currency: 'USD' },
    { precision },
  );
}
