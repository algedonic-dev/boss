import { describe, expect, test } from 'bun:test';
import { accountTrouble, formatBalance, parseFinancialAccounts, type FinancialAccount } from './financialAccounts';

// The Financial accounts tab (design 02894662, backlog e955e8e9): the
// Stripe balance as boss-ledger projects it, and its trouble drawn as
// trouble — a stale or unreadable figure is never a live one, and a
// wrong body is a failed read, never "no accounts".

const live: FinancialAccount = {
  id: 'stripe-balance',
  provider: 'stripe',
  label: 'Stripe balance',
  balances: [{ currency: 'usd', available_cents: 123_456, pending_cents: 4_200 }],
  observed_at: '2026-11-18T02:15:07Z',
  polled_at: '2026-11-18T02:15:00Z',
  stale: false,
  unreadable: null,
};

describe('parseFinancialAccounts', () => {
  test('reads the door body whole', () => {
    const body = { as_of: '2026-11-18T02:20:00Z', data: [live] };
    expect(parseFinancialAccounts(body)).toEqual(body);
  });

  test('a body that is not the door is refused, never an empty list', () => {
    expect(() => parseFinancialAccounts([])).toThrow();
    expect(() => parseFinancialAccounts({ data: [] })).toThrow(/as_of/);
    expect(() => parseFinancialAccounts({ as_of: 'x', data: [{ ...live, balances: [{ currency: 'usd', available_cents: '1', pending_cents: 0 }] }] })).toThrow(/available_cents/);
    expect(() => parseFinancialAccounts({ as_of: 'x', data: [{ ...live, stale: 'no' }] })).toThrow(/stale/);
  });
});

describe('accountTrouble', () => {
  test('a live figure has none', () => {
    expect(accountTrouble(live)).toBeNull();
  });

  test('stale past 30 minutes is trouble, naming the reading', () => {
    expect(accountTrouble({ ...live, stale: true })).toContain('Stale');
    expect(accountTrouble({ ...live, stale: true })).toContain('Nov 18, 2026, 02:15 UTC');
  });

  test('unreadable outranks stale and carries the reason', () => {
    const why = 'the last poll at 2026-11-18T02:30:00Z read no balance; the alarm sensor_unreadable:stripe-balance says why';
    const t = accountTrouble({ ...live, stale: true, unreadable: why });
    expect(t).toStartWith('Unreadable');
    expect(t).toContain('sensor_unreadable:stripe-balance');
  });

  test('no reading at all is trouble, not a zero balance', () => {
    expect(accountTrouble({ ...live, balances: [], observed_at: null, stale: true })).toContain('No reading yet');
  });
});

describe('formatBalance', () => {
  test('cents in the reading currency, to the cent', () => {
    expect(formatBalance(123_456, 'usd')).toContain('1,234.56');
    expect(formatBalance(7_000, 'eur')).toContain('70.00');
    expect(formatBalance(7_000, 'eur')).toContain('EUR');
  });

  // Review 7001b866 (P2): the tab draws every currency Stripe returns,
  // and Stripe states a zero-decimal amount in whole units — 10000 VND
  // is ten thousand dong, never 100.00 (https://docs.stripe.com/currencies).
  test('a zero-decimal currency is whole units, never divided by 100', () => {
    expect(formatBalance(10_000, 'vnd')).toBe('10,000 VND');
    expect(formatBalance(1_234, 'jpy')).toBe('¥1,234 JPY');
    expect(formatBalance(123_456, 'usd')).toBe('$1,234.56 USD');
  });

  test('ISK arrives two-decimal with 00 decimals and is drawn in whole krónur', () => {
    expect(formatBalance(50_000, 'isk')).toBe('500 ISK');
  });
});
