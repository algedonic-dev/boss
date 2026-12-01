// Purchase-order types, aligned with boss-inventory `PurchaseOrder`
// (crates/modules/boss-inventory/src/types.rs). The one definition the
// PO page, the vendor pages and the finance approvals tab read: until
// backlog d32ef6e0 there were three, and the PO page's said a draft
// always has a vendor and dates, which the server does not.

export type PurchaseOrderLine = Readonly<{
  part_sku: string;
  qty: number;
  unit_cost_cents: number;
  currency: string;
}>;

export type PurchaseOrder = Readonly<{
  id: string;
  // Identity-first: a Draft PO can exist as a bare identity; vendor and
  // placement dates are set when it's placed (required-at-place).
  vendor: string | null;
  // A Class code, open to every tenant.
  status: string;
  placed_on: string | null;
  expected_on: string | null;
  received_on: string | null;
  lines: ReadonlyArray<PurchaseOrderLine>;
}>;
