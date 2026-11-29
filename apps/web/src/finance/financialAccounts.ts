// Financial accounts — money held outside BOSS, as the world states it
// (design 02894662, backlog e955e8e9: Algedonic's first product
// outcome, "a live Financial Accounts view in the Finance station that
// shows our available Stripe balance").
//
// The figure is boss-ledger's projection of the `stripe-balance` gauge
// sensor's newest reading (`GET /api/ledger/financial-accounts`). Its
// trouble is part of the answer: a figure older than 30 minutes is
// STALE and a sensor whose last poll read nothing is UNREADABLE, and
// both are drawn as trouble beside the figure — never as a zero, and
// never as a figure that looks current (CLAUDE.md §Diagnosis: "a
// troubled packet must look troubled").

import { formatDateTime } from '@boss/web-kit/ui/date';
import { formatMoney } from '@boss/web-kit/ui/money';
import { fetchRemote, type Remote } from '../data/remote';

export type Balance = Readonly<{
  currency: string;
  available_cents: number;
  pending_cents: number;
}>;

export type FinancialAccount = Readonly<{
  id: string;
  provider: string;
  label: string;
  balances: ReadonlyArray<Balance>;
  observed_at: string | null;
  polled_at: string | null;
  stale: boolean;
  unreadable: string | null;
}>;

export type FinancialAccounts = Readonly<{
  as_of: string;
  data: ReadonlyArray<FinancialAccount>;
}>;

function fail(what: string): never {
  throw new Error(`financial accounts: ${what}`);
}

const str = (v: unknown, what: string): string => (typeof v === 'string' ? v : fail(`${what} is not a string`));
const strOrNull = (v: unknown, what: string): string | null =>
  v === null || v === undefined ? null : str(v, what);
const int = (v: unknown, what: string): number =>
  typeof v === 'number' && Number.isInteger(v) ? v : fail(`${what} is not a whole number of cents`);

/// The door's body, checked once at the fetch: a body that is not this
/// shape is a FAILED read, so a wrong endpoint never draws as "no
/// accounts" (packet 3fba9c35).
export function parseFinancialAccounts(raw: unknown): FinancialAccounts {
  if (typeof raw !== 'object' || raw === null) fail('the body is not an object');
  const body = raw as Record<string, unknown>;
  if (!Array.isArray(body.data)) fail('`data` is not a list');
  return {
    as_of: str(body.as_of, 'as_of'),
    data: body.data.map((a: unknown, i: number) => {
      if (typeof a !== 'object' || a === null) fail(`account ${i} is not an object`);
      const r = a as Record<string, unknown>;
      if (!Array.isArray(r.balances)) fail(`account ${i}: balances is not a list`);
      return {
        id: str(r.id, 'id'),
        provider: str(r.provider, 'provider'),
        label: str(r.label, 'label'),
        balances: r.balances.map((b: unknown) => {
          const x = (typeof b === 'object' && b !== null ? b : fail('a balance is not an object')) as Record<string, unknown>;
          return {
            currency: str(x.currency, 'currency'),
            available_cents: int(x.available_cents, 'available_cents'),
            pending_cents: int(x.pending_cents, 'pending_cents'),
          };
        }),
        observed_at: strOrNull(r.observed_at, 'observed_at'),
        polled_at: strOrNull(r.polled_at, 'polled_at'),
        stale: typeof r.stale === 'boolean' ? r.stale : fail('stale is not a boolean'),
        unreadable: strOrNull(r.unreadable, 'unreadable'),
      };
    }),
  };
}

export function loadFinancialAccounts(): Promise<Exclude<Remote<FinancialAccounts>, { kind: 'loading' }>> {
  return fetchRemote('/api/ledger/financial-accounts', parseFinancialAccounts);
}

/// An instant as the factory reads it: UTC, to the minute.
export function when(iso: string): string {
  return `${formatDateTime(iso, { timeZone: 'UTC' })} UTC`;
}

/// What is wrong with an account's figure, in words, or null when it is
/// live. Unreadable outranks stale: it names why the figure stopped.
export function accountTrouble(a: FinancialAccount): string | null {
  if (a.unreadable) return `Unreadable — ${a.unreadable}`;
  if (a.observed_at === null) return 'No reading yet — the sensor has not read this account.';
  if (a.stale) return `Stale — the newest reading is from ${when(a.observed_at)}, more than 30 minutes ago.`;
  return null;
}

/// One amount in its own currency (Stripe's lowercase ISO code).
export function formatBalance(cents: number, currency: string): string {
  return formatMoney({ amount_cents: cents, currency: currency.toUpperCase() }, { precision: 'cents', showCode: true });
}
