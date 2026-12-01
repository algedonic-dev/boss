<script lang="ts">
  // Trial balance — port of apps/web/src/finance/TrialBalanceTab.tsx.
  //
  // Three nested tables: trial balance (by account), drill-down (entries
  // touching a selected account), entry detail (lines + fact payload).
  // Period changes run on their reviewed packets.

  import Section from '@boss/web-kit/ui/Section.svelte';
  import EntityLink from '@boss/web-kit/ui/EntityLink.svelte';
  import { type EntityKind } from '@boss/web-kit/ui/entity-href';
  import {
    centsToDollars,
    dateStamp,
    exportRows,
    printReport,
    type CsvColumn,
  } from './csvExport';
  import { shortId } from '../data/ids';
  import {
    formatUsd,
    loadEntriesForAccount,
    loadEntryDetail,
    loadEntryIdForFact,
    loadPeriods,
    loadTrialBalance,
    reverseEntry,
    whyFailed,
    type LedgerEntry,
    type LedgerEntryDetail,
    type Period,
    type TrialBalanceResponse,
    type TrialBalanceRow,
  } from './ledger';
  import { session } from '@boss/web-kit/session/session.svelte';
  import { financeOffersWrite } from './readOnly';
  import { permission } from '@boss/web-kit/session/permission.svelte';
  import { listView, okRead, type ReadState } from '../data/readState';
  import { appToday } from '@boss/web-kit/sim-clock';
  import { fileReopening, loadPeriodPackets, reopeningEnvelope, type PeriodPackets } from './periodPackets';
  import AccountDrillDown from './AccountDrillDown.svelte';
  import EntryDetail from './EntryDetail.svelte';

  // The entry a link opened: /finance?entry=<id> (NewJournalEntryPage
  // lands there after a post; entity-href's ledger-entry kind) or
  // ?fact=<id> (entity-href's fact kind), resolved to the entry that
  // fact posted. Empty is none; an entry wins over a fact (2ab44d55).
  type Props = {
    linkedEntryId?: string;
    linkedFactId?: string;
    onCloseLinked?: () => void;
  };
  let { linkedEntryId = '', linkedFactId = '', onCloseLinked = () => {} }: Props = $props();

  /// A fact's entry as read: a fact that posted no entry and a read
  /// that failed are different answers, and the page says which.
  type FactEntry =
    | { kind: 'loading' }
    | { kind: 'failed'; error: string }
    | { kind: 'none' }
    | { kind: 'found'; entryId: string };
  let factEntry = $state<FactEntry>({ kind: 'loading' });

  $effect(() => {
    const factId = linkedFactId;
    if (linkedEntryId || !factId) return;
    let cancelled = false;
    factEntry = { kind: 'loading' };
    (async () => {
      const res = await loadEntryIdForFact(factId);
      if (cancelled) return;
      factEntry =
        res.read.kind === 'failed'
          ? { kind: 'failed', error: res.read.error }
          : res.entryId
            ? { kind: 'found', entryId: res.entryId }
            : { kind: 'none' };
    })();
    return () => {
      cancelled = true;
    };
  });

  let asOf = $state('');
  let tb = $state<TrialBalanceResponse | null>(null);
  let tbFailure = $state('');
  let tbLoading = $state(true);
  let periods = $state<ReadonlyArray<Period>>([]);
  let periodsRead = $state<ReadState>(okRead);
  let periodsLoading = $state(true);
  /// A failed periods read is checked before the row count, so an
  /// outage cannot paint "No periods yet." (backlog 1a2b67c9).
  let periodsView = $derived(
    listView([{ source: 'ledger periods', state: periodsRead }], periods.length),
  );
  let selectedAccount = $state<string | null>(null);
  let selectedEntryId = $state<string | null>(null);
  let tbTick = $state(0);
  let periodsTick = $state(0);

  const mayRequest = permission('create', 'job');
  let offerRequest = $derived(financeOffersWrite(session, mayRequest.value));
  let packetRead = $state<PeriodPackets>({ protocols: [], packets: [] });
  let packetError = $state<string | null>(null);
  let packetsLoading = $state(true);
  let reopenReasons = $state<Record<string, string>>({});
  let filedRequests = $state<Record<string, string>>({});
  let reopenProtocol = $derived(packetRead.protocols.filter(row => row.action === 'reopen'));

  $effect(() => {
    void periodsTick;
    let cancelled = false;
    packetsLoading = true;
    packetError = null;
    loadPeriodPackets().then(result => {
      if (!cancelled) packetRead = result;
    }).catch(error => {
      if (!cancelled) packetError = String(error);
    }).finally(() => {
      if (!cancelled) packetsLoading = false;
    });
    return () => { cancelled = true; };
  });

  $effect(() => {
    const a = asOf;
    void tbTick;
    let cancelled = false;
    tbLoading = true;
    (async () => {
      const d = await loadTrialBalance(a || null);
      if (!cancelled) {
        tb = d?.kind === 'ready' ? d.data : null;
        tbFailure = whyFailed(d);
        tbLoading = false;
      }
    })();
    return () => {
      cancelled = true;
    };
  });

  $effect(() => {
    void periodsTick;
    let cancelled = false;
    periodsLoading = true;
    (async () => {
      const res = await loadPeriods();
      if (!cancelled) {
        periods = res.periods;
        periodsRead = res.read;
        periodsLoading = false;
      }
    })();
    return () => {
      cancelled = true;
    };
  });

  function exportCsv(t: TrialBalanceResponse, a: string): void {
    const columns: ReadonlyArray<CsvColumn<TrialBalanceRow>> = [
      { header: 'Account code', value: (r) => r.account_code },
      { header: 'Account name', value: (r) => r.account_name },
      { header: 'Kind', value: (r) => r.kind },
      { header: 'Normal side', value: (r) => r.normal_side },
      { header: 'Debits', value: (r) => centsToDollars(r.debit_total_cents) },
      { header: 'Credits', value: (r) => centsToDollars(r.credit_total_cents) },
      { header: 'Balance', value: (r) => centsToDollars(r.balance_cents) },
      { header: 'Currency', value: (r) => r.currency },
    ];
    const filename = `trial-balance-${dateStamp(a || t.as_of)}.csv`;
    exportRows(filename, t.rows, columns);
  }

  function toggleAccount(code: string): void {
    selectedAccount = selectedAccount === code ? null : code;
    selectedEntryId = null;
  }

  function refreshAll(): void {
    periodsTick += 1;
    tbTick += 1;
  }

  // --- Period row mutations ---

  let periodBusy = $state<Record<string, boolean>>({});
  let periodError = $state<Record<string, string | null>>({});

  async function requestReopening(p: Period): Promise<void> {
    periodBusy = { ...periodBusy, [p.id]: true };
    periodError = { ...periodError, [p.id]: null };
    try {
      const protocol = reopenProtocol[0];
      if (packetError || packetsLoading || reopenProtocol.length !== 1 || !protocol) throw new Error('The reopening protocol cannot be read uniquely');
      const id = await fileReopening(reopeningEnvelope(protocol, p, reopenReasons[p.id] ?? '', appToday()));
      filedRequests = { ...filedRequests, [p.id]: id };
      refreshAll();
    } catch (e) {
      periodError = { ...periodError, [p.id]: String(e) };
    } finally {
      periodBusy = { ...periodBusy, [p.id]: false };
    }
  }

  function shortChecksum(p: Period): string {
    return p.locked_checksum
      ? p.locked_checksum.replace('sha256:', '').slice(0, 12)
      : '';
  }

  function factSourceKind(sourceTable: string): EntityKind | null {
    switch (sourceTable) {
      case 'jobs':
        return 'job';
      case 'invoices':
        return 'invoice';
      default:
        return null;
    }
  }
</script>

<div class="trial-balance-tab finance-print-area">
  {#if linkedEntryId || linkedFactId}
    <div class="tb-linked-entry">
      <Section title="Journal entry">
        <div class="tb-controls">
          <button type="button" class="secondary" onclick={onCloseLinked}>Close</button>
        </div>
        {#if linkedEntryId}
          <EntryDetail entryId={linkedEntryId} {factSourceKind} />
        {:else if factEntry.kind === 'loading'}
          <p class="empty">Loading the entry for fact {linkedFactId}…</p>
        {:else if factEntry.kind === 'failed'}
          <p class="empty load-failed" role="alert">
            Couldn't load the entry for fact {linkedFactId} — {factEntry.error}
          </p>
        {:else if factEntry.kind === 'none'}
          <p class="empty">No journal entry for fact {linkedFactId}.</p>
        {:else}
          <EntryDetail entryId={factEntry.entryId} {factSourceKind} />
        {/if}
      </Section>
    </div>
  {/if}

  <Section title="Trial balance">
      <div class="tb-controls">
        <label class="tb-asof">
          As of
          <input
            type="date"
            bind:value={asOf}
            onchange={() => {
              selectedAccount = null;
              selectedEntryId = null;
            }}
          />
        </label>
        <button
          type="button"
          class="secondary"
          disabled={!tb}
          onclick={() => tb && exportCsv(tb, asOf)}
          title="Download the visible trial balance as a CSV"
        >
          Download CSV
        </button>
        <button
          type="button"
          class="secondary"
          disabled={!tb}
          onclick={printReport}
          title="Print / save as PDF via the browser's print dialog"
        >
          Print / PDF
        </button>
      </div>
      {#if tbLoading && !tb}
        <p class="empty">Loading trial balance…</p>
      {:else if !tb}
        <p class="empty load-failed" role="alert">Ledger unavailable. {tbFailure}</p>
      {:else}
        {@const visibleRows = tb.rows.filter((r) => r.debit_total_cents > 0 || r.credit_total_cents > 0)}
        <table class="tb-table">
          <thead>
            <tr>
              <th class="c">Code</th>
              <th>Name</th>
              <th class="c">Kind</th>
              <th class="r">Debits</th>
              <th class="r">Credits</th>
              <th class="r">Balance</th>
            </tr>
          </thead>
          <tbody>
            {#each visibleRows as r (r.account_code)}
              <tr
                class={selectedAccount === r.account_code ? 'tb-row selected' : 'tb-row'}
                role="button"
                tabindex="0"
                onclick={() => toggleAccount(r.account_code)}
                onkeydown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    toggleAccount(r.account_code);
                  }
                }}
              >
                <td class="c mono">{r.account_code}</td>
                <td>{r.account_name}</td>
                <td class="c">{r.kind}</td>
                <td class="r mono">
                  {r.debit_total_cents > 0 ? formatUsd(r.debit_total_cents) : ''}
                </td>
                <td class="r mono">
                  {r.credit_total_cents > 0 ? formatUsd(r.credit_total_cents) : ''}
                </td>
                <td class="r mono">{formatUsd(r.balance_cents)}</td>
              </tr>
            {/each}
          </tbody>
          <tfoot>
            <tr>
              <td colspan="3"><strong>Totals</strong></td>
              <td class="r mono"><strong>{formatUsd(tb.total_debits_cents)}</strong></td>
              <td class="r mono"><strong>{formatUsd(tb.total_credits_cents)}</strong></td>
              <td class="r">
                {#if tb.balanced}
                  <span class="tb-balanced">BALANCED</span>
                {:else}
                  <span class="tb-unbalanced">MISMATCH</span>
                {/if}
              </td>
            </tr>
          </tfoot>
        </table>
      {/if}
  </Section>

  {#if selectedAccount}
    {@const accountName = tb?.rows.find((r) => r.account_code === selectedAccount)?.account_name ?? ''}
    {#key selectedAccount}
      <AccountDrillDown
        accountCode={selectedAccount}
        {accountName}
        {selectedEntryId}
        onSelectEntry={(id) => (selectedEntryId = id)}
        {factSourceKind}
      />
    {/key}
  {/if}

  <Section title="Periods">
      <div class="tb-controls">
        <button type="button" class="secondary" onclick={refreshAll}>Refresh</button>
      </div>
      {#if periodsLoading}
        <p class="empty">Loading periods…</p>
      {:else if periodsView.kind === 'failed'}
        <p class="empty load-failed" role="alert">
          Couldn't load {periodsView.source} — {periodsView.error}
        </p>
      {:else if periodsView.kind === 'empty'}
        <p class="empty">No periods yet.</p>
      {:else}
        <table class="tb-periods">
          <thead>
            <tr>
              <th>Period</th>
              <th class="c">Status</th>
              <th class="r">Entries</th>
              <th class="r">Debits</th>
              <th class="r">Credits</th>
              <th>Locked by</th>
              <th>Checksum</th>
              <th>Period packets</th>
            </tr>
          </thead>
          <tbody>
            {#each periods as p (p.id)}
              <tr>
                <td class="mono">{p.starts_on}</td>
                <td class="c">
                  <span class={p.status === 'locked' ? 'pill pill-locked' : 'pill pill-open'}>
                    {p.status}
                  </span>
                </td>
                <td class="r mono">{p.entry_count}</td>
                <td class="r mono">{formatUsd(p.total_debits)}</td>
                <td class="r mono">{formatUsd(p.total_credits)}</td>
                <td>{p.locked_by ?? '—'}</td>
                <td class="mono small" title={p.locked_checksum ?? ''}>
                  {shortChecksum(p) || '—'}
                </td>
                <td class="r">
                  {#if packetsLoading}
                    <span>Loading period packets…</span>
                  {:else if packetError}
                    <div class="error small">Period packets could not be loaded: {packetError}</div>
                  {:else}
                    {#each packetRead.packets.filter(packet => packet.period === p.id) as packet (packet.id)}
                      <div><a href={`/jobs/${encodeURIComponent(packet.id)}`}>{packet.title}</a> — {packet.stage}</div>
                    {:else}
                      <span class="text-muted small">No period packet recorded</span>
                    {/each}
                    {#if p.kind === 'year'}
                      <div class="text-muted small">Fiscal-year close uses its own reviewed protocol. Year reopening is refused.</div>
                    {:else if p.status === 'locked' && offerRequest && !packetRead.packets.some(packet => packet.period === p.id && packet.action === 'reopen' && packet.open) && !filedRequests[p.id]}
                      {#if reopenProtocol.length === 1}
                        <label>Reason for reopening
                          <textarea value={reopenReasons[p.id] ?? ''} oninput={(event) => { reopenReasons = { ...reopenReasons, [p.id]: event.currentTarget.value }; }}></textarea>
                        </label>
                        <button type="button" disabled={periodBusy[p.id] || !(reopenReasons[p.id] ?? '').trim()} onclick={() => requestReopening(p)}>Request reopening</button>
                        <div class="text-muted small">This files a request for founder approval. The month stays locked.</div>
                      {:else}
                        <div class="text-muted small">A unique reviewed reopening protocol is not published.</div>
                      {/if}
                    {/if}
                    {#if filedRequests[p.id]}
                      <div><a href={`/jobs/${encodeURIComponent(filedRequests[p.id] ?? '')}`}>Reopening request</a> — awaiting review</div>
                    {/if}
                  {/if}
                  {#if periodError[p.id]}
                    <div class="error small">{periodError[p.id]}</div>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
  </Section>
</div>
