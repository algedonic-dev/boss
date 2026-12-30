// emp-david released a held car's review STEP three times meaning to
// release the CAR (b09cabc8, 4ca585bc, e854359c; backlog d13c6642), each
// time taking off the review that would have let him. The step's page now
// offers the car's release, calls the other act a return, and says after
// either whether the car can board.

import { expect, test, type Page, type Route } from './_test';
import { servePeopleRows } from './_smokeMocks';

const CAR = 'car-held-1';
const RUN = '5eed5eed-0000-4000-8000-000000000001';
const HEAD = '1111111111111111111111111111111111111111';
const CARRIER = '7e0a5c09-0000-4000-8000-000000000002';
const HOLD = 'waits for its adversarial review';
const DAVID = {
  id: 'emp-001', name: 'David', email: 'd@a', role: 'platform-admin',
  department: 'it', hire_date: '2023-01-01', status: 'active', location: 'loc-hq',
  employment_type: 'full-time', skills: [], certifications: [],
};

const json = (r: Route, b: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });

type Server = {
  status: string;
  assignee: string | null;
  metadata: Record<string, unknown>;
  decision: Record<string, unknown>;
  releases: unknown[];
  landedIn: Readonly<{ carrier: string; refusal: string | null }> | null;
  closes: unknown[];
};

async function serve(page: Page, refuse?: string, legacy = false): Promise<Server> {
  const server: Server = {
    status: 'active',
    assignee: 'agent-claude-b',
    metadata: { hold: HOLD, hold_sha: HEAD, agent_run: RUN },
    decision: { review: RUN, verdict: 'release', reviewed_sha: HEAD, head: HEAD, releasable: true, refusal: null },
    releases: [],
    landedIn: null,
    closes: [],
  };
  const step = () => ({
    id: 's1', job_id: CAR, kind: 'task', title: 'Open for review', status: server.status,
    assignee_id: server.assignee, sort_order: 0, blocked_by: [], sign_offs_required: [],
    sign_offs: [], completed_on: null, metadata: server.metadata, notes: null,
    // A car opened before its steps carried slugs: the server finds its
    // review by title (`car::find_step`), and so must the page.
    ...(legacy ? {} : { spec_slug: 'review' }),
  });
  await page.route('**/api/**', (r) => json(r, []));
  await page.route(/\/api\/jobs\/live$/, (r) =>
    json(r, { counts: {}, open_total: 0, recent: [], sim_clock: {} }));
  await page.route(new RegExp(`/api/jobs/${CAR}$`), (r) => json(r, {
    id: CAR, kind: 'ship-a-change', title: 'A held car', status: 'open', opened_on: '2026-12-17',
    due_on: null, closed_on: null, owner_id: 'emp-001', priority: 'standard', simulated: false,
    tags: [], subject: { subject_kind: 'custom', id: 'bosspipeline' }, metadata: {}, steps: [step()],
  }));
  await page.route(/\/api\/jobs\/step-types$/, (r) => json(r, [
    { kind: 'task', label: 'Task', category: 'generic', ux: 'inline', description: '' },
  ]));
  await page.route(/\/api\/people$/, (r) => json(r, [DAVID]));
  await servePeopleRows(page, [DAVID]);
  await page.route(/\/api\/session$/, (r) =>
    json(r, { username: 'david', employee_id: DAVID.id, role: DAVID.role }));
  await page.route(/\/api\/yard\/status$/, (r) => json(r, {
    held_cars: 'hold' in server.metadata
      ? [{ id: CAR, title: 'A held car', branch: 'fix/x', parked_since: '', reason: HOLD, release: server.decision, landed_in: server.landedIn }]
      : [],
  }));
  await page.route(new RegExp(`/api/jobs/${CAR}/release$`), (r) => {
    server.releases.push(r.request().postDataJSON());
    if (refuse) return r.fulfill({ status: 409, body: refuse });
    server.metadata = { hold_sha: HEAD, agent_run: RUN, release: { by: DAVID.id, review: RUN, sha: HEAD } };
    return json(r, {});
  });
  await page.route(new RegExp(`/api/jobs/${CAR}/retire-twin$`), (r) => {
    server.closes.push(r.request().postDataJSON());
    if (refuse) return r.fulfill({ status: 409, body: refuse });
    server.status = 'skipped';
    server.metadata = { unfolded: { from: CARRIER } };
    return json(r, { car: CAR, carrier: CARRIER, outcome: 'landed-twin' });
  });
  await page.route(new RegExp(`/api/jobs/${CAR}/steps/s1(/metadata)?$`), (r) => {
    const body = r.request().postDataJSON() as Record<string, unknown>;
    if (r.request().method() === 'PATCH') {
      const { agent_run: _cleared, ...kept } = server.metadata;
      server.metadata = { ...kept, released: body['released'] };
      server.decision = {
        review: null, verdict: null, head: HEAD, releasable: false,
        refusal: `verdict RELEASE by run ${RUN} at 11111111 was detached by a step release by emp-001`,
      };
    } else {
      server.status = 'ready';
      server.assignee = null;
    }
    return r.fulfill({ status: 204, body: '' });
  });
  await page.route(new RegExp(`/api/jobs/${CAR}/steps$`), (r) => json(r, [step()]));
  return server;
}

test('the car is released from its review step, which then says it can board', async ({ page }) => {
  const server = await serve(page);
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await expect(car).toContainText('held and cannot board');
  await expect(car).toContainText('RELEASE at 11111111');
  await car.getByRole('button', { name: 'Release the car' }).click();
  await expect(car).toContainText('Release car fix/x on review 5eed5eed');
  expect(server.releases).toEqual([]);
  await car.getByRole('button', { name: 'Confirm release' }).click();
  await expect(car).toContainText('This car is released by emp-001, on review 5eed5eed');
  await expect(car).toContainText('it can board');
  expect(server.releases).toEqual([{ review: RUN, hold: { reason: HOLD, sha: HEAD } }]);
});

test('a refused release says so and leaves the car held', async ({ page }) => {
  await serve(page, 'reserved for another');
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await car.getByRole('button', { name: 'Release the car' }).click();
  await car.getByRole('button', { name: 'Confirm release' }).click();
  await expect(car.getByRole('alert')).toContainText('The car was not released: HTTP 409 — reserved for another');
  await expect(car).toContainText('held and cannot board');
});

test('returning the step is named so, and the page then says the car is still held', async ({ page }) => {
  await serve(page);
  await page.goto(`/ux/jobs/${CAR}`);
  const surface = page.locator('.step-generic');
  await surface.getByText('Operator actions', { exact: true }).click();
  await expect(surface.getByRole('button', { name: /release/i })).toHaveCount(0);
  let asked = '';
  page.once('dialog', (d) => {
    asked = d.message();
    void d.accept('wrong reviewer');
  });
  await surface.getByRole('button', { name: 'Return this step' }).click();
  const car = page.getByTestId('held-car');
  await expect(car).toContainText('was detached by a step release by emp-001');
  await expect(car).toContainText('held and cannot board');
  await expect(car.getByRole('button')).toHaveCount(0);
  expect(asked).toContain('the car stays held');
});

// Review b10a6b8c F2: with no slug on its review step the page showed the
// old "Release this step" and no car release at all.
test('a car whose review step carries no slug offers the same two acts', async ({ page }) => {
  await serve(page, undefined, true);
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await expect(car).toContainText('held and cannot board');
  await expect(car.getByRole('button', { name: 'Release the car' })).toBeVisible();
  await page.goto(`/ux/jobs/${CAR}`);
  const surface = page.locator('.step-generic');
  await surface.getByText('Operator actions', { exact: true }).click();
  await expect(surface.getByRole('button', { name: 'Return this step' })).toBeVisible();
  await expect(surface.getByRole('button', { name: /release/i })).toHaveCount(0);
});

// Backlog 36845335: car 4ca585bc's work had landed inside car 7e0a5c09, and
// its page asked David for a RELEASE, which would have boarded an empty
// change. It offers the close instead, with no review needed.
test('a car whose work landed inside another is closed from its page, not released', async ({ page }) => {
  const server = await serve(page);
  server.landedIn = { carrier: CARRIER, refusal: null };
  server.decision = { review: null, verdict: null, head: HEAD, releasable: false, refusal: 'close it instead' };
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await expect(car).toContainText('it landed inside car 7e0a5c09');
  await expect(car.getByRole('button', { name: /release/i })).toHaveCount(0);
  await car.getByRole('button', { name: 'Close the car' }).click();
  expect(server.closes).toEqual([]);
  await car.getByRole('button', { name: 'Confirm close' }).click();
  await expect(car).toHaveCount(0);
  expect(server.closes).toEqual([{ carrier: CARRIER }]);
  expect(server.releases).toEqual([]);
});

test('a close this viewer may not make names why and offers no button', async ({ page }) => {
  const server = await serve(page);
  server.landedIn = { carrier: CARRIER, refusal: 'its release is reserved for emp-david' };
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await expect(car).toContainText('You cannot close it: its release is reserved for emp-david');
  await expect(car.getByRole('button')).toHaveCount(0);
});

test('a refused close says so and leaves the car held', async ({ page }) => {
  const server = await serve(page, 'its fold changed');
  server.landedIn = { carrier: CARRIER, refusal: null };
  await page.goto(`/ux/jobs/${CAR}/steps/s1`);
  const car = page.getByTestId('held-car');
  await car.getByRole('button', { name: 'Close the car' }).click();
  await car.getByRole('button', { name: 'Confirm close' }).click();
  await expect(car.getByRole('alert')).toContainText('The car was not closed: HTTP 409 — its fold changed');
  await expect(car).toContainText('held and cannot board');
});
