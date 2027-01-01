<script lang="ts">
  import { safeLinkHref } from '@boss/web-kit/links';
  import { pageLink } from '../shell/stationAddresses.svelte';
  // /it/kb — IT Knowledge Base.
  //
  // The IT department's reference: the four architecture diagrams,
  // drawn in the browser from their Mermaid source in
  // docs/architecture/*.mmd (KbDiagram.svelte), so the page doesn't
  // drift the way a hardcoded hosts / stack / providers table would.
  // A prior iteration of this page carried inline tables for those —
  // they went out of alignment with reality the moment any of the
  // underlying state changed, so we deleted them rather than maintain
  // them by hand. The decision record itself lives in the repo as
  // docs/architecture-decisions.md (one consolidated current-truth
  // document), not as an in-app catalog. Where this instance runs is
  // its estate registry, rendered at /it/estate.
  //
  // The diagrams were committed SVG renders until 4718d918 (page audit
  // 8cd38edd, gaps 1 and 11): nothing regenerated them, so they drew a
  // retired service, and this comment cited a regen script and a host
  // registry file that no longer existed.

  import Breadcrumb from '@boss/web-kit/ui/Breadcrumb.svelte';
  import PageHeader from '@boss/web-kit/ui/PageHeader.svelte';
  import { href } from '../router';
  import { treeHref } from './tree/station-tree';
  import KbDiagram from './KbDiagram.svelte';
  import { kbDiagram } from './kbDiagrams';
</script>

<style>
  .layers {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin-bottom: 16px;
  }
  /* Stacked bands, substrate at the bottom — the diagram IS the
     ordering, so it is CSS rather than a generated asset that could
     drift from the prose beside it. */
  .layer {
    display: flex;
    gap: 14px;
    align-items: flex-start;
    border: 1px solid var(--hairline);
    border-radius: 8px;
    padding: 14px 16px;
    background: var(--ink);
  }
  .layer p {
    margin: 4px 0 0;
    font-size: 14px;
    line-height: 1.55;
    color: var(--static);
  }
  .layer strong { font-size: 15px; color: var(--fog); }
  .layer-n {
    flex: 0 0 28px;
    height: 28px;
    border-radius: 6px;
    display: grid;
    place-items: center;
    font-size: 13px;
    font-weight: 600;
    color: var(--fog);
  }
  .layer-actors   { border-left: 4px solid var(--hairline); }
  .layer-actors   .layer-n { background: var(--ink-raised); }
  .layer-protocols { border-left: 4px solid var(--border-strong); }
  .layer-protocols .layer-n { background: var(--ink-raised); }
  .layer-network  { border-left: 4px solid var(--border-strong); }
  .layer-network  .layer-n { background: var(--ink-raised); }
</style>

<div class="catalog theme-exec">
  <!-- A breadcrumb names the page's parent. It was the IT department,
       at /it (846f0b51), until IT retired as a department (design
       df0ecd8b); the page is Engineering's now, and the tree the root
       hosts is where every station is reached from (backlog 92bfcb04).
       The eyebrow still says IT: /system became /it on 2026-08-31
       (839a7f0f), and the words move with the shell (474e2c1c). -->
  <Breadcrumb to={href(treeHref(null))}>← The station tree</Breadcrumb>

  <PageHeader
    eyebrow="IT · Knowledge Base"
    title="Knowledge Base"
    subtitle="The reading frame, then the four architecture diagrams — the reference for how BOSS is put together"
  />

  <div style="background:var(--signal-wash); border:1px solid var(--signal); border-radius:8px; padding:14px 16px; margin-bottom:16px; font-size:14px; line-height:1.55; color:var(--fog)">
    <strong style="display:block; margin-bottom:4px">What lives here</strong>
    The reading frame (§0–1) followed by the four architecture diagrams, drawn in
    your browser from their Mermaid source, <code>docs/architecture/*.mmd</code>,
    each time this page opens — no picture is stored, so none can fall behind
    its source. The decision record
    lives in the repo as <code>docs/architecture-decisions.md</code>,
    one consolidated current-truth document. Hosts, software-stack
    tables, and provider lists used to live here too as inline
    literals — they consistently drifted and were removed.
    Tenant-specific operator infrastructure (host registry, SaaS
    integrations) is per-deployment data, not core BOSS reference.
  </div>

  <nav
    aria-label="Knowledge Base jump nav"
    style="display:flex; flex-wrap:wrap; gap:8px; padding:12px 16px; margin-bottom:8px; background:var(--ink-raised); border:1px solid var(--hairline); border-radius:8px; font-size:13px"
  >
    <span style="color:var(--static); margin-right:4px">Jump to:</span>
    <a href="#it-layers"      style="color:var(--fog)">0 · The three layers</a>
    <span style="color:var(--static)">·</span>
    <a href="#it-framing"     style="color:var(--fog)">1 · Execution lens</a>
    <span style="color:var(--static)">·</span>
    <a href="#it-primitives"  style="color:var(--fog)">2 · Primitives</a>
    <span style="color:var(--static)">·</span>
    <a href="#it-service-map" style="color:var(--fog)">3 · Service map</a>
    <span style="color:var(--static)">·</span>
    <a href="#it-deployment"  style="color:var(--fog)">4 · Deployment</a>
    <span style="color:var(--static)">·</span>
    <!-- Each label promises what the catalog calls the page it lands on
         (200d474c). /it/design is where the design-doc packets — the
         decision record in the making — are read (d133ebf0); no repo
         file is linked, because on any other deployer's instance it
         would point at our LAN-only forge. -->
    <a href={safeLinkHref(pageLink('workflows'))} style="color:var(--fog)">Registry ↗</a>
    <span style="color:var(--static)">·</span>
    <a href={safeLinkHref(pageLink('system-design'))} style="color:var(--fog)">Design decisions ↗</a>
  </nav>

  <div class="tab-content" style="display:flex; flex-direction:column; gap:24px; padding:16px 0">

    <section id="it-layers" class="tab-section tab-section-wide" style="scroll-margin-top:16px">
      <h3 style="margin-top:0">0. The reading frame — three layers</h3>
      <p class="prose" style="margin-bottom:16px">
        <strong>The network is the substrate. The fat protocols dictate the current
        operating model. The actors run it.</strong> Three layers, each replaceable
        without disturbing the others — which is what lets a company change how it
        works without rebuilding what it works <em>on</em>. Read every new workflow,
        page, or abstraction against this frame first. Canonical statement:
        <code>docs/design/the-three-layers.md</code>.
      </p>

      <div class="layers">
        <div class="layer layer-actors">
          <span class="layer-n">3</span>
          <div>
            <strong>The actors run it</strong>
            <p>
              Humans and registered agents are the CPUs — nothing moves without an
              actor claiming a step and doing it. Capability is enforced at the claim;
              bandwidth is finite, which is why stations hold rather than drop. Actors
              are not users of the system; they are the part of it that executes.
            </p>
          </div>
        </div>
        <div class="layer layer-protocols">
          <span class="layer-n">2</span>
          <div>
            <strong>The fat protocols dictate the current operating model</strong>
            <p>
              Workflows are protocols, and the meaning lives in the protocol row, not
              in the endpoints: the steps, the predicates that order them, the evidence
              each requires, the terminals, the obligations. That is why protocols are
              <em>registry data</em> — versioned, append-only, in-flight packets pinned
              to the version they were admitted under. <em>Current</em> is
              load-bearing: a protocol that cannot be replaced without a deploy has
              leaked into the substrate, and that leak is the defect to hunt.
            </p>
          </div>
        </div>
        <div class="layer layer-network">
          <span class="layer-n">1</span>
          <div>
            <strong>The network is the substrate</strong>
            <p>
              Packets (a Job is an immutable envelope plus a protocol set fixed at
              admission), stations (each defined by what its parent allocates to it, with a
              queue that routes or holds packets), routes, the log, and the one admission edge. This layer is physics — it
              has no opinion about what the work means.
            </p>
          </div>
        </div>
      </div>
    </section>

    <section id="it-framing" class="tab-section tab-section-wide" style="scroll-margin-top:16px">
      <h3 style="margin-top:0">1. The execution lens — State · Surfaces · Work</h3>
      <p class="prose" style="margin-bottom:16px">
        This is the lens <em>over</em> the three layers, not the foundation: it answers
        "how does one packet get executed". <strong>State</strong> is the machine's
        memory (event log + projections). <strong>Surfaces</strong> are how CPUs —
        humans and agents — observe memory well enough to pick their next action.
        <strong>Work</strong> is the typed transitions those CPUs fire: Steps flipping
        to <code>done</code>, governed by policy, recorded as immutable events.
      </p>
      <p class="prose" style="margin-bottom:16px">
        Its invariants still hold — human and agent executors are CPUs in the same
        machine, and new work types are registry rows rather than bespoke core code
        paths. But when this reading and the network framing above disagree,
        <strong>the network framing wins</strong>, because it is the one that survives
        changing the operating model.
      </p>
      <KbDiagram diagram={kbDiagram('00-state-surfaces-work.mmd')} />
    </section>

    <section id="it-primitives" class="tab-section tab-section-wide" style="scroll-margin-top:16px">
      <h3 style="margin-top:0">2. Primitives &amp; cross-cutting abstractions</h3>
      <p class="prose" style="margin-bottom:16px">
        Eight primitives model everything: resource pools, job packets, job steps,
        stations, executors, machines, protocols and the audit record. The code stores
        a packet and its record under four names — <strong>Job</strong> (a job packet),
        <strong>Step</strong> (a job step), <strong>Event</strong> (one entry in the
        audit record, the system of record) and <strong>Subject</strong> (the
        identity-bearing thing a packet is about) — and the diagram draws those four.
      </p>
      <p class="prose" style="margin-bottom:16px">
        Three <em>supporting</em> concepts hang off them — load-bearing
        infrastructure, not foundational vocabulary. The <strong>Class registry</strong>
        is the reference data each Subject kind owns: one table carries every taxonomy
        (roles, account types, asset models), so a tenant extends one without forking
        core. <strong>StepPlugins</strong> are UX extensions on Steps: a small JS bundle,
        shipped as a registry row, that renders a custom surface for a step kind.
        <strong>Policy</strong> is the privilege model: every write passes through
        <code>boss-policy</code>, and its rules are rows.
      </p>
      <KbDiagram diagram={kbDiagram('01-primitives.mmd')} />
    </section>

    <section id="it-service-map" class="tab-section tab-section-wide" style="scroll-margin-top:16px">
      <h3 style="margin-top:0">3. Service map (domains)</h3>
      <p class="prose" style="margin-bottom:16px">
        Every service in the port registry (<code>boss-ports</code>), grouped by
        crate tier — core state-machine OS, company-modeling modules, cross-tier
        orchestrators, and the one example tenant. Services talk
        only through typed cross-service client crates; no direct DB access between
        services.
      </p>
      <KbDiagram diagram={kbDiagram('02-service-map.mmd')} />
    </section>

    <section id="it-deployment" class="tab-section tab-section-wide" style="scroll-margin-top:16px">
      <h3 style="margin-top:0">4. Deployment topology</h3>
      <p class="prose" style="margin-bottom:16px">
        What a deployer runs: the open-source quickstart,
        <code>infra/oss-quickstart/</code>. Docker compose brings up Postgres, NATS
        and one <code>boss-services</code> container, whose launcher starts every
        service in the port registry that the tenant's manifest asks for, the
        gateway last. A one-shot <code>boss-init</code> converges the schema and
        the platform Workflow bundle on every start. The gateway serves the SPA
        and every <code>/api/*</code> route on port 4443 over plain HTTP; TLS is
        the job of a reverse proxy you put in front of it.
      </p>
      <p class="prose" style="margin-bottom:16px">
        <!-- Where THIS instance runs is data the estate registry holds and
             /it/estate renders; drawing it here would be a second copy
             that drifts (34717528). -->
        How this instance runs is data, not a drawing:
        <a href={safeLinkHref(pageLink('system-estate'))}>This instance's estate, live ↗</a>
      </p>
      <KbDiagram diagram={kbDiagram('03-deployment.mmd')} />
    </section>

  </div>
</div>
