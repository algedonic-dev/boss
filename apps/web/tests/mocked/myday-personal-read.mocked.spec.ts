import { expect, test, type Page, type Route } from './_test';
import { servePeopleRows } from './_smokeMocks';
import { assignmentPage } from './_assignmentPage';

const EMP = { id: 'emp-david', name: 'David', email: 'd@a', role: 'platform-admin',
  department: 'it', hire_date: '2023-01-01', status: 'active', location: 'loc-hq',
  employment_type: 'full-time', skills: [], certifications: [] };
const decision = {
  job_id: 'reviewed-publication', job_title: 'Publish the reviewed tree', workflow: 'publish-to-github',
  subject_kind: 'custom', subject_id: 'mirror', priority: 'standard',
  step: { id: 'publication-approve', job_id: 'reviewed-publication', kind: 'sign-off',
    title: 'Approve publishing', status: 'ready', assignee_id: EMP.id,
    completion: 'human', decision_shaped: true, agent_takes: false, metadata: { human_only: true } },
};
const offers = Array.from({ length: 150 }, (_, n) => ({
  job_id: `agent-work-${n}`, job_title: `Agent work ${n}`, workflow: 'backlog-item',
  subject_kind: 'custom', subject_id: 'pipeline', priority: 'standard',
  step: { id: `agent-step-${n}`, job_id: `agent-work-${n}`, kind: 'task', title: 'Build',
    status: 'ready', assignee_id: null, completion: 'human', expected_executor: 'agent' },
}));
const measurement = {
  job_id: 'pending-measurement', job_title: 'Collect the instrument reading', workflow: 'maintenance-sweep',
  subject_kind: 'custom', subject_id: 'instrument', priority: 'standard',
  step: { id: 'measurement-step', job_id: 'pending-measurement', kind: 'task', title: 'Read instrument',
    status: 'ready', assignee_id: null, completion: 'agent', expected_executor: 'automation' },
};

async function mocks(page: Page, shared: 'ready' | 'failed' | 'pending', owned = false) {
  const waits = owned ? ['agent-claude', null].map((assignee, n) => ({
    job_id: `owned-car-${n}`, job_title: `Release waiting on your act ${n}`, workflow: 'ship-a-change',
    subject_kind: 'custom', subject_id: 'pipeline', priority: 'standard',
    owned_wait: { owner: EMP.id, on: `Publish reviewed release ${n}`, car: `owned-car-${n}` },
    step: { id: `owned-proof-${n}`, job_id: `owned-car-${n}`, kind: 'task', spec_slug: 'proven',
      title: 'Proven in production', status: 'ready', assignee_id: assignee, completion: 'external',
      metadata: { human_presentation: { ask: 'Prove this step', why_person: 'The step holder sees this',
        action: 'Open proof step', after: 'The proof ends', evidence: 'current-step' } } },
  })) : [];
  // A held car whose release is reserved for the viewer: its review step
  // stays the reviewer's (backlog ee9a627a).
  const reserved = owned ? [{
    job_id: 'reserved-car', job_title: 'Restart production Postgres', workflow: 'ship-a-change',
    subject_kind: 'custom', subject_id: 'pipeline', priority: 'standard',
    owned_wait: { owner: EMP.id, on: 'your release: RELEASE stands at a0a97f0c', car: 'reserved-car',
      release: { waits_on: 'release' } },
    step: { id: 'reserved-review', job_id: 'reserved-car', kind: 'task', spec_slug: 'review',
      title: 'Open for review', status: 'active', assignee_id: 'agent-claude-b', completion: 'human',
      agent_takes: true, metadata: { authority_role: EMP.role } },
  }] : [];
  let pending: Route | null = null;
  const json = (r: Route, body: unknown) => r.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
  await page.route('**/api/**', r => json(r, { data: [], total: 0 }));
  await servePeopleRows(page, [EMP]);
  await page.route(/\/api\/people$/, r => json(r, [EMP]));
  await page.route(/\/api\/session$/, r => json(r, { username: 'david', employee_id: EMP.id, role: EMP.role }));
  await page.route(/\/api\/jobs\/assignments/, r => {
    const url = new URL(r.request().url());
    if (url.searchParams.get('for') !== 'me') return json(r, { data: offers.slice(0, 100), total: 101, truncated: true });
    if (url.searchParams.get('held') === 'own') return json(r, assignmentPage(r.request().url(), [decision, ...waits, ...reserved]));
    if (shared === 'failed') return r.fulfill({ status: 503, body: 'shared unavailable' });
    if (shared === 'pending') { pending = r; return; }
    return json(r, assignmentPage(r.request().url(), [...offers, measurement, decision, ...waits, ...reserved]));
  });
  return { stop: async () => { if (pending) await pending.abort(); } };
}

test('a newer personal approval remains visible beyond the old role cap', async ({ page }) => {
  await mocks(page, 'ready');
  await page.goto('/me');
  await expect(page.locator('.myday-verdict-row')).toContainText('Publish the reviewed tree');
  const agents = page.getByRole('heading', { name: 'Waiting on an agent', exact: true }).locator('..');
  const automation = page.getByRole('heading', { name: 'Waiting on automation', exact: true }).locator('..');
  await expect(agents.getByText('Agent work 149', { exact: true })).toBeVisible();
  await expect(automation.getByText('Collect the instrument reading', { exact: true })).toBeVisible();
  await expect(agents.getByRole('button', { name: 'Claim' })).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Up for grabs', exact: true }).locator('..').locator('.myday-grab-row')).toHaveCount(0);
});

test('routed foreign and unassigned proof waits show the owners act beside their personal decision without offering a claim', async ({ page }) => {
  const writes: string[] = [];
  page.on('request', request => {
    if (request.url().includes('/api/jobs/') && request.method() !== 'GET') writes.push(request.method());
  });
  await mocks(page, 'failed', true);
  await page.goto('/me');
  await expect(page.locator('.myday-verdict-row')).toContainText('Publish the reviewed tree');
  const mine = page.getByRole('heading', { name: 'My queue', exact: true }).locator('..');
  await expect(mine.getByText('Release waiting on your act 0', { exact: true })).toBeVisible();
  await expect(mine.getByText('Release waiting on your act 1', { exact: true })).toBeVisible();
  await expect(mine.getByText('Waiting on your act: Publish reviewed release 0', { exact: true })).toBeVisible();
  await expect(mine.getByText('Waiting on your act: Publish reviewed release 1', { exact: true })).toBeVisible();
  await expect(mine.getByText('Restart production Postgres', { exact: true })).toBeVisible();
  await expect(mine.getByText('Waiting on your act: your release: RELEASE stands at a0a97f0c', { exact: true })).toBeVisible();
  await expect(mine.getByRole('button', { name: /claim|decide|complete|open proof step/i })).toHaveCount(0);
  await expect(page.getByRole('alert').filter({ hasText: 'Shared work could not be read in full' })).toBeVisible();
  expect(writes).toEqual([]);
});

test('a failed shared read cannot replace the personal approval with an empty day', async ({ page }) => {
  await mocks(page, 'failed');
  await page.goto('/me');
  await expect(page.locator('.myday-verdict-row')).toContainText('Publish the reviewed tree');
  await expect(page.getByRole('alert').filter({ hasText: 'Shared work could not be read in full' })).toBeVisible();
  await expect(page.getByText("Nothing on your role's queue needs a person.", { exact: true })).toHaveCount(0);
});

test('a shared read that has not answered does not hold the personal approval', async ({ page }) => {
  const world = await mocks(page, 'pending');
  await page.goto('/me');
  await expect(page.locator('.myday-verdict-row')).toContainText('Publish the reviewed tree');
  await expect(page.getByRole('status').filter({ hasText: 'Loading shared work' })).toBeVisible();
  await expect(page.getByText("Nothing on your role's queue needs a person.", { exact: true })).toHaveCount(0);
  await world.stop();
});
