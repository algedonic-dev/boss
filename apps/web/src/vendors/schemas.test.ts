// The vendor and vendor-invoice lists as boss-inventory serializes them
// (src/types.rs `Vendor`, `VendorInvoice`), parsed at their one fetch
// each (backlog d0900959).

import { afterEach, describe, expect, test } from 'bun:test';
import { loadVendorInvoices, loadVendors } from './api';
import { parseVendorInvoices, parseVendors } from './schemas';

const provenance = { source: 'hand_set', template: 'hop-supplier' };
const behavior = {
  lead_time_days: 14.5, lead_spread_days: 2, fulfilment_rate: 0.95, ap_payment_days: 30, ap_spread_days: 5, provenance,
};
const vendor = {
  id: 'vnd-1', name: 'Cascade', contact_name: 'Rhea', contact_email: 'r@example.test', city: 'Yakima', state: 'WA',
  lead_time_days: 14, payment_terms: 'Net 30', category: 'hop-supplier', behavior,
};
const invoice = {
  id: 'bill-1', po_id: 'po-1', vendor: 'vnd-1', vendor_invoice_no: 'INV-1', amount_cents: 10_000, currency: 'USD',
  received_on: '2026-09-25', matched_on: '2026-09-26', approved_on: '2026-09-27', paid_on: '2026-09-28',
  status: 'paid', discrepancy_cents: 5, discrepancy_kind: 'overbilled',
};

type Parse = (url: string, raw: unknown) => ReadonlyArray<unknown>;
/// [parser, its name for the answer, the read, a whole row, the fields
/// that may be null, the fields that may be left out]
const LISTS: ReadonlyArray<readonly [Parse, string, string, Record<string, unknown>, ReadonlyArray<string>, ReadonlyArray<string>]> = [
  [parseVendors, 'a list of vendors', '/api/inventory/vendors', vendor,
    ['name', 'contact_name', 'contact_email', 'city', 'state', 'payment_terms', 'category', 'behavior'], ['behavior']],
  [parseVendorInvoices, 'a list of vendor invoices', '/api/inventory/vendor-invoices', invoice,
    ['matched_on', 'approved_on', 'paid_on', 'discrepancy_cents', 'discrepancy_kind'], []],
];

for (const [parse, what, url, row, nullable, optional] of LISTS) {
  describe(what, () => {
    test('none, and one whole row, are read as sent', () => {
      expect(parse(url, [])).toEqual([]);
      expect(parse(url, [row])).toEqual([row]);
    });
    for (const body of [null, 'down', { error: 'inventory down' }, { data: [row] }, {}]) {
      test(`${JSON.stringify(body).slice(0, 40)} is refused, naming the read`, () => {
        expect(() => parse(url, body)).toThrow(`${url}: the answer is not ${what} (`);
      });
    }
    test('a repeated row is refused, as the tables key their rows by it', () => {
      expect(() => parse(url, [row, row])).toThrow('is repeated');
    });
    for (const field of Object.keys(row)) {
      test(`a null ${field} is ${nullable.includes(field) ? 'an answer' : 'refused by name'}`, () => {
        const body = [{ ...row, [field]: null }];
        if (nullable.includes(field)) expect(parse(url, body)).toEqual(body);
        else expect(() => parse(url, body)).toThrow(`(0.${field}: `);
      });
      test(`a row with no ${field} is ${optional.includes(field) ? 'an answer' : 'refused by name'}`, () => {
        const { [field]: _gone, ...rest } = row;
        if (optional.includes(field)) expect(parse(url, [rest])).toEqual([rest]);
        else expect(() => parse(url, [rest])).toThrow(`(0.${field}: `);
      });
    }
  });
}

describe('what each list leaves to its server', () => {
  test("a vendor invoice's status and discrepancy are the Class registry's words", () => {
    const row = { ...invoice, status: 'tenant-credit-review', discrepancy_kind: 'tenant-freight' };
    expect(parseVendorInvoices('/x', [row])).toEqual([row]);
  });
  test('the bill lines boss-inventory sends beside it are not a bad body', () => {
    const lines = [{ part_sku: 'HOPS', qty: 4, unit_cost_cents: 2_500 }];
    expect(parseVendorInvoices('/x', [{ ...invoice, lines }])).toEqual([invoice]);
  });
  test('money and lead time that are not whole numbers are refused', () => {
    for (const bad of [1.5, '100', 2 ** 60]) {
      expect(() => parseVendorInvoices('/x', [{ ...invoice, amount_cents: bad }])).toThrow('(0.amount_cents: ');
      expect(() => parseVendorInvoices('/x', [{ ...invoice, discrepancy_cents: bad }])).toThrow('(0.discrepancy_cents: ');
      expect(() => parseVendors('/x', [{ ...vendor, lead_time_days: bad }])).toThrow('(0.lead_time_days: ');
    }
  });
  for (const field of Object.keys(behavior)) {
    test(`a behavior with a null ${field} is refused by name`, () => {
      expect(() => parseVendors('/x', [{ ...vendor, behavior: { ...behavior, [field]: null } }]))
        .toThrow(`(0.behavior.${field}: `);
    });
  }
  test('a learned profile names no template, and a source this bundle has no word for is read', () => {
    for (const p of [{ source: 'data_derived', template: null }, { source: 'imported' }]) {
      const row = { ...vendor, behavior: { ...behavior, provenance: p } };
      expect(parseVendors('/x', [row]) as unknown).toEqual([row]);
    }
    expect(() => parseVendors('/x', [{ ...vendor, behavior: { ...behavior, provenance: { template: null } } }]))
      .toThrow('(0.behavior.provenance.source: ');
  });
});

describe('the two loaders', () => {
  const realFetch = globalThis.fetch;
  afterEach(() => { globalThis.fetch = realFetch; });

  test('each reads its own list, and a wrong body or a dead network is its named failure', async () => {
    for (const [load, url, row] of [
      [loadVendors, '/api/inventory/vendors', vendor],
      [loadVendorInvoices, '/api/inventory/vendor-invoices', invoice],
    ] as const) {
      const asked: string[] = [];
      let make = async (): Promise<Response> => Response.json([row]);
      globalThis.fetch = ((u: string) => { asked.push(u); return make(); }) as unknown as typeof fetch;
      expect(await load() as unknown).toEqual({ kind: 'ready', data: [row] });
      make = async () => Response.json({ data: [row] });
      expect((await load() as { error: string }).error).toStartWith(`${url}: the answer is not a list`);
      make = async () => { throw new TypeError('Failed to fetch'); };
      expect(await load()).toEqual({ kind: 'failed', error: `${url}: Failed to fetch` });
      expect(asked).toEqual([url, url, url]);
    }
  });
});
