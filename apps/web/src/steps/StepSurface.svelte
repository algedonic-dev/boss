<script lang="ts">
  // Step dispatcher — mounts the surface the StepType REGISTRY names
  // for this step's kind (docs/architecture-decisions.md §Step UX &
  // frontend). The kind → surface mapping is
  // registry data served by /api/jobs/step-types; this file holds the
  // surface-id → component table for the platform-shipped surfaces.
  // Precedence: tenant StepPlugin (if one is registered for the kind)
  // → platform surface named by the registry → GenericSurface (the
  // universal fields/notes card — also the loading/unknown fallback).
  //
  // There is deliberately no kind match here — the
  // no-step-kind-match lint fails the build if one returns.

  import type { Component } from 'svelte';
  import GenericSurface from './GenericSurface.svelte';
  import DecisionContext from './DecisionContext.svelte';
  import StepProcedure from './StepProcedure.svelte';
  import StepCorrections from './StepCorrections.svelte';
  import HeldCarRelease from './HeldCarRelease.svelte';
  import ApprovalSurface from './ApprovalSurface.svelte';
  import RepairSurface from './RepairSurface.svelte';
  import InspectionSurface from './InspectionSurface.svelte';
  import BillingSurface from './BillingSurface.svelte';
  import IntakeSurface from './IntakeSurface.svelte';
  import ShipmentSurface from './ShipmentSurface.svelte';
  import SchedulingSurface from './SchedulingSurface.svelte';
  import ProductionConsumeSurface from './ProductionConsumeSurface.svelte';
  import HandoffSurface from './HandoffSurface.svelte';
  import ReceivingSurface from './ReceivingSurface.svelte';
  import ProcurementSurface from './ProcurementSurface.svelte';
  import StepPluginMount from './StepPluginMount.svelte';
  import { stepRefusals, type StepRefusals } from './refusals.svelte';
  import { probeActivePlugin } from './pluginHost';
  import {
    loadStepTypeRegistry,
    stepTypeRegistry,
    surfaceOf,
  } from './surfaceRegistry.svelte';
  import { session } from '@boss/web-kit/session/session.svelte';
  import WriteGate from '@boss/web-kit/ui/WriteGate.svelte';
  import FileAttachments from '../content/FileAttachments.svelte';
  import { isTerminal, type StepStatus } from '../jobs/types';
  import { failedVerb, failedVerbPhrase } from './failedVerb';
  import { href, navigate } from '../router';
  import { safeLinkHref } from '@boss/web-kit/links';

  type StepData = {
    id: string;
    kind: string;
    title: string;
    spec_slug?: string;
    status: StepStatus;
    assignee_id: string | null;
    sort_order: number;
    sign_offs_required?: string[];
    sign_offs?: {
      authority_id: string;
      role: string;
      stamped_at: string;
      shape_hash: string;
    }[];
    metadata: Record<string, unknown>;
    notes: string | null;
    /** The job's corrections that target this step, attached by the
     *  job GET (design 4105b020); absent when there are none. */
    corrections?: unknown;
  };

  type Props = {
    step: StepData;
    jobId: string;
    onUpdate: () => void;
    /// Is this step its packet's car review? The host reads it off the
    /// packet with `carReviewStepId` (heldCar.ts): slug first, then title,
    /// as the server does (backlog d13c6642, review b10a6b8c F2).
    carReview: boolean;
  };
  let { step, jobId, onUpdate, carReview }: Props = $props();

  // Held here, above every surface: this instance outlives a rail switch,
  // which reuses or destroys the surface under it (refusals.svelte.ts).
  const refusals = stepRefusals();

  // Async-resolved: does the boss-jobs step-plugin registry have
  // an active row for this kind? Until the fetch returns we
  // render GenericSurface; if a plugin IS registered, we swap to
  // StepPluginMount once the result lands. A FAILED probe is its
  // own state — it renders the degraded-registry notice below, it
  // is not silently "no plugin".
  let pluginAvailable = $state<boolean | null>(null);
  let pluginProbeFailed = $state(false);
  // Bumped by the Retry affordance so the probe effect re-runs.
  let retryNonce = $state(0);
  // The probe depends on the KIND, never the step object (backlog
  // fec57f5f). It read `step.kind` inside the effect, which made the
  // whole `step` prop a dependency; JobDetailPage replaces the packet
  // on every SSE frame and every fallback poll, so each reload reset
  // this to null, the `{#if}` below unmounted the plugin, and the
  // review-design box lost the answer David was typing. A $derived
  // primitive only notifies when its VALUE changes, so a same-kind
  // reload never re-runs the probe and never unmounts a mounted
  // plugin. Which step and which status the plugin shows is
  // StepPluginMount's to judge, by id and status.
  let kind = $derived(step.kind);
  $effect(() => {
    void retryNonce;
    const k = kind;
    pluginAvailable = null;
    let cancelled = false;
    probeActivePlugin(k).then((probe) => {
      if (cancelled) return;
      if (probe.kind === 'failed') {
        pluginProbeFailed = true;
        pluginAvailable = false;
      } else {
        pluginProbeFailed = false;
        pluginAvailable = probe.active;
      }
    });
    return () => {
      cancelled = true;
    };
  });

  // The one-fetch downgrade (packet cc9d7fc6): when either registry
  // read failed, every step silently rendered the generic fallback
  // for the rest of the session. The fallback stays (degraded but
  // usable) — the failure just becomes visible and retryable.
  let registryDegraded = $derived(
    stepTypeRegistry.value.kind === 'error' || pluginProbeFailed,
  );

  function retryRegistries(): void {
    if (stepTypeRegistry.value.kind === 'error') {
      void loadStepTypeRegistry();
    }
    retryNonce += 1;
  }

  let user = $derived(
    session.value.kind === 'ready'
      ? { id: session.value.user.id, role: session.value.user.role }
      : undefined,
  );

  // The surface-id → component table the file header promises. Keyed
  // by the SURFACE id the registry names for a kind (never the kind),
  // and absent for 'generic' — the fallback is not a row, it is what
  // renders when there is none. This was an eleven-arm if/else chain;
  // it became a table when the generic fallback started taking the
  // decision-context panel as children (feedback 26ae4d44), which
  // needed one place that says "platform surface or not".
  type SurfaceProps = {
    step: StepData;
    jobId: string;
    onUpdate: () => void;
    refusals: StepRefusals;
  };
  const PLATFORM_SURFACES: Readonly<Record<string, Component<SurfaceProps>>> = {
    approval: ApprovalSurface,
    repair: RepairSurface,
    inspection: InspectionSurface,
    billing: BillingSurface,
    intake: IntakeSurface,
    shipment: ShipmentSurface,
    scheduling: SchedulingSurface,
    'production-consume': ProductionConsumeSurface,
    handoff: HandoffSurface,
    receiving: ReceivingSurface,
    procurement: ProcurementSurface,
  };
  let Platform = $derived(PLATFORM_SURFACES[surfaceOf(step.kind)] ?? null);

  // The verb this step waited on FAILED and the step is still open
  // (backlog 074e1287): the dispatcher's note is on the metadata, the
  // alert it filed is a packet, and until now neither reached the
  // surface — publish 254177e2's open-pr read as any ready step for
  // hours. A terminal step's note is history and stays in its
  // metadata; an OPEN one is trouble and is drawn as such.
  let failure = $derived(isTerminal(step.status) ? null : failedVerb(step.metadata));
  const packetLink = (id: string) => href(`/jobs/${id}`);
</script>

<!-- Every step surface — platform, generic fallback, and mounted
     plugins alike — stands behind the readonly gate. This dispatcher
     is the shared write path for step work (JobDetailPage,
     StepFocusPage, DecideModal all mount it), so gating HERE is the
     one edit instead of one per surface. -->
<WriteGate>
{#if failure}
  <!-- Same voice as a failed registry read: the record's own words,
       in the error colour, with the packets to open. The line is the
       verb's, verbatim — a troubled packet must look troubled
       (CLAUDE.md §Diagnosis), and no paraphrase beats the receipt. -->
  <p class="load-failed" role="alert" data-testid="step-failed-verb">
    {failedVerbPhrase(failure)}
    {#if failure.alert}
      {@const alert = failure.alert}
      · alert
      <a
        href={safeLinkHref(packetLink(alert))}
        onclick={(e) => {
          e.preventDefault();
          navigate(packetLink(alert));
        }}>{alert.slice(0, 8)}</a
      >
    {/if}
    {#if failure.source}
      {@const request = failure.source}
      · request
      <a
        href={safeLinkHref(packetLink(request))}
        onclick={(e) => {
          e.preventDefault();
          navigate(packetLink(request));
        }}>{request.slice(0, 8)}</a
      >
    {/if}
  </p>
{/if}
<!-- The step's authored instructions, above BOTH sides of the plugin
     fork (backlog 3c640ac3). The decision panel below is exempt for
     plugin-backed steps because a mounted plugin is its own
     presentation of the case — but none of the thirteen bundles under
     infra/step-plugins reads `procedure` at all, so exempting them here
     would leave a plugin-backed step as blind to its own instructions
     as the generic surface was. A procedure is what the protocol says
     about doing the work; it is not a presentation choice. -->
<StepProcedure {step} />
<!-- The step's corrections, above both sides of the fork for the same
     reason as the procedure (design 4105b020): a reader of a step is
     handed what corrects it, whichever surface draws the step — a
     plugin that never reads `corrections` still sits under the marker. -->
<StepCorrections {step} />
<HeldCarRelease {step} {jobId} {carReview} {onUpdate} />
{#if pluginAvailable === true}
  <!-- Plugin-backed steps can also take the whole viewport. Reading
       tasks (a design review is a document plus decisions) compete
       badly with the job chrome and step list around this panel. -->
  <div class="step-surface-expand">
    <a class="step-surface-expand-link" href={`/ux/jobs/${jobId}/steps/${step.id}`}>
      Open full page ↗
    </a>
  </div>
  <StepPluginMount
    {kind}
    {step}
    {jobId}
    {onUpdate}
    currentUser={user}
    {refusals}
  />
{:else}
  {#if registryDegraded}
    <div class="step-registry-error load-failed" role="alert">
      <span>
        Couldn't load the step-surface registry — showing the generic
        surface for now.
      </span>
      <button class="btn" onclick={retryRegistries}>Retry</button>
    </div>
  {/if}
  <!-- Non-plugin surfaces get the packet's case rendered above the
       action (19db52de: "there is just a sign and complete button,
       which doesn't seem like much of a choice"). A mounted plugin is
       its own presentation, so the panel lives on this side of the
       fork — once, for every platform surface and the generic
       fallback alike. The generic surface takes it as children so it
       lands INSIDE the card, under the step's title and above its
       form: title, case, answer, in that order (feedback 26ae4d44). -->
  {#snippet theCase()}
    <DecisionContext {step} {jobId} />
  {/snippet}
  {#if Platform}
    {@render theCase()}
    <Platform {step} {jobId} {onUpdate} {refusals} />
  {:else}
    <!-- One instance per STEP (backlog 59b3de0b): reused across a rail
         switch, it sent step A's unsaved edits to step B — a key B does
         not declare among them, which nothing on B showed — and a save of
         A's still in flight rewrote what B's boxes were measured against.
         The key is the id, so a re-read of the same step keeps its edits. -->
    {#key step.id}
      <GenericSurface {step} {jobId} {onUpdate} {refusals} {carReview}>{@render theCase()}</GenericSurface>
    {/key}
  {/if}
{/if}

<!--
  Attachments slot — same component every step kind gets, regardless
  of which surface above rendered. Files are a column on every
  primitive, not a per-kind affordance (docs/architecture-decisions.md
  §Content, files, knowledge).
  Lives below the dispatched surface so it doesn't compete with the
  step's primary controls; collapsed empty when there are no files.
-->
<div class="step-attachments">
  <FileAttachments targetKind="step" targetId={step.id} />
</div>
</WriteGate>

<style>
  .step-surface-expand { display: flex; justify-content: flex-end; }
  .step-surface-expand-link {
    font-size: 12px;
    color: var(--text-dim);
    text-decoration: none;
    padding: 2px 6px;
    border-radius: 4px;
  }
  .step-surface-expand-link:hover {
    background: var(--bg);
    color: var(--text);
  }
  .step-attachments {
    margin-top: 12px;
    padding: 8px 12px;
    border-top: 1px dashed var(--border);
  }
</style>
