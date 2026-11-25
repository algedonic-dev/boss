<script lang="ts">
  import { onMount } from 'svelte';
  import { elevateSession } from '../steps/presence';

  type Handoff = Readonly<{ display_name: string; username: string; employee_id: string; access_tier: 'user' | 'operator'; operator_transfer_ready: boolean }>;
  let handoff = $state<Handoff | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function load(): Promise<void> {
    handoff = null;
    try {
      const response = await fetch('/api/auth/native/info', { credentials: 'same-origin', cache: 'no-store' });
      if (!response.ok) throw new Error('handoff unavailable');
      const value: unknown = await response.json();
      if (typeof value !== 'object' || value === null) throw new Error('handoff unread');
      const v = value as Record<string, unknown>;
      if (typeof v.display_name !== 'string' || v.display_name.trim() === '' ||
          typeof v.username !== 'string' || v.username.trim() === '' ||
          typeof v.employee_id !== 'string' || v.employee_id.trim() === '' ||
          (v.access_tier !== 'user' && v.access_tier !== 'operator') ||
          typeof v.operator_transfer_ready !== 'boolean') throw new Error('handoff unread');
      handoff = { display_name: v.display_name, username: v.username, employee_id: v.employee_id,
        access_tier: v.access_tier, operator_transfer_ready: v.operator_transfer_ready };
      error = null;
    } catch {
      error = 'This sign-in handoff is unavailable. Restart sign-in from the native app.';
    }
  }
  onMount(() => { void load(); });

  async function elevate(): Promise<void> {
    busy = true;
    error = null;
    try {
      await elevateSession();
      await load();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : 'The passkey assertion could not be completed. Try again.';
    } finally {
      busy = false;
    }
  }
</script>

<main class="handoff">
  <p>BOSS · Native sign-in</p>
  {#if handoff}
    <h1>Continue to {handoff.display_name}</h1>
    <p>Signed in as {handoff.username} ({handoff.employee_id}), with {handoff.access_tier} access.</p>
    <p>This app will act as you until this browser session expires, for at most 24 hours.</p>
    <p>Operator access requires a passkey assertion during this sign-in.</p>
    <button type="button" disabled={busy} onclick={() => { void elevate(); }}>Elevate with passkey</button>
    <form method="POST" action="/api/auth/native/complete">
      <button type="submit" disabled={busy || !handoff.operator_transfer_ready}>Continue to {handoff.display_name}</button>
    </form>
  {:else if !error}
    <p role="status">Reading sign-in handoff…</p>
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</main>

<style>
  .handoff { max-width: 36rem; margin: 10vh auto; padding: 2rem; }
  form { margin-top: 1rem; }
</style>
