<script lang="ts">
  // Vendors list — port of apps/web/src/vendors/VendorsList.tsx.
  //
  // Aggregates POs + vendor invoices by vendor name and shows open PO
  // counts + outstanding balances. Sits under the Know bucket.

  import PageHeader from '@boss/web-kit/ui/PageHeader.svelte';
  import FilterGroup from '@boss/web-kit/ui/FilterGroup.svelte';
  import FilterButton from '@boss/web-kit/ui/FilterButton.svelte';
  import SearchInput from '@boss/web-kit/ui/SearchInput.svelte';
  import EntityLink from '@boss/web-kit/ui/EntityLink.svelte';
  import { formatMoney } from '@boss/web-kit/ui/money';
  import { loadPurchaseOrders } from '../po/api';
  import type { PurchaseOrder } from '../po/types';
  import { loadVendorInvoices, loadVendors, VENDORS_URL } from './api';
  import type { Vendor, VendorInvoice } from './types';
  import { purchaseOrderIsOpen, vendorInvoiceIsPaid } from './vendor-status';
  import {
    emptyState,
    loadingRead,
    okRead,
    readStateOf,
    type ReadState,
  } from '../data/readState';
  import ListEmpty from '../data/ListEmpty.svelte';

  let vendors = $state<ReadonlyArray<Vendor>>([]);
  let pos = $state<ReadonlyArray<PurchaseOrder>>([]);
  let bills = $state<ReadonlyArray<VendorInvoice>>([]);
  let vendorsRead = $state<ReadState>(loadingRead);
  let loading = $derived(vendorsRead.kind === 'loading');
  let error = $derived(vendorsRead.kind === 'failed' ? vendorsRead.error : null);
  // The two reads the per-vendor counts are built from. Until backlog
  // 223ebcd6 a refused one was parsed as `[]`, so an inventory outage
  // painted every vendor as owing nothing with no line saying why; the
  // outcome now survives beside the rows and the page says it.
  let ordersRead = $state<ReadState>(okRead);
  let billsRead = $state<ReadState>(okRead);

  let category = $state<string>('all');
  let stateFilter = $state<string>('all');
  let query = $state('');

  // Each read is fetched AND checked in its own try (po/api.ts, ./api.ts),
  // so a side failure is its own line and the vendor rows stand (backlog
  // aaeb02d6), and a 200 that is not the list is a failure too (d0900959).
  $effect(() => {
    let cancelled = false;
    (async () => {
      const [v, p, i] = await Promise.all([loadVendors(), loadPurchaseOrders(), loadVendorInvoices()]);
      if (cancelled) return;
      vendors = v.kind === 'ready' ? v.data : [];
      pos = p.kind === 'ready' ? p.data : [];
      bills = i.kind === 'ready' ? i.data : [];
      ordersRead = readStateOf(p);
      billsRead = readStateOf(i);
      vendorsRead = readStateOf(v);
    })();
    return () => {
      cancelled = true;
    };
  });

  let categories = $derived(
    [...new Set(vendors.map((v) => v.category).filter((c): c is string => c !== null))].sort(),
  );
  let states = $derived(
    [...new Set(vendors.map((v) => v.state).filter((s): s is string => s !== null))].sort(),
  );

  let rows = $derived(
    vendors.map((v) => {
      const vendorPos = pos.filter((po) => po.vendor === v.name);
      const openPos = vendorPos.filter((po) => purchaseOrderIsOpen(po.status));
      const vendorBills = bills.filter((b) => b.vendor === v.name);
      const unpaidBills = vendorBills.filter((b) => !vendorInvoiceIsPaid(b.status));
      const outstandingCents = unpaidBills.reduce((s, b) => s + b.amount_cents, 0);
      return {
        vendor: v,
        totalPos: vendorPos.length,
        openPos: openPos.length,
        unpaidBills: unpaidBills.length,
        outstandingCents,
      };
    }),
  );

  let visible = $derived(
    rows.filter((r) => {
      if (category !== 'all' && r.vendor.category !== category) return false;
      if (stateFilter !== 'all' && r.vendor.state !== stateFilter) return false;
      if (query) {
        const q = query.toLowerCase();
        const hay = `${r.vendor.id} ${r.vendor.name} ${r.vendor.contact_name}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    }),
  );

  // Read failed, no vendors, or the filters hid them (backlog 0ef5e008).
  let listState = $derived(
    emptyState(
      [{ source: VENDORS_URL, state: vendorsRead }],
      vendors.length,
      visible.length,
    ),
  );

  let totalOpenPos = $derived(rows.reduce((s, r) => s + r.openPos, 0));
  let totalOutstandingCents = $derived(
    rows.reduce((s, r) => s + r.outstandingCents, 0),
  );

  let ordersUnknown = $derived(ordersRead.kind === 'failed');
  let billsUnknown = $derived(billsRead.kind === 'failed');

  // Each failed count read, with the columns it leaves unknown — the
  // columns stay, and read `?` rather than a zero nobody measured.
  let failedCounts = $derived(
    [
      { what: 'purchase orders', read: ordersRead, columns: 'Open POs' },
      { what: 'vendor invoices', read: billsRead, columns: 'Unpaid bills and Outstanding' },
    ].flatMap((f) =>
      f.read.kind === 'failed' ? [{ ...f, error: f.read.error }] : [],
    ),
  );

  // Under a failed list read every figure in the header is unknown, and
  // "0 vendors · 0 open POs · $0.00 outstanding" above the failure line
  // read as an answer (sweep c3e4edcc, vendors gap 2).
  let subtitle = $derived(
    error
      ? 'Vendor count unknown — the read failed'
      : [
          ordersUnknown
            ? 'open POs unknown'
            : `${totalOpenPos} open PO${totalOpenPos === 1 ? '' : 's'}`,
          billsUnknown
            ? 'outstanding unknown'
            : `${formatMoney({ amount_cents: totalOutstandingCents, currency: 'USD' })} outstanding across all vendors`,
        ].join(' · '),
  );
</script>

<div class="catalog theme-exec">
  <PageHeader
    eyebrow="Know"
    title={error ? 'Vendors' : `${vendors.length} vendors`}
    {subtitle}
  />

  <div class="catalog-layout">
    <aside class="catalog-filters">
      <FilterGroup label="Search">
          <SearchInput bind:value={query} placeholder="Vendor, contact…" label="Search vendors" />
      </FilterGroup>
      <FilterGroup label="Category">
          <FilterButton active={category === 'all'} onclick={() => (category = 'all')}>
            All ({vendors.length})
          </FilterButton>
          {#each categories as c (c)}
            <FilterButton active={category === c} onclick={() => (category = c)}>
                {c.replace(/-/g, ' ')} ({vendors.filter((v) => v.category === c).length})
            </FilterButton>
          {/each}
      </FilterGroup>
      <FilterGroup label="State">
          <FilterButton active={stateFilter === 'all'} onclick={() => (stateFilter = 'all')}>
            All
          </FilterButton>
          {#each states as s (s)}
            <FilterButton active={stateFilter === s} onclick={() => (stateFilter = s)}>
              {s}
            </FilterButton>
          {/each}
      </FilterGroup>
    </aside>

    <section class="list-section">
      {#if !loading && !error}
        {#each failedCounts as f (f.what)}
          <p class="empty load-failed" role="alert">
            Couldn't load {f.what} — {f.error}. {f.columns} below are unknown, not zero.
          </p>
        {/each}
      {/if}
      {#if listState.kind !== 'rows'}
        <!-- An empty source is not a filter's fault: until backlog
             35aeb30d this read the filters line with no filter set. The
             helper decides it now, as on every list page (0ef5e008). -->
        <ListEmpty view={listState} words={{ what: 'vendors', noun: 'vendors' }} />
      {:else}
        <table class="data-table data-table-striped">
          <thead>
            <tr>
              <th>Vendor</th>
              <th>Category</th>
              <th>Location</th>
              <th>Terms</th>
              <th class="num">Lead time</th>
              <th class="num">Open POs</th>
              <th class="num">Unpaid bills</th>
              <th class="num">Outstanding</th>
            </tr>
          </thead>
          <tbody>
            {#each visible as r (r.vendor.id)}
              <tr>
                <td>
                  <EntityLink kind="vendor" id={r.vendor.id} label={r.vendor.name} />
                </td>
                <td>{r.vendor.category?.replace(/-/g, ' ') ?? '—'}</td>
                <td>{r.vendor.city ?? '—'}, {r.vendor.state ?? '—'}</td>
                <td>{r.vendor.payment_terms ?? '—'}</td>
                <td class="num">{r.vendor.lead_time_days}d</td>
                <td class="num">
                  {#if ordersUnknown}
                    <span title="purchase orders did not load">?</span>
                  {:else if r.openPos > 0}
                    {r.openPos}<span style="color:var(--static); margin-left:4px">/ {r.totalPos}</span>
                  {:else}
                    <span style="color:var(--static)">0</span>
                  {/if}
                </td>
                <td class="num">
                  {#if billsUnknown}
                    <span title="vendor invoices did not load">?</span>
                  {:else if r.unpaidBills > 0}
                    {r.unpaidBills}
                  {:else}
                    <span style="color:var(--static)">0</span>
                  {/if}
                </td>
                <td class="num">
                  {#if billsUnknown}
                    <span title="vendor invoices did not load">?</span>
                  {:else if r.outstandingCents > 0}
                    {formatMoney({ amount_cents: r.outstandingCents, currency: 'USD' })}
                  {:else}
                    <span style="color:var(--static)">—</span>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </section>
  </div>
</div>
