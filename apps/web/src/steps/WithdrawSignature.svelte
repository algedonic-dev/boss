<script lang="ts">
  import { session } from '@boss/web-kit/session/session.svelte';
  import { withdrawStepSignature } from '@boss/web-kit/step-doors';
  import type { StepRefusals } from './refusals.svelte';
  import { rolesToWithdraw, type SignatureWithdrawalStep } from './signatureWithdrawal';

  let { step, jobId, onUpdate, refusals, disabled } = $props<{
    step: SignatureWithdrawalStep & { id: string };
    jobId: string;
    onUpdate: () => void;
    refusals: StepRefusals;
    disabled: boolean;
  }>();
  let withdrawing = $state(false);
  const roles = $derived(rolesToWithdraw(
    step,
    session.value.kind === 'ready' ? session.value.user.id : null,
  ));

  async function withdraw(role: string): Promise<void> {
    const id = step.id;
    const told = refusals;
    withdrawing = true;
    told.set(id, null);
    try {
      const result = await withdrawStepSignature(jobId, id, role);
      if (result.kind === 'failed') {
        told.set(id, result.error);
        return;
      }
      await onUpdate();
    } finally {
      withdrawing = false;
    }
  }
</script>

{#each roles as role (role)}
  <button class="btn" type="button" disabled={disabled || withdrawing} onclick={() => withdraw(role)}>
    Withdraw my signature{roles.length > 1 ? ` (${role})` : ''}
  </button>
{/each}
