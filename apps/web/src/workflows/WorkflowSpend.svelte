<script lang="ts">
  import Section from '@boss/web-kit/ui/Section.svelte';

  type Bucket = Readonly<{
    key: string;
    runs: number;
    usd_micros: number | null;
    pricing_basis: 'metered' | 'split' | 'blended' | null;
    unpriced_runs: number;
    blended_runs: number;
  }>;

  type ProtocolSpend = Readonly<{
    workflow_kind: string;
    spend: Bucket;
    by_step: readonly Bucket[];
    no_step: Bucket;
  }>;

  type CostRead = Readonly<{
    since: string | null;
    workflow_kind: string | null;
    summary: { runs: number };
    protocols: { by_protocol: readonly ProtocolSpend[] };
  }>;

  type Reading =
    | { kind: 'loading' }
    | { kind: 'empty' }
    | { kind: 'unavailable'; message: string }
    | { kind: 'ready'; protocol: ProtocolSpend };

  let { workflowKind }: Readonly<{ workflowKind: string }> = $props();
  let reading = $state<Reading>({ kind: 'loading' });

  const sevenDays = 7 * 24 * 60 * 60 * 1000;
  const since = new Date(Math.floor(Date.now() / 1000) * 1000 - sevenDays).toISOString();
  const currency = new Intl.NumberFormat('en-US', {
    style: 'currency', currency: 'USD', maximumFractionDigits: 6,
  });
  const basisLabels = {
    metered: 'Metered',
    split: 'Input/output split',
    blended: 'Blended estimate',
  };

  async function readSpend(kind: string, signal: AbortSignal): Promise<void> {
    try {
      const query = new URLSearchParams({ workflow_kind: kind, since });
      const response = await fetch(`/api/agent-runs/cost?${query}`, { signal });
      if (response.status === 403) throw new Error('Operator or auditor access required (HTTP 403).');
      if (!response.ok) throw new Error(`HTTP ${response.status}.`);

      const result = (await response.json()) as CostRead;
      if (signal.aborted) return;

      // Older servers ignored workflow_kind. Require the answer's scope
      // before interpreting an empty bucket as a period without runs.
      const protocols = result?.protocols?.by_protocol;
      if (result?.workflow_kind !== kind ||
          Date.parse(result.since ?? '') !== Date.parse(since) ||
          !Array.isArray(protocols)) {
        throw new Error('The response did not confirm the requested workflow and period.');
      }
      if (protocols.length === 0 && result.summary?.runs === 0) {
        reading = { kind: 'empty' };
        return;
      }
      const protocol = protocols[0];
      if (protocols.length !== 1 || protocol?.workflow_kind !== kind ||
          !protocol.spend || !protocol.no_step || !Array.isArray(protocol.by_step)) {
        throw new Error('The response did not include the requested workflow breakdown.');
      }
      reading = { kind: 'ready', protocol };
    } catch (error) {
      if (!signal.aborted) {
        reading = {
          kind: 'unavailable',
          message: error instanceof Error ? error.message : String(error),
        };
      }
    }
  }

  $effect(() => {
    const controller = new AbortController();
    reading = { kind: 'loading' };
    void readSpend(workflowKind, controller.signal);
    return () => controller.abort();
  });
</script>

<Section title="Direct agent spend" wide>
  <p>
    Since <time datetime={since}>{since.slice(0, 19).replace('T', ' ')} UTC</time> · All workflow versions
  </p>

  {#if reading.kind === 'loading'}
    <p role="status">Loading spend…</p>
  {:else if reading.kind === 'unavailable'}
    <p class="load-failed" role="alert">Direct agent spend unavailable. {reading.message}</p>
  {:else if reading.kind === 'empty'}
    <p>No recorded runs in this period.</p>
  {:else}
    {@const protocol = reading.protocol}

    {#snippet row(label: string, bucket: Bucket)}
      <tr>
        <th scope="row">{label}</th>
        <td class="num">{bucket.runs.toLocaleString()}</td>
        {#if typeof bucket.usd_micros === 'number'}
          <td class="num">{currency.format(bucket.usd_micros / 1_000_000)}</td>
          <td>
            {bucket.pricing_basis ? basisLabels[bucket.pricing_basis] : 'Basis unavailable'}
            {#if bucket.pricing_basis === 'blended'}({bucket.blended_runs.toLocaleString()} blended){/if}
          </td>
        {:else}
          <td class="num">Unknown</td>
          <td>{bucket.unpriced_runs.toLocaleString()} unpriced</td>
        {/if}
      </tr>
    {/snippet}

    <table class="data-table data-table-striped">
      <thead>
        <tr>
          <th scope="col">Step</th>
          <th scope="col" class="num">Runs</th>
          <th scope="col" class="num">Spend (USD)</th>
          <th scope="col">Price coverage</th>
        </tr>
      </thead>
      <tbody>
        {@render row('Workflow total', protocol.spend)}
        {#each protocol.by_step as step (step.key)}
          {@render row(step.key, step)}
        {/each}
        {#if protocol.no_step.runs > 0}
          {@render row('Step unrecorded', protocol.no_step)}
        {/if}
      </tbody>
    </table>
  {/if}
</Section>
