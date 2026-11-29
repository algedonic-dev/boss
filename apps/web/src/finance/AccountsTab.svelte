<script lang="ts">
  // Financial accounts — money held outside BOSS as the world states it
  // (design 02894662, backlog e955e8e9: Algedonic's first product
  // outcome). The Stripe balance, projected by boss-ledger from the
  // `stripe-balance` gauge sensor's newest reading: available as the
  // headline, pending beside it, every currency Stripe returns, and the
  // instant Stripe stated it. A stale or unreadable figure is drawn as
  // trouble beside the figure, never as a zero (./financialAccounts
  // accountTrouble). Re-read every minute: the sensor reads every 15.

  import Section from '@boss/web-kit/ui/Section.svelte';
  import type { Remote } from '../data/remote';
  import {
    accountTrouble,
    formatBalance,
    loadFinancialAccounts,
    when,
    type FinancialAccounts,
  } from './financialAccounts';

  let read = $state<Remote<FinancialAccounts>>({ kind: 'loading' });

  $effect(() => {
    let cancelled = false;
    const load = async () => {
      const r = await loadFinancialAccounts();
      if (!cancelled) read = r;
    };
    void load();
    const timer = window.setInterval(() => void load(), 60_000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  });
</script>

<div class="financial-accounts-tab">
  <Section title="Financial accounts">
    {#if read.kind === 'loading'}
      <p class="empty">Loading financial accounts…</p>
    {:else if read.kind === 'failed'}
      <p class="empty load-failed" role="alert">Financial accounts unavailable. {read.error}</p>
    {:else if read.data.data.length === 0}
      <p class="empty">No financial accounts: no sensor on this instance reads a balance.</p>
    {:else}
      {#each read.data.data as account (account.id)}
        {@const trouble = accountTrouble(account)}
        <article class="financial-account {trouble ? 'financial-account-troubled' : ''}" data-account={account.id}>
          <header class="financial-account-head">
            <strong>{account.label}</strong>
            <span class="financial-account-provider">{account.provider}</span>
          </header>
          {#if trouble}
            <p class="financial-account-trouble" role="alert">{trouble}</p>
          {/if}
          {#if account.balances.length > 0}
            <table class="financial-account-balances">
              <thead>
                <tr><th>Currency</th><th>Available</th><th>Pending</th></tr>
              </thead>
              <tbody>
                {#each account.balances as b (b.currency)}
                  <tr>
                    <td>{b.currency.toUpperCase()}</td>
                    <td class="financial-account-available">{formatBalance(b.available_cents, b.currency)}</td>
                    <td class="financial-account-pending">{formatBalance(b.pending_cents, b.currency)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          {/if}
          <p class="financial-account-asof">
            {#if account.observed_at}As of {when(account.observed_at)}{:else}Never read{/if}
            {#if account.polled_at}· last polled {when(account.polled_at)}{/if}
          </p>
        </article>
      {/each}
    {/if}
  </Section>
</div>

<style>
  .financial-account {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: var(--row-pad-y) var(--row-pad-x);
    margin-bottom: 12px;
  }
  .financial-account-troubled {
    border-color: var(--err);
    background: var(--err-wash);
  }
  .financial-account-head {
    display: flex;
    gap: 8px;
    align-items: baseline;
  }
  .financial-account-provider {
    color: var(--text-dim);
    font-size: 0.85em;
  }
  .financial-account-trouble {
    color: var(--troubled-ink);
    font-weight: 600;
  }
  .financial-account-available {
    font-size: 1.25em;
    font-weight: 600;
  }
  .financial-account-asof {
    color: var(--text-dim);
    font-size: 0.85em;
    margin-bottom: 0;
  }
</style>
