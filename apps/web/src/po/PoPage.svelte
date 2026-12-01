<script lang="ts">
  // Purchase order detail — port of apps/web/src/po/PoPage.tsx.

  import Breadcrumb from '@boss/web-kit/ui/Breadcrumb.svelte';
  import EntityLink from '@boss/web-kit/ui/EntityLink.svelte';
  import Meta from '@boss/web-kit/ui/Meta.svelte';
  import Section from '@boss/web-kit/ui/Section.svelte';
  import { formatMoney } from '@boss/web-kit/ui/money';
  import type { Remote } from '../data/remote';
  import { loadVendorInvoices } from '../vendors/api';
  import type { VendorInvoice } from '../vendors/types';
  import { loadPurchaseOrders } from './api';
  import type { PurchaseOrder } from './types';
  import { href } from '../router';

  type Props = { poId: string };
  let { poId }: Props = $props();

  /// Each read settles on its own. A FAILED orders read is rendered
  /// instead of "Purchase order not found", which is a claim only a
  /// successful lookup gets to make (packet 3fba9c35). A failed invoices
  /// read leaves the order standing and its bills unknown: the two shared
  /// one catch until backlog d0900959, so a dead invoices read was
  /// reported as the order failing to load.
  let orders = $state<Remote<ReadonlyArray<PurchaseOrder>>>({ kind: 'loading' });
  let invoices = $state<Remote<ReadonlyArray<VendorInvoice>>>({ kind: 'loading' });

  $effect(() => {
    let cancelled = false;
    void loadPurchaseOrders().then((read) => {
      if (!cancelled) orders = read;
    });
    void loadVendorInvoices().then((read) => {
      if (!cancelled) invoices = read;
    });
    return () => {
      cancelled = true;
    };
  });

  let id = $derived(decodeURIComponent(poId));
  let po = $derived<PurchaseOrder | undefined>(
    orders.kind === 'ready' ? orders.data.find((p) => p.id === id) : undefined,
  );
  let billsUnknown = $derived(invoices.kind !== 'ready');
  /// A figure built from a read that has not answered is not a figure.
  function billed(figure: string | number): string | number {
    return billsUnknown ? '?' : figure;
  }
</script>

{#if orders.kind === 'loading'}
  <div class="catalog theme-exec">
    <p class="empty">Loading PO…</p>
  </div>
{:else if orders.kind === 'failed'}
  <div class="catalog theme-exec">
    <p class="empty load-failed" role="alert">
      Couldn't load this purchase order — {orders.error}
    </p>
  </div>
{:else if !po}
  <div class="catalog theme-exec">
    <Breadcrumb to={href('/finance')}>
      ← Finance
    </Breadcrumb>
    <div class="exec-header"><h1 class="exec-title">Purchase order not found</h1></div>
    <p class="empty">No PO record for <code>{id}</code>.</p>
  </div>
{:else}
  {@const lines = po.lines}
  {@const totalCents = lines.reduce((s, l) => s + l.qty * l.unit_cost_cents, 0)}
  {@const currency = lines[0]?.currency ?? 'USD'}
  {@const bills = invoices.kind === 'ready' ? invoices.data.filter((vi) => vi.po_id === po.id) : []}
  {@const billedCents = bills.reduce((s, vi) => s + vi.amount_cents, 0)}

  <div class="detail-page theme-exec">
    <Breadcrumb to={href('/finance')}>
      ← Finance
    </Breadcrumb>

    <header class="detail-hero">
      <div>
        <div class="detail-eyebrow">
          <EntityLink kind="po" id={po.id} /> · {po.status.replace(/-/g, ' ')}
        </div>
        <h1 class="detail-title">
          {#if po.vendor}<EntityLink kind="vendor" id={po.vendor} />{:else}No vendor yet{/if}
        </h1>
        <div class="detail-tagline">
          Placed {po.placed_on ?? '—'} · expected {po.expected_on ?? '—'}
          {#if po.received_on} · received {po.received_on}{/if}
        </div>
        <div class="detail-meta">
          <Meta label="Lines">{lines.length}</Meta>
          <Meta label="Total">
            {formatMoney({ amount_cents: totalCents, currency })}
          </Meta>
          <Meta label="Bills">{billed(bills.length)}</Meta>
          <Meta label="Billed">
            {billed(formatMoney({ amount_cents: billedCents, currency }))}
          </Meta>
        </div>
      </div>
    </header>

    <div class="tab-grid">
      <Section title="Summary">
          <dl class="kv">
            <dt>PO</dt><dd><EntityLink kind="po" id={po.id} /></dd>
            <dt>Vendor</dt><dd>{#if po.vendor}<EntityLink kind="vendor" id={po.vendor} />{:else}—{/if}</dd>
            <dt>Status</dt><dd>{po.status.replace(/-/g, ' ')}</dd>
            <dt>Placed</dt><dd>{po.placed_on ?? '—'}</dd>
            <dt>Expected</dt><dd>{po.expected_on ?? '—'}</dd>
            <dt>Received</dt><dd>{po.received_on ?? '—'}</dd>
          </dl>
      </Section>

      <Section title={`Lines (${lines.length})`} wide>
          {#if lines.length === 0}
            <p class="empty">No lines on this PO.</p>
          {:else}
            <table class="data-table">
              <thead>
                <tr>
                  <th>Part</th>
                  <th class="num">Qty</th>
                  <th class="num">Unit cost</th>
                  <th class="num">Line total</th>
                </tr>
              </thead>
              <tbody>
                <!-- By position: an order may buy one part on two lines. -->
                {#each lines as l, at (at)}
                  <tr>
                    <td class="mono"><EntityLink kind="part" id={l.part_sku} /></td>
                    <td class="num">{l.qty}</td>
                    <td class="num">{formatMoney({ amount_cents: l.unit_cost_cents, currency: l.currency })}</td>
                    <td class="num">{formatMoney({ amount_cents: l.qty * l.unit_cost_cents, currency: l.currency })}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          {/if}
      </Section>

      <Section title={`Vendor invoices (${billed(bills.length)})`} wide>
          {#if invoices.kind === 'failed'}
            <p class="empty load-failed" role="alert">
              Couldn't load vendor invoices — {invoices.error}
            </p>
          {:else if invoices.kind === 'loading'}
            <p class="empty">Loading vendor invoices…</p>
          {:else if bills.length === 0}
            <p class="empty">No invoices received against this PO.</p>
          {:else}
            <table class="data-table">
              <thead>
                <tr>
                  <th>Invoice #</th>
                  <th>Received</th>
                  <th>Status</th>
                  <th class="num">Amount</th>
                  <th>Discrepancy</th>
                </tr>
              </thead>
              <tbody>
                {#each bills as vi (vi.id)}
                  <tr>
                    <td class="mono"><EntityLink kind="vendor-invoice" id={vi.id} label={vi.vendor_invoice_no} /></td>
                    <td>{vi.received_on}</td>
                    <td>{vi.status}</td>
                    <td class="num">{formatMoney({ amount_cents: vi.amount_cents, currency: vi.currency })}</td>
                    <td>
                      {#if vi.discrepancy_kind}
                        {vi.discrepancy_kind}{vi.discrepancy_cents ? ` · ${formatMoney({ amount_cents: vi.discrepancy_cents, currency: vi.currency })}` : ''}
                      {:else}
                        —
                      {/if}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          {/if}
      </Section>
    </div>
  </div>
{/if}
