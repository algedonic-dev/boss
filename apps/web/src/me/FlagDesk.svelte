<script lang="ts">
  // The flags that reach this person's desk, each with its age, and the
  // person's answer (design 59728673 D5-D7, backlog 274148b2 ask 4).
  // The rules live in flagDesk.ts; this file only lays them out.
  //
  // Its own read, deliberately not folded into fetchMyDay: a flag has no
  // step (D5), and a desk the server cannot compute must say so here
  // without blanking the step queues beside it.
  import Section from '@boss/web-kit/ui/Section.svelte';
  import { safeLinkHref } from '@boss/web-kit/links';
  import { jobHref } from '../it/tree/station-tree';
  import {
    answerBody,
    answerFlag,
    fetchFlagDesk,
    flagAge,
    outcomeText,
    unreadableText,
    type AnswerKind,
    type AnswerResult,
    type DeskRow,
    type FlagDeskState,
    type FlagStanding,
  } from './flagDesk';

  let { personId }: { personId: string } = $props();

  let desk = $state<FlagDeskState>({ kind: 'loading' });
  // The words a person is writing for a choice or a reply, per flag.
  let words = $state<Record<string, string>>({});
  // Why a press sent nothing, per flag.
  let hints = $state<Record<string, string>>({});
  // What the last answer sent on each flag came to. Held apart from the
  // rows because the re-read after an answer removes its row, and the
  // receipt must outlive it (23349af5).
  type Sent = Readonly<{ row: DeskRow; outcome: AnswerResult; after: number }>;
  let sent = $state<Record<string, Sent>>({});
  // Every flag whose POST is in flight, not only the latest.
  let sending = $state<Record<string, true>>({});

  // Same landing guard as My Day's other reads: a slower older answer,
  // or one for a person who has since switched, never lands.
  let seq = 0;
  // The read the desk on screen came from, and why a later one failed.
  let landed = $state(0);
  let rereadFailed = $state<string | null>(null);
  async function load(): Promise<void> {
    const mine = ++seq;
    const who = personId;
    const next = await fetchFlagDesk(who);
    if (mine !== seq || who !== personId) return;
    if (next.kind !== 'ready' && desk.kind === 'ready') {
      // Keep the last good rows: the boxes may hold words not sent yet.
      rereadFailed = next.kind === 'error' ? next.reason : 'the desk read did not answer';
      return;
    }
    desk = next;
    landed = mine;
    rereadFailed = null;
  }

  $effect(() => {
    if (!personId) return;
    desk = { kind: 'loading' };
    words = {};
    hints = {};
    sent = {};
    sending = {};
    rereadFailed = null;
    load();
    return () => {
      seq++;
    };
  });

  const key = (row: DeskRow) => `${row.jobId}/${row.flag.id}`;

  const without = <T,>(all: Record<string, T>, k: string): Record<string, T> =>
    Object.fromEntries(Object.entries(all).filter(([other]) => other !== k));

  const onDesk = $derived(new Set(desk.kind === 'ready' ? desk.rows.map(key) : []));
  // Answers whose row has left the desk, newest first.
  const receipts = $derived(
    Object.entries(sent)
      .filter(([k]) => !onDesk.has(k))
      .reverse(),
  );

  function standing(k: string, s: Sent): FlagStanding {
    if (desk.kind !== 'ready' || landed <= s.after) return 'unread';
    if (onDesk.has(k)) return 'open';
    return desk.unreadableJobs.includes(s.row.jobId) ? 'unread' : 'left';
  }

  // No press while an answer is in flight, after one is recorded, or
  // while a lost reply waits for the desk to be read again.
  function busy(k: string): boolean {
    if (sending[k]) return true;
    const s = sent[k];
    if (!s) return false;
    return s.outcome.kind === 'answered' || (s.outcome.kind === 'unknown' && standing(k, s) === 'unread');
  }

  async function answer(row: DeskRow, kind: AnswerKind) {
    const k = key(row);
    const who = personId;
    const body = answerBody(kind, words[k] ?? '');
    if (!body.ok) {
      hints = { ...hints, [k]: body.reason };
      return;
    }
    hints = without(hints, k);
    sent = without(sent, k);
    sending = { ...sending, [k]: true };
    const outcome = await answerFlag(row.jobId, row.flag.id, body.body);
    if (who !== personId) return;
    sending = without(sending, k);
    sent = { ...sent, [k]: { row, outcome, after: seq } };
    // A 409 means the desk on screen is behind the job, so it is read
    // again too. Any other refusal changed nothing there.
    if (outcome.kind !== 'refused' || outcome.status === 409) await load();
  }
</script>

<Section title="Flagged for your decision" wide>
  <div class="flag-receipts" role="status">
    {#each receipts as [k, s] (k)}
      <p class="flag-note">
        <a class="flag-job" href={safeLinkHref(jobHref(s.row.jobId))}>{s.row.jobTitle}</a>
        {outcomeText(s.outcome, standing(k, s))}
      </p>
    {/each}
  </div>
  {#if desk.kind === 'loading'}
    <div class="myday-loading">Loading the flags that reach you…</div>
  {:else if desk.kind === 'unavailable'}
    <div class="myday-empty">The flag desk hasn't reached this deployment yet.</div>
  {:else if desk.kind === 'error'}
    <div class="flag-alert load-failed" role="alert">
      Couldn't read the flags that reach you ({desk.reason}). Whether any wait on
      you is unknown, not none.
    </div>
  {:else}
    {#if rereadFailed !== null}
      <div class="flag-alert load-failed" role="alert">
        Couldn't read your flags again ({rereadFailed}). These are from the last good read.
        <button type="button" class="flag-btn" onclick={() => load()}>Try again</button>
      </div>
    {/if}
    {#if desk.unreadableJobs.length > 0}
      <div class="flag-alert load-failed" role="alert">{unreadableText(desk.unreadableJobs, desk.rows.length)}</div>
    {/if}
    {#if desk.rows.length > 0}
      <div class="flag-list">
        {#each desk.rows as row (key(row))}
          {@const k = key(row)}
          <article class="flag-row" aria-label={row.flag.question}>
            <header class="flag-head">
              <a class="flag-job" href={safeLinkHref(jobHref(row.jobId))}>{row.jobTitle}</a>
              <span class="flag-age" title={row.flag.at ? `Flagged ${row.flag.at}` : 'No readable stamp'}
                >open {flagAge(row.ageSeconds)}</span
              >
            </header>
            <p class="flag-question">{row.flag.question}</p>
            <p class="flag-proposal"><span class="flag-label">Proposed</span> {row.flag.proposal}</p>
            <details class="flag-context">
              <summary>Context</summary>
              <div class="flag-context-text">{row.flag.contextMd}</div>
            </details>
            <p class="flag-meta">
              Flagged by {row.flag.flaggedBy ?? 'an unrecorded actor'}{row.flag.why ? ` — ${row.flag.why}` : ''}
              · reached you by {row.routedBy === 'seat' ? 'your seat' : row.routedBy === 'fallback' ? 'the root role (no one is seated on its line)' : 'an unnamed route'}
            </p>
            <textarea
              class="flag-words"
              rows="2"
              placeholder="To choose another or reply, write it here"
              readonly={busy(k)}
              bind:value={words[k]}
            ></textarea>
            <div class="flag-actions">
              <button type="button" class="flag-btn" disabled={busy(k)} onclick={() => answer(row, 'approve')}
                >Approve the proposal</button
              >
              <button type="button" class="flag-btn" disabled={busy(k)} onclick={() => answer(row, 'choose')}
                >Choose this instead</button
              >
              <button type="button" class="flag-btn" disabled={busy(k)} onclick={() => answer(row, 'reply')}
                >Reply</button
              >
            </div>
            {#if hints[k]}
              <div class="flag-note" role="status">{hints[k]}</div>
            {/if}
            {#if sent[k]}
              <div class="flag-note" role="status">{outcomeText(sent[k].outcome, standing(k, sent[k]))}</div>
            {/if}
          </article>
        {/each}
      </div>
    {:else if desk.unreadableJobs.length === 0 && rereadFailed === null}
      <div class="myday-empty">No job has flagged a decision for you.</div>
    {/if}
  {/if}
</Section>

<style>
  /* A flag names files and ids, and one long path must wrap inside the
     page at phone width, wherever on the desk it is said (33a6d535). */
  .flag-alert,
  .flag-list,
  .flag-receipts {
    overflow-wrap: anywhere;
  }
  .flag-alert {
    margin-bottom: 8px;
  }
  .flag-list {
    display: grid;
    gap: 12px;
  }
  .flag-row {
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 10px 12px;
    display: grid;
    gap: 6px;
  }
  .flag-head {
    display: flex;
    justify-content: space-between;
    gap: 8px;
    align-items: baseline;
  }
  .flag-job {
    font-weight: 600;
    color: inherit;
  }
  /* The age, in the verdict rows' mono label treatment. Drawn still:
     an age is a reading, not motion. */
  .flag-age {
    font-family: var(--font-mono);
    font-size: 10px;
    letter-spacing: var(--ls-label);
    text-transform: uppercase;
    white-space: nowrap;
    color: var(--static);
  }
  .flag-question {
    margin: 0;
    font-size: 14px;
  }
  .flag-proposal,
  .flag-meta {
    margin: 0;
    font-size: 13px;
  }
  .flag-meta {
    color: var(--text-dim);
    font-size: 12px;
  }
  .flag-label {
    font-family: var(--font-mono);
    font-size: 10px;
    letter-spacing: var(--ls-label);
    text-transform: uppercase;
    color: var(--static);
  }
  /* The context is prose the flagger wrote; shown as its words, kept
     unrendered so no markup in it reaches the page as markup. */
  .flag-context-text {
    white-space: pre-wrap;
    font-size: 13px;
    margin-top: 4px;
  }
  .flag-words {
    width: 100%;
    font: inherit;
    font-size: 13px;
  }
  .flag-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .flag-btn {
    font-size: 11px;
    font-weight: 600;
    padding: 2px 10px;
    border: 1px solid var(--accent);
    color: var(--accent);
    background: transparent;
    border-radius: 4px;
    cursor: pointer;
  }
  .flag-btn:hover:not(:disabled) {
    background: var(--accent);
    color: var(--on-band);
  }
  .flag-note {
    margin: 0;
    font-size: 12px;
  }
  .flag-receipts {
    display: grid;
    gap: 4px;
  }
  .flag-receipts:not(:empty) {
    margin-bottom: 8px;
  }
</style>
