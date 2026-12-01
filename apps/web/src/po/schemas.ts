// Runtime schema for the purchase-order list, typed against the type it
// validates so the two cannot drift (see finance/schemas.ts).

import { bodyParser, keyed, z } from '../data/parseResponse';
import type { PurchaseOrder } from './types';

const PurchaseOrderSchema: z.ZodType<PurchaseOrder> = z.object({
  id: z.string(),
  vendor: z.string().nullable(),
  status: z.string(),
  placed_on: z.string().nullable(),
  expected_on: z.string().nullable(),
  received_on: z.string().nullable(),
  lines: z.array(
    z.object({
      part_sku: z.string(),
      qty: z.int(),
      unit_cost_cents: z.int(),
      currency: z.string(),
    }),
  ),
});

export const parsePurchaseOrders = bodyParser(
  keyed(PurchaseOrderSchema, (po) => po.id, 'an order id'),
  'a list of purchase orders',
);
