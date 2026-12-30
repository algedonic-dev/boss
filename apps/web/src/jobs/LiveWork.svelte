<script lang="ts">
  // What the agent working on this packet is saying, as it says it
  // (feedback a4e440f3, design 5763e2ca). Read only: nothing here reaches
  // the agent. What the events mean is live-work.ts's.
  import Section from '@boss/web-kit/ui/Section.svelte';
  import { OPENING, heard, interrupted, standing, type Work } from './live-work';

  type Props = Readonly<{ run: string }>;
  let { run }: Props = $props();

  let work = $state.raw<Work>(OPENING);
  let list = $state<HTMLOListElement | null>(null);
  // Follows the newest line until the reader scrolls up to an older one.
  let following = true;

  $effect(() => {
    work = OPENING;
    following = true;
    const es = new EventSource(`/api/agent-runs/${encodeURIComponent(run)}/stream`);
    const hear = (event: MessageEvent<string>) => {
      let data: unknown = null;
      try {
        data = JSON.parse(event.data);
      } catch {
        // An event with no readable body still says what its name says.
      }
      work = heard(work, event.type, data);
      // Closed here, or the browser opens it again and is sent it all.
      if (work.state === 'ended' || work.state === 'gone') es.close();
    };
    for (const name of ['open', 'line', 'missing', 'unavailable', 'available', 'ended', 'gone']) {
      // The browser's own `open` carries no data; the server's does.
      es.addEventListener(name, (event) => {
        if (event instanceof MessageEvent) hear(event);
      });
    }
    es.addEventListener('error', () => {
      work = interrupted(work, es.readyState === EventSource.CLOSED);
    });
    return () => es.close();
  });

  $effect(() => {
    if (work.lines.length > 0 && following && list) list.scrollTop = list.scrollHeight;
  });

  function scrolled(): void {
    if (list) following = list.scrollHeight - list.scrollTop - list.clientHeight < 24;
  }

  const clock = (at: string) => new Date(at).toLocaleTimeString();
</script>

<Section title="Live work" wide>
  <p class="lw-standing" role="status" data-state={work.state}>{standing(work)}</p>
  {#if work.cut}<p class="lw-standing">Earlier lines are not shown.</p>{/if}
  {#if work.lines.length > 0}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <ol class="lw-lines" bind:this={list} onscroll={scrolled} tabindex="0" aria-label="What the agent is doing">
      {#each work.lines as said (said.seq)}
        <li class="lw-line lw-{said.kind}">
          <time datetime={said.at}>{clock(said.at)}</time>
          <span>{said.line}</span>
        </li>
      {/each}
    </ol>
  {/if}
</Section>

<style>
  .lw-standing { margin: 0 0 8px; font-size: 13px; color: var(--text-dim); }
  .lw-standing[data-state='reconnecting'],
  .lw-standing[data-state='unavailable'],
  .lw-standing[data-state='closed'] { color: var(--warn); }
  .lw-lines { margin: 0; padding: 0; list-style: none; max-height: 20rem; overflow-y: auto; font-size: 13px; }
  .lw-line { display: grid; grid-template-columns: max-content 1fr; gap: 12px; padding: 3px 0; line-height: 1.45; }
  .lw-line time { color: var(--text-dim); font-size: 12px; font-variant-numeric: tabular-nums; }
  .lw-line span { min-width: 0; overflow-wrap: anywhere; }
  .lw-tool span { color: var(--text-dim); }
</style>
