// Runtime schemas for the vendor and vendor-invoice lists, each typed
// against the type it validates so the two cannot drift (see
// finance/schemas.ts). Shapes: boss-inventory src/types.rs `Vendor`,
// `VendorInvoice`. The vendor CRM reads are checked in ./api.ts.

import { bodyParser, code, keyed, z } from '../data/parseResponse';
import type { BehaviorSource, Vendor, VendorInvoice } from './types';

const VendorSchema: z.ZodType<Vendor> = z.object({
  id: z.string(),
  name: z.string().nullable(),
  contact_name: z.string().nullable(),
  contact_email: z.string().nullable(),
  city: z.string().nullable(),
  state: z.string().nullable(),
  lead_time_days: z.int(),
  payment_terms: z.string().nullable(),
  category: z.string().nullable(),
  behavior: z
    .object({
      lead_time_days: z.number(),
      lead_spread_days: z.number(),
      fulfilment_rate: z.number(),
      ap_payment_days: z.number(),
      ap_spread_days: z.number(),
      provenance: z.object({ source: code<BehaviorSource>(), template: z.string().nullable().optional() }),
    })
    .nullable()
    .optional(),
});

const VendorInvoiceSchema: z.ZodType<VendorInvoice> = z.object({
  id: z.string(),
  po_id: z.string(),
  vendor: z.string(),
  vendor_invoice_no: z.string(),
  amount_cents: z.int(),
  currency: z.string(),
  received_on: z.string(),
  matched_on: z.string().nullable(),
  approved_on: z.string().nullable(),
  paid_on: z.string().nullable(),
  status: z.string(),
  discrepancy_cents: z.int().nullable(),
  discrepancy_kind: z.string().nullable(),
});

export const parseVendors = bodyParser(keyed(VendorSchema, (v) => v.id, 'a vendor id'), 'a list of vendors');
export const parseVendorInvoices = bodyParser(
  keyed(VendorInvoiceSchema, (vi) => vi.id, 'an invoice id'),
  'a list of vendor invoices',
);
