<script lang="ts">
  // Job Detail — the work surface for one Job.
  //
  // Hero + subject panel + per-step work surface via StepSurface
  // (which dispatches to the approval surface, the generic surface,
  // or a React plugin bundle based on step.kind).

  import { navigate, href } from '../router';
  import { isIdPrefix, shortId } from '../data/ids';
  import {
    parseJob,
    subjectLabel,
    subjectPath,
    type Job,
  } from './types';
  import PageHeader from '@boss/web-kit/ui/PageHeader.svelte';
  import Section from '@boss/web-kit/ui/Section.svelte';
  import StepSurface from '../steps/StepSurface.svelte';
  import StepGraph from './StepGraph.svelte';
  import FileAttachments from '../content/FileAttachments.svelte';
  // Renders only when a step carries an `arrival_report` — a train's
  // landing report. Every other Job renders exactly as before.
  import ArrivalReport from '../it/yard/ArrivalReport.svelte';
  // Renders only when the packet carries a gate lifecycle stamp
  // (`launched_at` / `queued_at`) — a gate-run's two ages (4d088a7e).
  import GateTimes from '../it/yard/GateTimes.svelte';
  // Renders only when the server reads the packet as a rendered plan —
  // files its mutating request as the viewer (backlog 7aef2405).
  import FileTheRequest from './FileTheRequest.svelte';
  // What the agent working on this packet is saying, while one is.
  import LiveWork from './LiveWork.svelte';
  import { runOf } from './live-work';
  import { fetchRemote, type Remote } from '../data/remote';
  import WriteGate from '@boss/web-kit/ui/WriteGate.svelte';
  import { session } from '@boss/web-kit/session/session.svelte';
  import AbortModal from './AbortModal.svelte';
  import { abortAuthority, abortTerminals } from './abort';
  import { safeLinkHref } from '@boss/web-kit/links';
  import Link from '@boss/web-kit/ui/Link.svelte';
  import { entityHref } from '@boss/web-kit/ui/entity-href';
  import { idSegments, jobAnnotations } from './annotations';
  import { executionLine, executionTone, readExecution } from '../it/ops-execution';

  let { jobId } = $props<{ jobId: string }>();

  let job = $state<Job | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);

  // The declared job-to-job link fields (job_edges registry) — the
  // registry's first consumer. Read once; resolve this Job's
  // metadata against the declarations. Outbound only in v1 (inbound
  // needs a server-side query; it arrives with the department
  // network view).
  type JobEdgeSpec = Readonly<{
    source_kind: string;
    field_path: string;
    field_kind: string;
    description: string;
  }>;
  // A failed registry read used to leave `edgeSpecs` empty, which reads
  // as "this Job links to nothing" — the false-empty class (backlog
  // a704c5eb; the union is packet 3fba9c35's). Lower stakes than the HR
  // tasks table that packet was filed about — missing link labels, not a
  // claim about a person — but the same silent shape, so it gets the
  // same treatment: a Remote, branched on at the render site.
  let edges = $state<Exclude<Remote<ReadonlyArray<JobEdgeSpec>>, { kind: 'loading' }> | null>(
    null,
  );
  $effect(() => {
    void (async () => {
      edges = await fetchRemote('/api/jobs/job-edges', (raw) => {
        if (!Array.isArray(raw)) throw new Error('job-edges: expected an array');
        return raw as ReadonlyArray<JobEdgeSpec>;
      });
    })();
  });

  let jobLinks = $derived.by(() => {
    const j = job;
    const edgeSpecs = edges?.kind === 'ready' ? edges.data : [];
    if (!j) return [];
    const out: { label: string; description: string; ids: string[] }[] = [];
    for (const e of edgeSpecs) {
      if (e.source_kind !== j.kind) continue;
      const raw = (j.metadata as Record<string, unknown> | undefined)?.[e.field_path];
      const ids =
        e.field_kind === 'job_id_list'
          ? Array.isArray(raw)
            ? raw.filter((v): v is string => typeof v === 'string')
            : []
          : typeof raw === 'string' && raw !== ''
            ? [raw]
            : [];
      if (ids.length > 0) out.push({ label: e.field_path, description: e.description, ids });
    }
    return out;
  });

  // A successful re-gate records its summary beside its receipt while
  // the packet title and completed scope keep their original wording.
  const regateSummary = $derived.by(() => {
    if (job?.kind !== 'ship-a-change') return null;
    const summary = job.metadata?.regate_summary;
    const receipt = job.metadata?.regate_receipt;
    if (typeof summary !== 'string' || !summary.trim() || typeof receipt !== 'string') return null;
    try {
      const parsed = JSON.parse(receipt) as { verdict?: unknown } | null;
      return parsed?.verdict === 'green' ? summary : null;
    } catch {
      return null;
    }
  });

  // Every other job-level metadata key — the operator annotations
  // written through PATCH /api/jobs/{id}/metadata (plan_of_action,
  // eta_utc, needs_david, decided_*, …). They were readable only
  // through the API until backlog 1abb9928 (2026-09-27); annotations.ts
  // decides the order and the shape. The link fields are skipped only
  // when the registry read landed, because only then does Linked Jobs
  // draw them — a failed read leaves them here rather than nowhere.
  let annotations = $derived.by(() => {
    const j = job;
    if (!j) return [];
    const linkFields = new Set(
      (edges?.kind === 'ready' ? edges.data : [])
        .filter((e) => e.source_kind === j.kind)
        .map((e) => e.field_path),
    );
    return jobAnnotations(j.metadata, linkFields)
      .filter((a) => a.key !== 'regate_summary' || regateSummary === null);
  });

  // Two paths:
  // 1. /api/jobs/{id}/stream — SSE that pushes a JobDetail frame
  //    on every observable change (job status / priority / closed_on,
  //    or any step's status / completed_on). Per the SSE policy doc
  //    this view is "state-machine state where a single event flips
  //    the visible value" → SSE-push. Shipped 2026-05-01.
  // 2. fetch /api/jobs/{id} — fallback when SSE fails (older deploys).
  //    Also used by post-action callbacks (StepSurface PUT → onStepUpdate)
  //    to refresh immediately rather than waiting for the next SSE
  //    poll tick on the server.
  //
  // The fallback fetches RACE: the 30s poll, a post-action refetch,
  // and a fast A→B navigation can all have answers in flight at once,
  // and without a guard the slowest one wins — packet A rendering
  // under B's URL was the audit's worst case (2026-08-21). So every
  // question carries a ticket: a monotonic sequence plus the jobId it
  // was asked about, checked before ANY assignment. Plain variables,
  // not $state — they gate writes, they never render.
  let loadSeq = 0;
  // False until the first answer (fetch or SSE frame) for the CURRENT
  // jobId lands. Only that first wait blanks the page; a later
  // refresh keeps the content it has — a 30s poll that blanked the
  // whole page every cycle was the audit's other finding.
  let firstAnswered = false;
  let refreshing = $state(false);

  async function load() {
    const id = jobId;
    const seq = ++loadSeq;
    if (firstAnswered) {
      refreshing = true;
    } else {
      loading = true;
    }
    try {
      const url = `/api/jobs/${encodeURIComponent(id)}`;
      const resp = await fetch(url);
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      // A body that is not a Job throws here, naming what it lacks, and
      // lands on the failure line below — never in the Subject section
      // as a render throw (backlog c2e18fdd).
      const detail = parseJob(url, await resp.json());
      // The ticket check: a newer question has been asked, or the
      // page has moved to a different packet. Either way this answer
      // is history — drop it entirely.
      if (seq !== loadSeq || id !== jobId) return;
      job = detail;
      error = null;
    } catch (e) {
      if (seq !== loadSeq || id !== jobId) return;
      error = e instanceof Error ? e.message : String(e);
    } finally {
      if (seq === loadSeq && id === jobId) {
        firstAnswered = true;
        loading = false;
        refreshing = false;
      }
    }
  }

  $effect(() => {
    const id = jobId;
    let es: EventSource | null = null;
    let pollFallbackId: number | null = null;
    let cancelled = false;

    // A different packet starts from scratch: A's content must not
    // render under B's URL while B loads, and any answer still in
    // flight about A is stranded by the seq bump.
    loadSeq++;
    firstAnswered = false;
    job = null;
    error = null;
    loading = true;
    refreshing = false;

    // A SHORT id (`/jobs/21d54f4a` — the eight characters every surface
    // prints, and what the post-mortem archive links a finding's packet
    // refs to, 434b6e0d) goes straight to the read, which resolves a
    // prefix (cd7b0054). The stream parses a full uuid only: it answers
    // anything else with one `error` frame and ends, the browser
    // reconnects, and the read never ran — "Loading…" for good.
    if (isIdPrefix(id)) {
      void load();
      pollFallbackId = window.setInterval(() => void load(), 30_000);
    } else {
      try {
        const streamUrl = `/api/jobs/${encodeURIComponent(id)}/stream`;
        es = new EventSource(streamUrl);
        es.onmessage = (ev) => {
          if (cancelled) return;
          try {
            const detail = parseJob(streamUrl, JSON.parse(ev.data));
            job = detail;
            firstAnswered = true;
            loading = false;
            refreshing = false;
            error = null;
          } catch (e) {
            // A frame that is not a Job never replaces the one rendered;
            // the next push corrects it. But it is said, not dropped: with
            // nothing rendered yet the failure line names it, where a
            // silent drop left "Loading…" up (backlog c2e18fdd).
            error = e instanceof Error ? e.message : String(e);
            loading = false;
          }
        };
        es.addEventListener('error', () => {
          if (es && es.readyState === EventSource.CLOSED) {
            es.close();
            es = null;
            // On 404 / proxy down, fall back to the on-mount fetch
            // + slow-poll. On a transient blip the browser
            // auto-reconnects, so we only fall through on CLOSED.
            if (pollFallbackId === null) {
              void load();
              pollFallbackId = window.setInterval(() => void load(), 30_000);
            }
          }
        });
        es.addEventListener('gone', () => {
          // Server says the Job is gone — refetch once so error
          // state lands consistently.
          void load();
        });
      } catch {
        void load();
        pollFallbackId = window.setInterval(() => void load(), 30_000);
      }
    }

    return () => {
      cancelled = true;
      es?.close();
      if (pollFallbackId !== null) window.clearInterval(pollFallbackId);
    };
  });

  function onStepUpdate(): void {
    // Eager refetch after the operator clicks done/sign-off so
    // the page updates without waiting for the next 2s SSE tick.
    void load();
  }

  // The Abort control (design c6f9fb3e, backlog 7a98040e). Offered
  // whenever the job is open and its workflow declares a step with
  // `outcome_kind = aborted` — read off the job's own materialised
  // steps, so the row decides, not the page. The viewer's role is the
  // affordance gate, as on the yard's cancel: a terminal whose
  // `authority_role` the viewer lacks is not offered, and when none is
  // left the control stays visible but disabled with the role named.
  // The gate itself is the step API's.
  const viewerRole = $derived(session.value.kind === 'ready' ? session.value.user.role : null);
  const abortable = $derived(job?.status === 'open' ? abortTerminals(job.steps) : []);
  const abortAdmitted = $derived(
    abortable.filter((t) => abortAuthority(t.authority_role, viewerRole).kind === 'admitted'),
  );
  const abortRefusal = $derived.by(() => {
    if (abortable.length === 0 || abortAdmitted.length > 0) return null;
    const first = abortable[0];
    const a = first ? abortAuthority(first.authority_role, viewerRole) : null;
    return a?.kind === 'refused' ? a.why : null;
  });
  let abortOpen = $state(false);

  const watched = $derived(job === null ? null : runOf(job));
</script>

<!-- A string with every uuid in it drawn as a link to that packet. One
     line on purpose: prose renders with its whitespace preserved, so a
     newline inside this snippet would print. -->
{#snippet linked(text: string)}{#each idSegments(text) as seg, i (i)}{#if seg.kind === 'id'}<Link to={entityHref('job', seg.id)} className="jd-mono">{seg.id}</Link>{:else}{seg.text}{/if}{/each}{/snippet}

{#if loading && !job}
  <!-- Only the FIRST wait for a packet blanks the page. Refreshes
       (the 30s fallback poll, post-action refetches) keep the content
       they have and mark themselves quietly below. -->
  <div class="catalog theme-exec"><p class="empty">Loading…</p></div>
{:else if !job}
  <!-- No content to keep — the first load failed, so the error is the
       page. Once content exists, a failed REFRESH keeps it instead
       (the next poll tick or SSE frame corrects); swapping a rendered
       packet for an error on one blip is the modal's poisoning bug at
       page scale. -->
  <div class="catalog theme-exec">
    <!-- The shared failure marker (sweep c3e4edcc). -->
    <p class="empty load-failed" role="alert">Couldn't load job: {error ?? 'not found'}</p>
  </div>
{:else}
  {@const j = job}
  {@const execute = j.kind === 'ops-request'
    ? j.steps?.find((step) => step.spec_slug === 'execute' && step.status === 'completed')
    : undefined}
  <div class="catalog theme-exec">
    <PageHeader
      eyebrow={`${j.kind} · ${j.status}${refreshing ? ' · refreshing…' : ''}`}
      title={j.title}
      subtitle={`Opened ${j.opened_on}${j.due_on ? ` · due ${j.due_on}` : ''} · owner ${j.owner_id}`}
    />

    {#if abortable.length > 0}
      <WriteGate>
        <div class="jd-actions">
          <button
            type="button"
            class="btn btn-danger-outline"
            disabled={abortRefusal !== null}
            title={abortRefusal ?? `Complete ${abortAdmitted.map((t) => t.title).join(' or ')} with a reason`}
            onclick={() => (abortOpen = true)}
          >Abort…</button>
          {#if abortRefusal !== null}
            <!-- The disabled button says why in its title; the same
                 sentence in the row for anyone not hovering. -->
            <span class="jd-abort-why">{abortRefusal}</span>
          {/if}
        </div>
      </WriteGate>
    {/if}

    {#if abortOpen && abortAdmitted.length > 0}
      <AbortModal
        jobId={j.id}
        jobTitle={j.title}
        terminals={abortAdmitted}
        onClose={() => (abortOpen = false)}
        onAborted={onStepUpdate}
      />
    {/if}

    <div class="tab-grid">
      {#if watched !== null}<LiveWork run={watched} />{/if}
      {#if execute}
        {@const execution = readExecution(execute.metadata ?? {})}
        <Section title="Execution result" wide>
          <p class="jd-execution-result {executionTone(execution)}" data-testid="ops-execution-result">
            {executionLine(execution)}
          </p>
          {#if execution.kind === 'answered' && execution.effect.kind === 'shown'}
            <p class="jd-ann-prose">{execution.effect.text}</p>
          {/if}
        </Section>
      {/if}
      <ArrivalReport job={j} />
      <GateTimes jobId={j.id} open={j.status === 'open'} metadata={j.metadata} />
      <FileTheRequest jobId={j.id} metadata={j.metadata} />
      {#if regateSummary !== null}
        <Section title="Re-gate summary" wide>
          <p class="jd-ann-prose">{@render linked(regateSummary)}</p>
        </Section>
      {/if}
      {#if annotations.length > 0}
        <!-- The packet's own annotations, first after an arrival report:
             an alarm plan (owner, plan, ETA, what needs David) is the
             first thing a troubled packet owes its reader. -->
        <Section title="Annotations" wide>
          <dl class="jd-annotations">
            {#each annotations as a (a.key)}
              <div class="jd-ann jd-ann-{a.value.kind}" data-key={a.key}>
                <dt>{a.key}</dt>
                <dd>
                  {#if a.value.kind === 'prose'}
                    <p class="jd-ann-prose">{@render linked(a.value.text)}</p>
                  {:else if a.value.kind === 'text'}
                    {@render linked(a.value.text)}
                  {:else if a.value.kind === 'list'}
                    <ul class="jd-ann-list">
                      {#each a.value.items as item, i (i)}
                        <li>{@render linked(item)}</li>
                      {/each}
                    </ul>
                  {:else}
                    <pre class="jd-ann-json">{a.value.json}</pre>
                  {/if}
                </dd>
              </div>
            {/each}
          </dl>
        </Section>
      {/if}
      {#if edges?.kind === 'failed'}
        <!-- Saying nothing here would be saying "no linked Jobs", which
             the failed read has no standing to claim. -->
        <Section title="Linked Jobs">
          <p class="load-failed" role="alert" style="font-size:13px">
            Couldn't read the job-edges registry — {edges.error}. Any links
            this Job declares are unknown, not absent.
          </p>
        </Section>
      {:else if jobLinks.length > 0}
        <Section title="Linked Jobs">
          {#each jobLinks as link (link.label)}
            <div class="jd-info-row">
              <span class="jd-info-label" title={link.description}>{link.label}</span>
              <span class="jd-info-value jd-mono">
                {#each link.ids as lid, i (lid)}
                  {#if i > 0}<span>, </span>{/if}
                  <a
                    href={href(`/jobs/${lid}`)}
                    onclick={(e) => {
                      e.preventDefault();
                      navigate(href(`/jobs/${lid}`));
                    }}
                  >{lid.slice(0, 8)}</a>
                {/each}
              </span>
            </div>
          {/each}
        </Section>
      {/if}
      <Section title="Subject">
          <div class="jd-info-row">
            <span class="jd-info-label">Kind</span>
            <span class="jd-info-value">{j.subject.subject_kind}</span>
          </div>
          <div class="jd-info-row">
            <span class="jd-info-label">ID</span>
            <span class="jd-info-value jd-mono">
              <!-- A kind with no page is text (subjectPath, design 01fa5bdf). -->
              {#if subjectPath(j.subject) !== null}
                {@const to = href(subjectPath(j.subject)!)}
                <a
                  href={safeLinkHref(to)}
                  onclick={(e) => {
                    e.preventDefault();
                    navigate(to);
                  }}
                >
                  {subjectLabel(j.subject)}
                </a>
              {:else}
                <span data-pageless={j.subject.subject_kind}>{subjectLabel(j.subject)}</span>
              {/if}
            </span>
          </div>
          <div class="jd-info-row">
            <span class="jd-info-label">BOSS Job ID</span>
            <span class="jd-info-value jd-mono">{shortId(j.id)}</span>
          </div>
      </Section>

      <Section title="Attachments">
        <FileAttachments targetKind="job" targetId={j.id} />
      </Section>

      <Section title={`Steps (${j.steps?.length ?? 0})`} wide>
          {#if !j.steps || j.steps.length === 0}
            <p class="empty">No steps on this job yet.</p>
          {:else}
            <!-- The LOADED id, not the route's: /jobs/<8 hex> loads,
                 and every step write built from a short route id was
                 refused 400 (backlog 97f98011, refusal row 27765). -->
            <StepGraph
              steps={j.steps.map((s) => ({ ...s, notes: s.notes ?? null }))}
              jobId={j.id}
              jobKind={j.kind}
              onUpdate={onStepUpdate}
            />
          {/if}
      </Section>
    </div>
  </div>
{/if}

<style>
  .jd-execution-result { margin: 0; font-weight: 600; }
  .jd-execution-result.ok { color: var(--ok); }
  .jd-execution-result.warn { color: var(--warn); }
  .jd-execution-result.err { color: var(--err); }
  .jd-actions {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: -8px 0 20px;
  }
  .jd-abort-why { font-size: 12px; color: var(--text-dim); }
  /* Short values sit beside their key, as the Subject rows do; prose,
     lists and JSON take the full width under it. */
  .jd-annotations { margin: 0; display: grid; gap: 8px; font-size: 13px; }
  .jd-ann { display: grid; grid-template-columns: minmax(8rem, 14rem) 1fr; gap: 12px; }
  .jd-ann:not(.jd-ann-text) { grid-template-columns: 1fr; gap: 2px; }
  .jd-ann dt { color: var(--text-dim); font-family: var(--font-mono); font-size: 12px; overflow-wrap: anywhere; }
  .jd-ann dd { margin: 0; overflow-wrap: anywhere; }
  .jd-ann-prose { margin: 0; white-space: pre-wrap; line-height: 1.45; }
  .jd-ann-list { margin: 0; padding-left: 1.2em; }
  .jd-ann-list li { white-space: pre-wrap; }
  .jd-ann-json { margin: 0; font-size: 12px; white-space: pre-wrap; max-height: 24rem; overflow: auto; }
</style>
