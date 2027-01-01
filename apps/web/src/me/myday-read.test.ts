import { afterEach, expect, test } from 'bun:test';
import { assignmentPacket, fetchMyDay, type AssignmentRow } from './assignments';
import { assignmentPage } from '../../tests/mocked/_assignmentPage';

const originalFetch = globalThis.fetch;
afterEach(() => { globalThis.fetch = originalFetch; });

test.each([
  { state: 'waiting', until: '2099-01-08T00:00:00Z' },
  { state: 'elapsed', until: '2000-01-08T00:00:00Z' },
  { state: 'unknown', reason: 'the current instant was not observed' },
])('a verified recovery observation retains personal work: %j', recovery_window => {
  mock(url => page(url, [{ ...row('personal', 'me'), recovery_window } as AssignmentRow]));
  return fetchMyDay('me', 'brewer').then(result => {
    expect(result.kind).toBe('ready');
    if (result.kind === 'ready') expect(result.queues.verdicts).toHaveLength(1);
  });
});

test.each([
  { state: 'waiting', until: 'bad' }, { state: 'waiting' },
  { state: 'unknown', reason: null }, { state: 'unknown' },
  { state: 'unexpected', until: '2099-01-08T00:00:00Z' }, [], 'bad',
].map(recovery_window => ({ recovery_window })))('a malformed recovery explanation makes the read unknown: %j', ({ recovery_window }) => {
  mock(url => page(url, [{ ...row('personal', 'me'), recovery_window } as unknown as AssignmentRow]));
  return fetchMyDay('me', 'brewer').then(result => expect(result.kind).toBe('error'));
});

test('a legacy missing observation stays visible as unavailable', async () => {
  mock(url => page(url, [{ ...row('legacy', 'me'), recovery_window: undefined }]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts).toHaveLength(1);
  expect(assignmentPacket(result.queues.verdicts[0]!).branch).toContain('Recovery observation unavailable from this server');
});

test('a canonical extended-year recovery deadline remains readable', async () => {
  mock(url => page(url, [{ ...row('far', 'me'), recovery_window: { state: 'waiting', until: '+10000-01-07T00:00:00Z' } }]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
});

function row(id: string, assignee: string | null = null): AssignmentRow {
  return {
    job_id: id, job_title: id, workflow: 'approval', subject_kind: 'custom',
    subject_id: id, priority: 'standard',
    recovery_window: null,
    step: { id: `step-${id}`, job_id: id, kind: 'sign-off', title: 'Decide',
      status: 'ready', assignee_id: assignee, completion: 'human',
      decision_shaped: true, agent_takes: assignee === null },
  };
}

function page(url: URL, rows: readonly AssignmentRow[], options: {
  ids?: string[]; snapshot?: string;
} = {}) {
  const own = url.searchParams.get('held') === 'own';
  const offset = Number(url.searchParams.get('offset'));
  const limit = Number(url.searchParams.get('limit'));
  const data = rows.slice(offset, offset + limit);
  const more = offset + data.length < rows.length;
  return {
    data, total: rows.length, limit, offset, has_more: more,
    truncated: more || offset > 0, snapshot: options.snapshot ?? 'a'.repeat(64),
    for: { ids: options.ids ?? ['me'], roles: own ? [] : ['brewer'],
      ...(own ? { held: 'own' } : {}) },
  };
}

function mock(read: (url: URL) => unknown | Response) {
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const got = read(new URL(String(input), 'http://fixture'));
    return got instanceof Response ? got : new Response(JSON.stringify(got));
  }) as typeof fetch;
}

function ownedProof(assignee: string | null, owner = 'me') {
  const proof = row('owned-car', assignee);
  return { ...proof, workflow: 'ship-a-change',
    owned_wait: { owner, on: 'Publish the reviewed release', car: proof.job_id },
    step: { ...proof.step, kind: 'task', spec_slug: 'proven', completion: 'external',
      decision_shaped: false, agent_takes: false } };
}

// A held car's review stays its reviewer's; the release reserved for the
// viewer rides it under `owned_wait` (backlog ee9a627a).
function reservedRelease(owner = 'me', release: unknown = { waits_on: 'release' }) {
  const review = row('held-car', 'agent-reviewer');
  return { ...review, workflow: 'ship-a-change',
    owned_wait: { owner, on: 'your release: RELEASE stands at a0a97f0c', car: review.job_id, release },
    step: { ...review.step, kind: 'task', spec_slug: 'review', status: 'active', completion: 'human',
      decision_shaped: false, agent_takes: true } };
}

test('a release reserved for the viewer is in their queue and offers no action on the review', async () => {
  const car = reservedRelease();
  mock(url => page(url, [row('personal', 'me'), car]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.sharedError).toBeNull();
  // "My queue" draws a packet card alone: Decide rides verdicts and
  // Claim rides up-for-grabs, so the row must be in neither.
  expect(result.queues.mine).toEqual([car]);
  expect(result.queues.verdicts.map(r => r.job_id)).toEqual(['personal']);
  expect(result.queues.upForGrabs).toHaveLength(0);
  expect(result.queues.inFlightElsewhere).toHaveLength(0);
  const card = assignmentPacket(car);
  expect(card.id).toBe('held-car');
  expect(card.branch).toBe('Waiting on your act: your release: RELEASE stands at a0a97f0c');
});

test.each([reservedRelease('someone-else'), reservedRelease('me', null), reservedRelease('me', 'release')])(
  'a peer review without the viewers own release still fails the personal read: %j', async car => {
    mock(url => page(url, [car]));
    expect((await fetchMyDay('me', 'brewer')).kind).toBe('error');
  });

test.each(['agent-claude', null])('a routed owned wait keeps the personal decision visible with assignee %s', async assignee => {
  const proof = ownedProof(assignee, 'canonical-agent');
  mock(url => page(url, [row('personal', 'me'), proof], { ids: ['me', 'canonical-agent'] }));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.sharedError).toBeNull();
  expect(result.queues.verdicts.map(r => r.job_id)).toEqual(['personal']);
  expect(result.queues.mine).toEqual([proof]);
  expect(result.queues.mine[0]!.step.assignee_id).toBe(assignee);
  expect(result.queues.upForGrabs).toHaveLength(0);
  expect(result.queues.notMineToDo).toHaveLength(0);
  expect(result.queues.inFlightElsewhere).toHaveLength(0);
  expect(assignmentPacket(result.queues.mine[0]!).branch).toBe('Waiting on your act: Publish the reviewed release');
});

test.each([
  { owned_wait: { owner: 'someone-else', on: 'Publish', car: 'owned-car' } },
  { owned_wait: { owner: 'world', on: 'Publish', car: 'owned-car' } },
  { owned_wait: { owner: 'me', on: 'Publish', car: 'another-car' } },
  { owned_wait: { owner: 'me', on: '', car: 'owned-car' } },
  { owned_wait: { owner: 'me', on: '   ', car: 'owned-car' } },
  { owned_wait: { owner: 'me', on: '\u0085', car: 'owned-car' } },
  { owned_wait: { owner: 'me', on: [], car: 'owned-car' } },
  { owned_wait: null },
  { workflow: 'other-protocol' },
  { step: { ...ownedProof('agent-claude').step, spec_slug: 'review' } },
  { step: { ...ownedProof('agent-claude').step, status: 'active' } },
])('a malformed or unrelated owned-wait route is refused', async patch => {
  mock(url => page(url, [row('personal', 'me'), { ...ownedProof('agent-claude'), ...patch } as unknown as AssignmentRow]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('an unrelated foreign assignment cannot borrow a valid owned wait to pass the own read', async () => {
  mock(url => page(url, [row('personal', 'me'), ownedProof('agent-claude'), row('foreign', 'someone-else')]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('valid server wait text has no smaller client admission limit', async () => {
  const proof = ownedProof(null);
  const long = { ...proof, owned_wait: { ...proof.owned_wait, on: 'x'.repeat(1_048_577) } };
  mock(url => page(url, [long]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind === 'ready') expect(result.queues.mine[0]).toEqual(long);
});

test.each([
  { owner: 'the world', on: 'Publish the reviewed release' },
  { owner: 'canonical-agent', on: '\uFEFF' },
  { owner: '\uFEFF', on: 'Publish the reviewed release' },
])('canonical server strings retain their Rust meaning', async words => {
  const proof = ownedProof(null, words.owner);
  const routed = { ...proof, owned_wait: { ...proof.owned_wait, ...words } };
  mock(url => page(url, [routed], { ids: ['me', words.owner] }));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind === 'ready') expect(result.queues.mine).toEqual([routed]);
});

test('wait words on an actually assigned sibling step do not turn that step into an owned-wait route', async () => {
  const proof = ownedProof('agent-claude');
  const sibling = { ...proof, step: { ...row('owned-car', 'me').step,
    id: 'review-sibling', spec_slug: 'review', status: 'active' } };
  mock(url => page(url, [proof, sibling]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.mine).toEqual([proof]);
  expect(result.queues.verdicts).toEqual([sibling]);
  expect(assignmentPacket(sibling).branch).toBe('Decide');
});

test('a routed row does not bypass personal duplicate-step and page witnesses', async () => {
  for (const duplicate of [true, false]) {
    mock(url => {
      const body = page(url, duplicate ? [ownedProof(null), ownedProof(null)] : [ownedProof(null)]);
      return duplicate ? body : { ...body, total: 2, has_more: false };
    });
    expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
  }
});

test('the external assignment stub routes owned waits and aliases before paging without reassigning proof', () => {
  const foreign = ownedProof('agent-claude', 'alias');
  const unassigned = { ...ownedProof(null), job_id: 'null-car',
    owned_wait: { owner: 'me', on: 'Publish another release', car: 'null-car' },
    step: { ...ownedProof(null).step, id: 'null-proof', job_id: 'null-car' } };
  const otherOwners = { ...ownedProof('me', 'other-owner'), job_id: 'other-car',
    owned_wait: { owner: 'other-owner', on: 'Another owners act', car: 'other-car' },
    step: { ...ownedProof('me').step, id: 'other-proof', job_id: 'other-car' } };
  const decision = row('decision', 'alias');
  const rows = [decision, foreign, unassigned, otherOwners, row('unrelated', 'someone-else')];
  for (const own of [true, false]) {
    const body = assignmentPage(`http://fixture/?for=me&${own ? 'held=own&' : ''}limit=2&offset=0`, rows,
      { id: 'me', role: 'brewer', ids: ['me', 'alias'] });
    expect(body.data).toEqual([decision, foreign]);
    expect(body.total).toBe(own ? 3 : 4);
    expect(body.has_more).toBe(true);
    expect(body.for?.ids).toEqual(['me', 'alias']);
    expect(foreign.step.assignee_id).toBe('agent-claude');
    expect(unassigned.step.assignee_id).toBeNull();
  }
});

test('a personal verdict survives more than one page of shared agent work', async () => {
  const decision = row('newest-personal-decision', 'me');
  const offers = Array.from({ length: 1000 }, (_, n) => row(`agent-${n}`));
  const asked: URL[] = [];
  mock(url => {
    asked.push(url);
    if (url.searchParams.get('for') !== 'me') return { data: offers.slice(0, 100), total: 101, truncated: true };
    return page(url, url.searchParams.get('held') === 'own' ? [decision] : [...offers, decision]);
  });
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts.map(r => r.job_id)).toEqual(['newest-personal-decision']);
  expect(result.queues.notMineToDo).toHaveLength(1000);
  expect(result.queues.upForGrabs).toHaveLength(0);
  expect(asked.every(url => url.searchParams.get('for') === 'me')).toBe(true);
  expect(asked.some(url => url.searchParams.get('offset') === '1000')).toBe(true);
});

test('the canonical alias is personal without guessing an alias in the client', async () => {
  mock(url => page(url, [row('alias-decision', 'canonical-agent')], { ids: ['me', 'canonical-agent'] }));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind === 'ready') expect(result.queues.verdicts).toHaveLength(1);
});

test('a shared failure leaves the personal decision visible and says shared is unread', async () => {
  mock(url => url.searchParams.get('held') === 'own'
    ? page(url, [row('personal', 'me')]) : new Response('unavailable', { status: 503 }));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts).toHaveLength(1);
  expect('sharedError' in result && typeof result.sharedError === 'string').toBe(true);
});

test('a capped legacy response cannot claim the personal queue is empty', async () => {
  mock(() => ({ data: [], total: 101, truncated: true }));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('a different viewer is refused instead of this persons empty day', async () => {
  mock(url => page(url, [], { ids: ['someone-else'] }));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('shared snapshot drift does not render a mixed list as complete', async () => {
  const offers = Array.from({ length: 1001 }, (_, n) => row(`offer-${n}`));
  mock(url => page(url, url.searchParams.get('held') === 'own' ? [row('mine', 'me')] : offers,
    { snapshot: Number(url.searchParams.get('offset')) > 0 ? 'b'.repeat(64) : 'a'.repeat(64) }));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts).toHaveLength(1);
  expect(result.queues.notMineToDo).toHaveLength(0);
  expect('sharedError' in result && typeof result.sharedError === 'string').toBe(true);
});

test('repeated shared step identities are refused', async () => {
  mock(url => page(url, url.searchParams.get('held') === 'own' ? [row('mine', 'me')] : [row('same'), row('same')]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind === 'ready') expect('sharedError' in result && typeof result.sharedError === 'string').toBe(true);
});

test('complete personal decisions publish before a shared request that has not answered', async () => {
  let answerShared!: (response: Response) => void;
  let publishPersonal!: (ids: string[]) => void;
  const shared = new Promise<Response>(resolve => { answerShared = resolve; });
  const personal = new Promise<string[]>(resolve => { publishPersonal = resolve; });
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = new URL(String(input), 'http://fixture');
    return url.searchParams.get('held') === 'own'
      ? new Response(JSON.stringify(page(url, [row('mine', 'me')]))) : shared;
  }) as typeof fetch;
  const done = fetchMyDay('me', 'brewer', queues => publishPersonal(queues.verdicts.map(r => r.job_id)));
  const seen = await Promise.race([personal, new Promise(resolve => setTimeout(() => resolve('not published'), 100))]);
  const url = new URL('http://fixture/?for=me&limit=1000&offset=0');
  answerShared(new Response(JSON.stringify(page(url, []))));
  await done;
  expect(seen).toEqual(['mine']);
});

test.each([
  ['due_on', 42], ['due_on', '2026-02-31'], ['opened_on', 42],
  ['opened_on', 'not-a-date'], ['tags', 'not-an-array'], ['tags', [42]],
  ['simulated', 'false'], ['red_trains', '2'], ['red_trains', -1],
] as const)('a malformed optional %s cannot escape as a ready personal queue', async (key, value) => {
  mock(url => page(url, [{ ...row('mine', 'me'), [key]: value } as AssignmentRow]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('a malformed optional step slug is refused before rendering', async () => {
  const invalid = row('mine', 'me');
  mock(url => page(url, [{ ...invalid, step: { ...invalid.step, spec_slug: 42 } } as unknown as AssignmentRow]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('the declared executor separates analyst work from a human sign-off in shared work', async () => {
  const review = row('mirror-review');
  const approval = row('mirror-approval');
  const rows: AssignmentRow[] = [
    { ...review, step: { ...review.step, kind: 'checklist',
      agent_takes: undefined, expected_executor: 'agent' } },
    { ...approval, step: { ...approval.step, expected_executor: 'person' } },
  ];
  mock(url => page(url, url.searchParams.get('held') === 'own' ? [] : rows));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.upForGrabs.map(r => r.job_id)).toEqual(['mirror-approval']);
  expect(result.queues.notMineToDo.map(r => r.job_id)).toEqual(['mirror-review']);
});

test.each([
  ['completion', true], ['agent_takes', 'yes'], ['decision_shaped', 'yes'], ['expected_executor', 42],
] as const)('a malformed optional step %s stays unread', async (key, value) => {
  const invalid = row('mine', 'me');
  mock(url => page(url, [{ ...invalid, step: { ...invalid.step, [key]: value } } as unknown as AssignmentRow]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('unknown completion strings keep the conservative human fallback', async () => {
  const decision = row('mine', 'me');
  const offer = row('unknown');
  const completion = 'a-new-registry-contract';
  mock(url => page(url, url.searchParams.get('held') === 'own'
    ? [{ ...decision, step: { ...decision.step, completion } } as AssignmentRow]
    : [{ ...offer, step: { ...offer.step, completion, agent_takes: undefined } } as AssignmentRow]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts).toHaveLength(1);
  expect(result.queues.verdicts[0]!.step.completion).toBe(completion);
  expect(result.queues.upForGrabs).toHaveLength(1);
  expect(result.queues.notMineToDo).toHaveLength(0);
});

test('optional null and absent values remain unknown, with extensible strings and fields retained', async () => {
  const own = { ...row('mine', 'me'), due_on: null, opened_on: null,
    workflow: 'novel-workflow', priority: 'novel-priority', harmless_new_field: 'kept',
    step: { ...row('mine', 'me').step, kind: 'novel-step', decision_shaped: true,
      spec_slug: null, metadata: null, completion: null, agent_takes: null } } as unknown as AssignmentRow;
  mock(url => page(url, [own]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts[0]).toMatchObject(own);
});

// Car 2b-2b-1 of design 67f17da0 (2026-12-07): the next car serves the
// priority as a NUMBER (D1), and this read refused a row whose priority
// was not a non-empty string, so My Day would have read as failed the day
// it landed. A number 0..1000 is read; one outside it is refused.
test('a numeric priority is read, and one outside 0..1000 is refused', async () => {
  const numbered = { ...row('mine', 'me'), priority: 800 } as unknown as AssignmentRow;
  mock(url => page(url, [numbered]));
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.queues.verdicts[0]?.priority).toBe(800);
  mock(url => page(url, [{ ...numbered, priority: 1001 } as unknown as AssignmentRow]));
  expect((await fetchMyDay('me', 'brewer')).kind).toBe('error');
});

test('an absent full-queue held qualifier may also be null', async () => {
  mock(url => {
    const result = page(url, [row('mine', 'me')]);
    return url.searchParams.get('held') === 'own' ? result : { ...result, for: { ...result.for, held: null } };
  });
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind === 'ready') expect(result.sharedError).toBeNull();
});

test('harmless new viewer fields do not change the canonical identity between pages', async () => {
  const offers = Array.from({ length: 1001 }, (_, n) => row(`future-${n}`));
  mock(url => {
    const result = page(url, url.searchParams.get('held') === 'own' ? [row('mine', 'me')] : offers);
    return { ...result, for: { ...result.for, harmless_new_field: `display-${url.searchParams.get('offset')}` } };
  });
  const result = await fetchMyDay('me', 'brewer');
  expect(result.kind).toBe('ready');
  if (result.kind !== 'ready') return;
  expect(result.sharedError).toBeNull();
  expect(result.queues.notMineToDo).toHaveLength(1001);
});

test('generic dedup cannot present fewer assignments than the authoritative total as ready', async () => {
  const first = { ...row('first', 'me'), id: 'incidental-id' };
  const second = { ...row('second', 'me'), id: 'incidental-id' };
  mock(url => page(url, [first, second]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});

test('a JSON array cannot be coerced into a workable step status', async () => {
  const invalid = row('mine', 'me');
  mock(url => page(url, [{ ...invalid, step: { ...invalid.step, status: ['ready'] } } as unknown as AssignmentRow]));
  expect(await fetchMyDay('me', 'brewer')).toMatchObject({ kind: 'error', status: 0 });
});
