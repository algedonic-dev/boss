// The purchase-order list as boss-inventory serializes it (src/types.rs
// `PurchaseOrder`), parsed at its one fetch (backlogs 5dbf54fa, d32ef6e0).

import { afterEach, describe, expect, test } from 'bun:test';
import { loadPurchaseOrders } from './api';
import { parsePurchaseOrders } from './schemas';

const URL = '/api/inventory/orders';
const line = { part_sku: 'HOPS', qty: 4, unit_cost_cents: 2_500, currency: 'USD' };
const po = {
  id: 'po-1', vendor: 'vendor-1', status: 'draft', placed_on: '2026-09-20', expected_on: '2026-09-30',
  received_on: '2026-10-01', lines: [line],
};
/// What a draft may leave out; `received_on` is null until it arrives.
const NULLABLE = ['vendor', 'placed_on', 'expected_on', 'received_on'];

describe('parsePurchaseOrders', () => {
  test('none, and one whole order, are read as sent', () => {
    expect(parsePurchaseOrders(URL, [])).toEqual([]);
    expect(parsePurchaseOrders(URL, [po])).toEqual([po]);
  });

  test("a status this bundle has no word for is the Class registry's, not a bad body", () => {
    expect(parsePurchaseOrders(URL, [{ ...po, status: 'tenant-awaiting-import' }])[0]!.status).toBe('tenant-awaiting-import');
  });

  test('a part bought on two lines is an answer', () => {
    const twice = { ...po, lines: [line, { ...line, qty: 2 }] };
    expect(parsePurchaseOrders(URL, [twice])).toEqual([twice]);
  });

  for (const body of [null, 'down', { error: 'inventory down' }, { data: [po] }, {}]) {
    test(`${JSON.stringify(body)} is refused, naming the read`, () => {
      expect(() => parsePurchaseOrders(URL, body)).toThrow(`${URL}: the answer is not a list of purchase orders (`);
    });
  }

  for (const field of Object.keys(po)) {
    test(`a null ${field} is ${NULLABLE.includes(field) ? 'an answer' : 'refused by name'}`, () => {
      const body = [{ ...po, [field]: null }];
      if (NULLABLE.includes(field)) expect(parsePurchaseOrders(URL, body) as unknown).toEqual(body);
      else expect(() => parsePurchaseOrders(URL, body)).toThrow(`(0.${field}: `);
    });
    test(`an order with no ${field} is refused by name`, () => {
      const { [field as keyof typeof po]: _gone, ...rest } = po;
      expect(() => parsePurchaseOrders(URL, [rest])).toThrow(`(0.${field}: `);
    });
  }

  for (const field of Object.keys(line)) {
    test(`a line with a null ${field} is refused by name`, () => {
      expect(() => parsePurchaseOrders(URL, [{ ...po, lines: [{ ...line, [field]: null }] }]))
        .toThrow(`(0.lines.0.${field}: `);
    });
  }

  test('money and quantity that are not whole are refused', () => {
    for (const bad of [1.5, '4', 2 ** 60]) {
      expect(() => parsePurchaseOrders(URL, [{ ...po, lines: [{ ...line, unit_cost_cents: bad }] }])).toThrow('unit_cost_cents: ');
      expect(() => parsePurchaseOrders(URL, [{ ...po, lines: [{ ...line, qty: bad }] }])).toThrow('qty: ');
    }
  });

  test('an order repeated is refused, as the tables key their rows by it', () => {
    expect(() => parsePurchaseOrders(URL, [po, po])).toThrow('an order id is repeated');
  });
});

describe('loadPurchaseOrders', () => {
  const realFetch = globalThis.fetch;
  afterEach(() => { globalThis.fetch = realFetch; });
  const answer = (make: () => Promise<Response>): string[] => {
    const asked: string[] = [];
    globalThis.fetch = ((url: string) => { asked.push(url); return make(); }) as unknown as typeof fetch;
    return asked;
  };

  test('reads the list', async () => {
    const asked = answer(async () => Response.json([po]));
    expect(await loadPurchaseOrders()).toEqual({ kind: 'ready', data: [po] });
    expect(asked).toEqual([URL]);
  });

  for (const [what, make] of [
    ['a body that is not the list', async () => Response.json({})],
    ['a body that is not JSON', async () => new Response('not json')],
    ['a dead network', async () => { throw new TypeError('Failed to fetch'); }],
    ['a 503', async () => new Response('down', { status: 503 })],
    ['a refusal', async () => new Response('no grant', { status: 403 })],
  ] as const) {
    test(`${what} is a failed read that names it once`, async () => {
      answer(make);
      const read = await loadPurchaseOrders();
      if (read.kind !== 'failed') throw new Error('expected failed');
      expect(read.error.split(URL).length - 1).toBe(1);
      expect(read.error.startsWith(`${URL}: `)).toBe(true);
      expect(read.refused).toBe(what === 'a refusal' ? true : undefined);
    });
  }
});
