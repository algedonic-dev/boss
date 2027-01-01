<script lang="ts">
  // The release of a held car, on the review step that holds it (backlog
  // d13c6642; David, 2026-12-17: a person releases a car at the station
  // that holds it). It judges nothing: what the release rests on, and
  // whether it would be granted, is the server's own decision for this
  // viewer, and the control calls the one release door the held-cars table
  // calls (`postRelease`). When the door would refuse, its words are shown.
  import { session } from '@boss/web-kit/session/session.svelte';
  import {
    RELEASE_ROLE,
    fetchYardStatus,
    postCloseTwin,
    postRelease,
    shortSha,
    type HeldCar,
  } from '../it/yard/yard-status';
  import { carStanding } from './heldCar';

  type Props = Readonly<{
    step: Readonly<{
      status: string;
      assignee_id: string | null;
      metadata: Readonly<Record<string, unknown>>;
    }>;
    jobId: string;
    /** Is this step its packet's car review (`carReviewStepId`)? */
    carReview: boolean;
    onUpdate: () => void;
  }>;
  let { step, jobId, carReview, onUpdate }: Props = $props();

  type Read =
    | Readonly<{ kind: 'loading' }>
    | Readonly<{ kind: 'failed'; error: string }>
    | Readonly<{ kind: 'ready'; car: HeldCar | null }>;

  const standing = $derived(carStanding(step, carReview));
  const held = $derived(standing?.kind === 'held');
  // What a release rests on moves with the step: its hold, its holder and
  // the run it names. A key, so an unrelated re-read asks nothing.
  const asked = $derived(
    JSON.stringify([jobId, held, step.status, step.assignee_id, step.metadata['agent_run'], step.metadata['hold']]),
  );
  let read = $state<Read>({ kind: 'loading' });
  let confirming = $state(false);
  let releasing = $state(false);
  let refused = $state<string | null>(null);
  /** Asks again after a refusal, without re-reading the step: the page
   *  draws the step afresh on that, and the refusal would go with it. */
  let again = $state(0);
  const privileged = $derived(
    session.value.kind === 'ready' && session.value.user.role === RELEASE_ROLE,
  );

  $effect(() => {
    void asked;
    void again;
    confirming = false;
    if (!held) return;
    let stale = false;
    read = { kind: 'loading' };
    void fetchYardStatus().then((got) => {
      if (stale) return;
      read =
        got.kind === 'ready'
          ? { kind: 'ready', car: got.data.held_cars.find((h) => h.id === jobId) ?? null }
          : { kind: 'failed', error: got.kind === 'failed' ? got.error : 'not read yet' };
    });
    return () => {
      stale = true;
    };
  });

  /** Release the car, or close it when its work already landed. */
  async function act(car: HeldCar): Promise<void> {
    releasing = true;
    refused = null;
    const answer = await (car.landed_in ? postCloseTwin(car) : postRelease(car));
    releasing = false;
    confirming = false;
    if (answer.ok) {
      onUpdate();
    } else {
      refused = `The car was not ${car.landed_in ? 'closed' : 'released'}: ${answer.text}`;
      again += 1;
    }
  }
</script>

{#if standing?.kind === 'released'}
  <section class="held-car" data-testid="held-car">
    <p>
      <strong>This car is released</strong>{standing.by ? ` by ${standing.by}` : ''}{standing.review
        ? `, on review ${shortSha(standing.review)}`
        : ''}. Nothing on this step holds it: it can board.
    </p>
  </section>
{:else if standing?.kind === 'held'}
  <section class="held-car" data-testid="held-car">
    <p><strong>This car is held and cannot board.</strong> {standing.reason}</p>
    {#if read.kind === 'loading'}
      <p class="small">Reading what its release rests on…</p>
    {:else if read.kind === 'failed'}
      <p class="load-failed" role="alert">What its release rests on could not be read: {read.error}</p>
    {:else if read.car?.landed_in}
      {@const car = read.car}
      {@const into = read.car.landed_in}
      <p>
        Its work is already live: it landed inside car
        <a href={`/ux/jobs/${encodeURIComponent(into.carrier)}`}><code>{shortSha(into.carrier)}</code></a>. Close it; a release
        would send an empty change to a train.
      </p>
      {#if into.refusal}
        <p class="small">You cannot close it: {into.refusal}</p>
      {:else if confirming}
        <p>Close this car as landed inside car <code>{shortSha(into.carrier)}</code>?</p>
        <button class="btn btn-primary" disabled={releasing} onclick={() => void act(car)}>
          {releasing ? 'Closing…' : 'Confirm close'}
        </button>
        <button class="btn" disabled={releasing} onclick={() => (confirming = false)}>Cancel</button>
      {:else}
        <button class="btn btn-primary" onclick={() => (confirming = true)}>Close the car</button>
      {/if}
    {:else if !read.car?.release}
      <p class="small">No release decision is stated for this car.</p>
    {:else}
      {@const car = read.car}
      {@const d = read.car.release}
      {@const name = car.branch ?? car.id}
      {#if d.review}
        <p class="small">
          Review <code title={d.review}>{shortSha(d.review)}</code>:
          {d.verdict ? d.verdict.toUpperCase() : 'no verdict yet'}{d.reviewed_sha ? ` at ${shortSha(d.reviewed_sha)}` : ''}
        </p>
      {/if}
      {#if !d.releasable}
        <p class="small">The car cannot be released now: {d.refusal ?? 'no reason stated'}</p>
      {:else if !privileged}
        <p class="small">Its release is ready, for a {RELEASE_ROLE}.</p>
      {:else if confirming}
        <p>Release car <code>{name}</code> on review <code>{shortSha(d.review)}</code>? It then boards.</p>
        <button class="btn btn-primary" disabled={releasing} onclick={() => void act(car)}>
          {releasing ? 'Releasing…' : 'Confirm release'}
        </button>
        <button class="btn" disabled={releasing} onclick={() => (confirming = false)}>Cancel</button>
      {:else}
        <button class="btn btn-primary" onclick={() => (confirming = true)}>Release the car</button>
      {/if}
    {/if}
    {#if refused}<p class="step-write-error" role="alert">{refused}</p>{/if}
  </section>
{/if}

<style>
  .held-car {
    border: 1px solid var(--border);
    border-left: 3px solid var(--accent);
    border-radius: 6px;
    padding: 10px 12px;
    margin-bottom: 12px;
  }
  .held-car p { margin: 0 0 6px; overflow-wrap: anywhere; }
</style>
