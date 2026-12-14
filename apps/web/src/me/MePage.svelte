<script lang="ts">
  // Phase-0 port of apps/web/src/me/MePage.tsx.
  //
  // Scope-reduced for the spike: hero + "My Jobs" list + at-a-glance
  // count. Sub-panels (bulletins, next-actions, messages, certs) are
  // deferred to phase 1. The point is to exercise the hot paths —
  // state, $effect, $derived, fetch — not to match feature parity.
  //
  // Conceptual mapping (see docs/design/human-powered-state-machine.md):
  //   $state    → a cell of machine memory
  //   $derived  → a projection of that memory
  //   $effect   → a transition that reads/writes the world
  // This page uses all three.

  import { BREAK_GLASS_ROLE, session } from '@boss/web-kit/session/session.svelte';
  import GuestHome from './GuestHome.svelte';
  import { appNow, appToday } from '@boss/web-kit/sim-clock';
  import {
    fetchMyDay,
    claimStep,
    assignmentPacket,
    recoveryObservation,
    filterByProtocol,
    protocolCounts,
    waitingOf,
    type MyDayQueues,
    type AssignmentRow,
  } from './assignments';
  import FilterButton from '@boss/web-kit/ui/FilterButton.svelte';
  import {
    dismissFromWatchlist,
    fetchWatchlist,
    watchlistTrack,
    windowNote,
    type WatchlistState,
  } from './watchlist';
  import PacketCard from '@boss/web-kit/ui/PacketCard.svelte';
  import PageHeader from '@boss/web-kit/ui/PageHeader.svelte';
  import Section from '@boss/web-kit/ui/Section.svelte';
  import DecideModal from './DecideModal.svelte';
  import HumanPresentation from './HumanPresentation.svelte';
  import { humanPresentation } from './humanPresentation';
  import { routedOwnedWait } from './assignment-owned-wait';
  import PasskeysPanel from './PasskeysPanel.svelte';
  import FlagDesk from './FlagDesk.svelte';

  // The session rune exposes the current user. The fetch effect
  // tracks exactly (id, role) — the two halves of the lens query:
  // the personal queue and the role's group queue.
  let userId = $derived(
    session.value.kind === 'ready' ? session.value.user.id : null,
  );
  let userRole = $derived(
    session.value.kind === 'ready' ? session.value.user.role : null,
  );

  // A break-glass session is a key someone is holding, not a person on
  // the roster (Q4, docs/design/break-glass-is-a-key-you-hold.md). It
  // resolves — the chrome renders it — but My Day is an employee's
  // board, and rendering it here would repeat the guest's defect: three
  // empty employee panels and a failed watchlist under a tenure it
  // does not have. So it forks before the queues are ever fetched.
  let isBreakGlass = $derived(userRole === BREAK_GLASS_ROLE);

  // The canonical personal read lands before the larger shared read.
  // Their unavailable states stay separate: a dark role queue cannot
  // keep a person's own decision off the page (128e3917).
  let queues = $state<MyDayQueues | null>(null);
  let loading = $state(true);
  // The last failed fetch (HTTP status; 0 = the network itself), null
  // while the view is current. Separate from `queues` so a failed
  // REFETCH keeps the last good view on screen and says it is stale —
  // the same honesty convention the watchlist section keeps: an error
  // is said in words, never mimed as an empty day.
  let loadError = $state<number | null>(null);
  let loadReason = $state<string | null>(null);
  let sharedLoading = $state(false);
  let sharedError = $state<string | null>(null);
  let claimNote = $state<string | null>(null);

  // Protocol filter (David, 2026-08-14). One chip per protocol present,
  // counted across every queue, applied to every queue — the question
  // is "show me the approvals", and an approval up for grabs is still
  // an approval.
  //
  // The selection is deliberately NOT reset when the queues refetch: a
  // 10s poll that cleared the filter would fight whoever set it.
  // `protocolCounts` drops a drained protocol from the chips, and
  // `filterByProtocol` then renders an empty queue rather than
  // silently widening back to everything. It IS reset when the
  // signed-in person changes — a filter is one reader's intent, not
  // the page's (the fetch effect below owns that transition).
  let protocol = $state<string | null>(null);
  const protocols = $derived(protocolCounts(queues));
  const shown = $derived({
    verdicts: filterByProtocol(queues?.verdicts ?? [], protocol),
    mine: filterByProtocol(queues?.mine ?? [], protocol),
    upForGrabs: filterByProtocol(queues?.upForGrabs ?? [], protocol),
    notMineToDo: filterByProtocol(queues?.notMineToDo ?? [], protocol),
    inFlightElsewhere: filterByProtocol(queues?.inFlightElsewhere ?? [], protocol),
  });
  const totalShown = $derived(
    shown.verdicts.length +
      shown.mine.length +
      shown.upForGrabs.length +
      shown.notMineToDo.length +
      shown.inFlightElsewhere.length,
  );

  // Every path that refreshes the queues — mount, claim, decide —
  // lands through here. The sequence number and the uid captured at
  // issue are the landing guard: a slower older response must not
  // overwrite a newer one, and a persona switch mid-flight must not
  // bleed rows split against the old uid into the new person's page.
  let queueSeq = 0;
  // The day a verdict's age is read against — the app clock, the one
  // `opened_on` is stamped by, taken when the queues land so the age
  // and the rows it describes are one reading (3bc896be).
  let today = $state(appToday());
  async function loadQueues(uid: string, role: string): Promise<void> {
    const seq = ++queueSeq;
    const res = await fetchMyDay(uid, role, personal => {
      if (seq !== queueSeq || uid !== userId || role !== userRole) return;
      queues = personal;
      today = appToday();
      loading = false;
      loadError = null;
      loadReason = null;
      sharedLoading = true;
      sharedError = null;
    });
    if (seq !== queueSeq || uid !== userId || role !== userRole) return;
    loading = false;
    sharedLoading = false;
    if (res.kind === 'ready') {
      queues = res.queues;
      today = appToday();
      loadError = null;
      loadReason = null;
      sharedError = res.sharedError;
    } else {
      // Keep whatever was last known-good; the template says which
      // failure this is (nothing yet vs. stale view).
      loadError = res.status;
      loadReason = res.reason ?? null;
    }
  }

  // Tracks exactly (id, role) — the two halves of the lens query. A
  // changed uid is a different person: their day starts with no
  // filter, no stale queues, and no inherited error.
  let lastUid: string | null = null;
  $effect(() => {
    const uid = userId;
    const role = userRole;
    if (!uid || !role || isBreakGlass) return;
    if (lastUid !== null && lastUid !== uid) {
      protocol = null;
      queues = null;
      loadError = null;
      loadReason = null;
      sharedLoading = false;
      sharedError = null;
    }
    lastUid = uid;
    loading = true;
    loadQueues(uid, role);
    return () => {
      queueSeq++;
    };
  });

  function retryLoad() {
    if (!userId || !userRole) return;
    loading = true;
    loadError = null;
    loadQueues(userId, userRole);
  }

  // "HTTP 0" is not a thing a person should have to decode.
  function errLabel(status: number): string {
    return status === 0 ? 'network error' : `HTTP ${status}`;
  }

  // The watchlist: packets THIS person filed, and what became of them.
  // A second station read, deliberately not folded into fetchMyDay —
  // the two answer different questions (work assigned to me vs. work I
  // reported) and one failing must not blank the other.
  //
  // Keyed on the user id only. The server binds `@me` from the session
  // itself, so this call carries no identity of its own; the id is here
  // to refetch when the signed-in person changes.
  let watchlist = $state<WatchlistState>({ kind: 'loading' });
  // Packets this reader has dismissed since the page loaded. Held
  // locally so the row disappears on click instead of after a refetch;
  // a failed write puts it straight back, because a row that vanished
  // and quietly came back later is worse than one that never left.
  let dismissing = $state<ReadonlySet<string>>(new Set());

  async function dismiss(jobId: string) {
    dismissing = new Set([...dismissing, jobId]);
    const ok = await dismissFromWatchlist(jobId);
    if (!ok) {
      const back = new Set(dismissing);
      back.delete(jobId);
      dismissing = back;
    }
  }

  // Same landing guard as the queues. A named function rather than
  // effect bodywork because onDecided calls it too: deciding a packet
  // you also filed moves both panels, and they share one screen — they
  // must not disagree about what just happened.
  let watchSeq = 0;
  async function loadWatchlist(): Promise<void> {
    const seq = ++watchSeq;
    const uid = userId;
    const w = await fetchWatchlist();
    if (seq !== watchSeq || uid !== userId) return;
    watchlist = w;
  }

  $effect(() => {
    if (!userId || isBreakGlass) return;
    // A different person's page starts loading, not showing the
    // previous reader's receipts.
    watchlist = { kind: 'loading' };
    loadWatchlist();
    return () => {
      watchSeq++;
    };
  });

  // The verdict being decided in the modal (feedback 0ab5fa3a). One at
  // a time by construction; closing without deciding changes nothing.
  let deciding = $state<AssignmentRow | null>(null);

  // The step reached a terminal status inside the modal: the row is no
  // longer a verdict, so refetch the queues. The modal stays up — the
  // surface is showing its receipt — and Close hands back a list the
  // decided row has already left. The watchlist refetches too: the
  // decided packet may be one this same person filed.
  async function onDecided() {
    if (userId && userRole) {
      loadWatchlist();
      await loadQueues(userId, userRole);
    }
  }

  // The claim hop. A 409 names the winner — losing a race is
  // ordinary queue life, so it reads as information, not an error.
  async function onClaim(row: AssignmentRow) {
    claimNote = null;
    const res = await claimStep(row.job_id, row.step.id);
    if (res.kind === 'conflict') {
      claimNote = `"${row.step.title}" was taken by ${res.holder ?? 'someone else'} first`;
    } else if (res.kind === 'error') {
      claimNote = `Claim failed (${res.message})`;
    }
    if (userId && userRole) {
      await loadQueues(userId, userRole);
    }
  }

  function timeOfDay(): string {
    const h = new Date().getHours();
    if (h < 12) return 'morning';
    if (h < 17) return 'afternoon';
    return 'evening';
  }

  function tenureYears(hireDate: string): number {
    return (
      (appNow().getTime() - new Date(hireDate).getTime()) /
      (1000 * 60 * 60 * 24 * 365)
    );
  }
</script>

{#if session.value.kind === 'loading'}
  <div class="theme-exec" style="padding: 32px">Loading session…</div>
{:else if session.value.kind === 'unauthenticated'}
  <div class="theme-exec" style="padding: 32px">
    <!-- True copy for a reachable state: the way in is the login
         page, linked. The old line said "reload the page to log in"
         — a reload only re-ran the session probe and landed back
         here. After sign-in, / renders this person's day. -->
    <p class="empty">
      Not signed in. <a href="/login">Sign in</a> to see your day.
    </p>
  </div>
{:else if session.value.kind === 'unrecognized'}
  <div class="theme-exec" style="padding: 32px">
    <p class="empty">
      Signed in as <strong>{session.value.username}</strong>, but no
      matching employee in the roster.
    </p>
  </div>
{:else if session.value.kind === 'unresolved'}
  <!-- The viewer's people row could not be READ — not "no such
       employee". A signed-in operator used to land on the line above
       whenever /api/people blinked (backlog b4f68a65). -->
  <div class="theme-exec" style="padding: 32px">
    <p class="load-failed" role="alert">
      Signed in as <strong>{session.value.username}</strong>, but couldn't load
      your employee record — {session.value.error}.
    </p>
  </div>
{:else if isBreakGlass}
  <!-- The emergency door opened. The session is real and narrow: it
       carries the break-glass role and no roster record, so what it
       gets here is its identity said plainly, not an employee's board
       and not the "no matching employee" error it used to get the
       moment the ceremony succeeded (packet 2ef7726b). What the role
       can actually do — rollback, merge approval, auth admin — is its
       own surface, not this one. -->
  <div class="theme-exec" style="padding: 0 32px 32px">
    <PageHeader
      eyebrow="Emergency session"
      title="Break-glass operator"
      subtitle="break-glass · hardware key · no employee record"
    />
    <p class="empty">
      This session is a key someone is holding, not a person on the
      roster — there is no day to show. It carries the narrow
      break-glass role and expires an hour after the touch that opened
      it.
    </p>
  </div>
{:else if session.readonly}
  <!-- A visitor is signed in, so the session resolves — but My Day is
       an employee's board and renders for them as three empty panels
       and a failed watchlist under "0.0 years · visitor". They get the
       front door instead (David, feedback cef0f06f). -->
  <GuestHome greeting={`Good ${timeOfDay()}`} />
{:else}
  {@const user = session.value.user}
  <div class="theme-exec" style="padding: 0 32px 32px">
    <PageHeader
      eyebrow={`Good ${timeOfDay()}`}
      title={user.name}
      subtitle={`${user.role} · ${tenureYears(user.hire_date).toFixed(1)} years · ${user.department}`}
    />

    <!-- Worth showing when there is a choice to make — and ALWAYS
         while a filter is set, because the chips are also the way out
         of it. A filtered protocol draining to nothing used to unmount
         this row and leave the filter unclearable short of a reload. -->
    {#if protocols.length > 1 || protocol !== null}
      <div class="myday-protocols" role="group" aria-label="Filter by protocol">
        <FilterButton active={protocol === null} onclick={() => (protocol = null)}>
          All ({protocols.reduce((n, p) => n + p.count, 0)})
        </FilterButton>
        {#each protocols as p (p.workflow)}
          <FilterButton
            active={protocol === p.workflow}
            onclick={() => (protocol = protocol === p.workflow ? null : p.workflow)}
          >
            {p.workflow} ({p.count})
          </FilterButton>
        {/each}
      </div>
      {#if protocol !== null && totalShown === 0 && !loading && !sharedLoading && sharedError === null}
        <div class="myday-empty">
          Nothing left under <strong>{protocol}</strong> — it may have drained
          since you filtered. Pick All to see the rest.
        </div>
      {/if}
    {/if}

    {#if loadError !== null && queues !== null}
      <!-- A refetch failed. The queues below are the last good read,
           and the page says so instead of swapping them for a fake
           empty day. Dismissable: the next successful refetch clears
           it anyway. -->
      <div class="myday-stale-note load-failed" role="alert">
        <span>
          Couldn't refresh ({loadReason ?? errLabel(loadError)}) — showing the last
          good view.
        </span>
        <button
          type="button"
          class="myday-note-dismiss"
          onclick={() => (loadError = null)}
        >
          Dismiss
        </button>
      </div>
    {/if}

    <div class="me-grid">
      <!-- The decisions jobs have flagged for this person (design
           59728673 D7, backlog 274148b2 ask 4). First, because each is a
           question waiting on a person, and its own read, so a failed
           step queue cannot hide a flag and a desk the server cannot
           compute cannot blank the queues. -->
      <FlagDesk personId={user.id} />
      {#if loadError !== null && queues === null}
        <!-- The FIRST read failed: there is no last good view to keep,
             so the page says error. Four sections of "you have no
             work" here would be the exact lie this state replaces. -->
        <Section title="Your queues" wide>
          <div class="myday-fetch-error load-failed" role="alert">
            <span>
              Couldn't load your queues ({loadReason ?? errLabel(loadError)}). Your
              day is unknown, not empty.
            </span>
            <button type="button" class="myday-retry-btn" onclick={retryLoad}>
              Try again
            </button>
          </div>
        </Section>
      {:else}
        <!-- Verdicts first (d598681f, accepted 2026-08-19): the steps
             that need YOUR decision — sign-offs, reviews, corrections —
             separated from work you merely own, because 47 rows of
             "mine" made the two indistinguishable. -->
        <Section title="Yours to decide" wide>
          {#if loading}
            <div class="myday-loading">Loading…</div>
          {:else if shown.verdicts.length === 0}
            <div class="myday-empty">No verdicts waiting on you.</div>
          {:else}
            <div class="myday-jobs-list">
              {#each shown.verdicts as row (row.step.id)}
                {@const waited = waitingOf(row, today)}
                <!-- Decide beside the card, the same grammar as Claim:
                     the card is the packet, the button is the queue
                     mechanic. It opens the step's real surface in a
                     modal, so a docket of verdicts is decide → next
                     without leaving the queue (feedback 0ab5fa3a).
                     The age rides beside it, toned by band, because
                     this list is the founder's watch list and a
                     watch list that does not age stops being read
                     (3bc896be, design 5877860d q2). -->
                <div class="myday-grab-row myday-verdict-row">
                  {#if humanPresentation(row.step.metadata).kind === 'ready'}
                    {#if recoveryObservation(row)}<p class="recovery-observation">{recoveryObservation(row)}</p>{/if}
                    <HumanPresentation metadata={row.step.metadata} jobId={row.job_id} stepId={row.step.id} jobTitle={row.job_title} stepTitle={row.step.title} onOpen={() => (deciding = row)} />
                  {:else}
                    <PacketCard card={assignmentPacket(row)} />
                  {/if}
                  {#if waited}
                    <span
                      class="myday-age myday-age-{waited.band}"
                      data-band={waited.band}
                      title="Packet opened {row.opened_on}"
                    >open {waited.days} d</span>
                  {:else}
                    <span></span>
                  {/if}
                  <button class="myday-claim-btn" onclick={() => (deciding = row)}>
                    Decide
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </Section>

        <Section title="My queue" wide>
          {#if loading}
            <div class="myday-loading">Loading your queue…</div>
          {:else if shown.mine.length === 0}
            <div class="myday-empty">
              Nothing in your personal queue right now.
            </div>
          {:else}
            <!-- The same packet card the train yard deals — one card
                 grammar across the network (d69033dd). Double-click or
                 Enter opens the job detail. -->
            <div class="myday-jobs-list">
              {#each shown.mine as row (row.step.id)}
                {#if !routedOwnedWait(row) && humanPresentation(row.step.metadata).kind === 'ready'}
                  {#if recoveryObservation(row)}<p class="recovery-observation">{recoveryObservation(row)}</p>{/if}
                  <HumanPresentation metadata={row.step.metadata} jobId={row.job_id} stepId={row.step.id} jobTitle={row.job_title} stepTitle={row.step.title} onOpen={() => (deciding = row)} />
                {:else}
                  <PacketCard card={assignmentPacket(row)} />
                {/if}
              {/each}
            </div>
          {/if}
        </Section>

        <Section title="Up for grabs" wide>
          {#if loading || sharedLoading}
            <div class="myday-loading" role="status">Loading shared work…</div>
          {:else if sharedError !== null}
            <div class="load-failed" role="alert">{sharedError} Your assigned work is shown above.</div>
          {:else}
          {#if claimNote}
            <div class="myday-claim-note" role="status">{claimNote}</div>
          {/if}
          {#if shown.upForGrabs.length === 0}
            <div class="myday-empty">
              Nothing on your role's queue needs a person.
            </div>
          {:else}
            <div class="myday-jobs-list">
              {#each shown.upForGrabs as row (row.step.id)}
                <!-- The claim hop stays a button beside the card: the
                     card is the packet, the claim is queue mechanics. -->
                <div class="myday-grab-row">
                  {#if humanPresentation(row.step.metadata).kind === 'ready'}
                    {#if recoveryObservation(row)}<p class="recovery-observation">{recoveryObservation(row)}</p>{/if}
                    <HumanPresentation metadata={row.step.metadata} jobId={row.job_id} stepId={row.step.id} jobTitle={row.job_title} stepTitle={row.step.title} />
                  {:else}
                  <PacketCard card={assignmentPacket(row)} />
                  {/if}
                  <button class="myday-claim-btn" onclick={() => onClaim(row)}>
                    Claim
                  </button>
                </div>
              {/each}
            </div>
            {#if shown.inFlightElsewhere.length > 0}
              <div class="myday-inflight-note">
                {shown.inFlightElsewhere.length} role-matched step{shown.inFlightElsewhere.length === 1 ? '' : 's'} in flight with teammates
              </div>
            {/if}
          {/if}
          {/if}
        </Section>

        <!-- Role-matched, unclaimed, and NOT a person's job. The
             protocol says an agent (or a child job, or an external
             event) completes these, so a row here is the automation
             having not run — not work anybody should quietly pick up.
             Rendered as its own section rather than mixed into "Up for
             grabs" because the reader's question is different: not
             "what should I do next" but "what is stuck". Kept out of
             the queue above entirely, since a human claiming an
             agent-completion step is how a protocol silently becomes
             manual. -->
        {#if !sharedLoading && sharedError === null && shown.notMineToDo.length > 0}
          <Section title="Waiting on automation" wide>
            <div class="myday-automation-note">
              The protocol says these complete without a person — an agent
              takes them, or automation does. They are on your role's queue
              because nothing has picked them up.
            </div>
            <div class="myday-jobs-list">
              {#each shown.notMineToDo as row (row.step.id)}
                <PacketCard card={assignmentPacket(row)} />
              {/each}
            </div>
          </Section>
        {/if}
      {/if}

      <!-- Beneath the two work queues, because it is not work: it is
           the receipt. Read-only by construction — the packets here
           belong to whoever is handling them, and the only affordance
           is the card's own double-click to open the job. -->
      <Section title="My watchlist" wide>
        {#if watchlist.kind === 'loading'}
          <div class="myday-loading">Loading your watchlist…</div>
        {:else if watchlist.kind === 'unavailable'}
          <div class="myday-empty">
            The watchlist station hasn't reached this deployment yet.
          </div>
        {:else if watchlist.kind === 'error'}
          <div class="myday-empty load-failed" role="alert">Couldn't load your watchlist.</div>
        {:else if watchlist.entries.length === 0}
          <div class="myday-empty">
            You haven't filed anything. Feedback you send from the
            Feedback button appears here, and stays until its outcome
            has been visible for a while.
          </div>
        {:else}
          {@const note = windowNote(watchlist.windowDays)}
          {@const live = watchlist.entries.filter((e) => !dismissing.has(e.card.id))}
          {@const track = watchlistTrack(live)}
          {#if note}
            <div class="watch-window">{note}</div>
          {/if}
          {#if track.placed}
            <!-- Cards standing at the stop they reached, rather than a
                 flat list (David, 2026-08-15: "show that more as job
                 cards moving through stations"). Needs the queue
                 envelope to carry steps, which this station's lens asks
                 for; a registry that predates that falls through to the
                 list below, same packets, just not placed. -->
            <div class="watch-track">
              {#each track.stops as stop (stop.key)}
                <div class="watch-stop">
                  <div class="watch-stop-head">
                    <span class="watch-stop-dot" class:lit={stop.entries.length > 0}></span>
                    <span class="watch-stop-label">{stop.label}</span>
                  </div>
                  {#each stop.entries as entry (entry.card.id)}
                    <div class="watch-stop-card">
                      <PacketCard card={entry.card} onDismiss={dismiss} />
                    </div>
                  {:else}
                    <p class="watch-stop-empty">—</p>
                  {/each}
                </div>
              {/each}
            </div>
            {#if track.offTrack.length > 0}
              <div class="watch-offtrack">
                <span class="watch-offtrack-h">Read, not taken up</span>
                {#each track.offTrack as entry (entry.card.id)}
                  <div class="watch-row">
                    <PacketCard card={entry.card} onDismiss={dismiss} />
                    {#if entry.outcome}
                      <span class="watch-outcome watch-{entry.outcome.tone}">
                        {entry.outcome.label}
                      </span>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          {:else}
          <div class="myday-jobs-list">
            {#each watchlist.entries.filter((e) => !dismissing.has(e.card.id)) as entry (entry.card.id)}
              <div class="watch-row">
                <PacketCard card={entry.card} onDismiss={dismiss} />
                {#if entry.outcome}
                  <!-- The terminal state IS the information this
                       section exists for, so it sits beside the card
                       rather than blending into the card's tag chips
                       (all --static by design). -->
                  <span class="watch-outcome watch-{entry.outcome.tone}">
                    {entry.outcome.label}
                  </span>
                {/if}
              </div>
            {/each}
          </div>
          {/if}
        {/if}
      </Section>

      <Section title="At a glance">
        <div class="me-stats">
          <div class="me-stat-card">
            <!-- Counts what the cards above actually show — filtered,
                 verdicts included. The unfiltered mine-only count
                 contradicted the page whenever a chip was active or a
                 verdict was waiting, and "—" is the truthful figure
                 while the queues are unknown. -->
            <div class="me-stat-num">
              {queues ? shown.verdicts.length + shown.mine.length : '—'}
            </div>
            <div class="me-stat-label">steps shown in your queues</div>
          </div>
        </div>
        <PasskeysPanel />
      </Section>
    </div>
  </div>

  {#if deciding}
    <DecideModal
      jobId={deciding.job_id}
      stepId={deciding.step.id}
      onClose={() => (deciding = null)}
      {onDecided}
    />
  {/if}
{/if}

<style>
  .recovery-observation {
    grid-column: 1 / -1;
    margin: 0;
    font-size: var(--font-size-sm, 0.875rem);
  }
  /* Protocol chips sit above the queues, not inside one, because they
     filter all three. Wraps rather than scrolls — the count grows with
     the number of protocols in flight, and a hidden chip is a filter
     nobody knows they have. */
  .myday-protocols {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin: 4px 0 18px;
  }

  /* Packet card + claim button side by side; the card takes the row. */
  .myday-grab-row {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 8px;
    align-items: center;
  }

  .myday-claim-btn,
  .myday-retry-btn {
    margin-left: auto;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 10px;
    border: 1px solid var(--accent);
    color: var(--accent);
    background: transparent;
    border-radius: 4px;
    cursor: pointer;
  }
  .myday-claim-btn:hover,
  .myday-retry-btn:hover {
    background: var(--accent);
    color: var(--on-band);
  }
  /* Fetch failure is words, never a mimed empty queue. The stale note
     rides above a kept last-good view; the fetch-error block stands in
     for queues the page never got. Both wear the shared failure marker
     (sweep c3e4edcc), which draws the rail, the card and the ink; these
     rules only lay the words out beside their button. */
  .myday-stale-note {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 13px;
    margin: 0 0 12px 0;
  }
  .myday-note-dismiss {
    font-size: 11px;
    font-weight: 600;
    padding: 2px 10px;
    border: 1px solid var(--border);
    color: inherit;
    background: transparent;
    border-radius: 4px;
    cursor: pointer;
  }
  .myday-fetch-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    font-size: 13px;
  }
  .myday-claim-note {
    padding: 8px 12px;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: 6px;
    font-size: 13px;
    margin: 0 0 12px 0;
  }
  .myday-inflight-note {
    margin-top: 8px;
    font-size: 12px;
    color: var(--text-dim);
  }

  /* Card + outcome side by side, the same shape the claim row uses. */
  /* Cards standing at the stop they reached. Same five stops the
     guest track uses — one definition in packetTrack.ts — but rendered
     with the real PacketCard, because an operator reading their own
     watchlist wants the packet's protocol and provenance, not a
     visitor's simplified card. */
  .watch-track {
    display: grid;
    grid-auto-flow: column;
    /* 150, not 180: five stops plus gaps have to fit the section's
       width or the last card is clipped at the scroll boundary and
       reads as broken rather than as scrollable. PacketCard shrinks
       to its container (min-width: 0), so narrower columns cost
       ellipsis on the title, not a cut card. */
    grid-auto-columns: minmax(150px, 1fr);
    gap: 10px;
    overflow-x: auto;
    padding-bottom: 6px;
  }
  .watch-stop-head {
    display: flex;
    align-items: center;
    gap: 7px;
    padding-bottom: 8px;
    border-bottom: 1px solid var(--hairline);
    margin-bottom: 10px;
  }
  /* Lit only where something is standing. */
  .watch-stop-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--hairline);
    flex: 0 0 auto;
  }
  .watch-stop-dot.lit {
    background: var(--signal);
  }
  .watch-stop-label {
    font-size: 12px;
    line-height: 1.3;
    color: var(--fog);
  }
  .watch-stop-card {
    margin-bottom: 8px;
  }
  .watch-stop-empty {
    color: var(--static);
    margin: 0;
    font-size: 13px;
  }
  /* Off the track, not off the board: a packet we read and turned down
     is an answer the filer is owed, and burying it would make the
     track a scoreboard. */
  .watch-offtrack {
    margin-top: 16px;
    padding-top: 12px;
    border-top: 1px solid var(--hairline);
  }
  .watch-offtrack-h {
    display: block;
    font-family: var(--font-mono);
    font-size: 11px;
    letter-spacing: var(--ls-nav);
    text-transform: uppercase;
    color: var(--static);
    margin-bottom: 8px;
  }
  .watch-row {
    /* Card, then its outcome chip. The dismiss × now lives inside the
       card itself (PacketCard's opt-in onDismiss), so it rides along
       wherever the card is drawn — the flat list here, the track's
       stop cards, and the off-track rows alike — instead of being a
       sibling only this one list carried. */
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 8px;
    align-items: center;
  }
  .watch-window {
    font-size: 12px;
    color: var(--static);
    margin: 0 0 8px 0;
  }
  /* Mono + caps, matching the packet card's own chip treatment; only
     the color changes, and only to a declared status token. */
  .myday-verdict-row {
    grid-template-columns: 1fr auto auto;
  }
  /* A verdict's age, in the receiving yard's bands: quiet while fresh,
     warn past 3 days, err past 14 — crossing a threshold changes how
     the row reads, not only the number on it (3bc896be q2). */
  .myday-age {
    font-family: var(--font-mono);
    font-size: 10px;
    letter-spacing: var(--ls-label);
    text-transform: uppercase;
    white-space: nowrap;
    color: var(--static);
  }
  .myday-age-aging {
    color: var(--warn);
  }
  .myday-age-stale {
    color: var(--err);
    font-weight: 600;
  }
  .watch-outcome {
    font-family: var(--font-mono);
    font-size: 10px;
    letter-spacing: var(--ls-label);
    text-transform: uppercase;
    padding: 1px 6px;
    border: 1px solid currentColor;
    white-space: nowrap;
  }
  .watch-ok {
    color: var(--ok);
  }
  .watch-warn {
    color: var(--warn);
  }
  .watch-static {
    color: var(--static);
  }
</style>
