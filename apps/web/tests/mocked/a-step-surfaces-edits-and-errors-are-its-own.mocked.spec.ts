// Backlog 59b3de0b (review 2233667d of car bd688b87), with 14f4a98c and
// b80ea815 (2026-12-01). The job page reuses one step surface for every
// step the rail selects, and the generic one kept its edits, its notes
// and its refusal on the instance instead of on the step:
//
//   - every Save, Start and Complete re-sent the notes the page was drawn
//     with, so a page left open reverted a newer notes write and credited
//     the operator with it;
//   - an edit not yet saved on step A was sent to step B when the rail
//     moved on, a key B does not declare included — an edit nobody could
//     see; and a save still in flight marked A's answers as what B's
//     record held, and Start then claimed B for a click aimed at A;
//   - a refusal was cleared by the re-read that follows it, or drawn
//     under the step now shown, or lost with the surface that held it.
//
// The mocks below are the server: three steps whose rows the doors really
// change, so a write the page should not have made shows up as a changed
// row, not only as a request.

import { expect, test, type Locator, type Page, type Route } from './_test';
import { answerRead, recordPageRequests } from './_helpers';
import { serveCompletionCheck, servePeopleRows } from './_smokeMocks';

const JOB_ID = 'job-own-edits-1';

const OPERATOR = {
  id: 'emp-001', name: 'David', email: 'd@a', role: 'platform-admin',
  department: 'it', hire_date: '2023-01-01', status: 'active', location: 'loc-hq',
  employment_type: 'full-time', skills: [], certifications: [],
};

const json = (r: Route, b: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });

type Step = {
  id: string; status: string; assignee_id: string | null; notes: string | null;
  metadata: Record<string, unknown>;
} & Record<string, unknown>;
/// One request the PAGE made to a step (another writer's are not kept).
type Write = { step: string; door: string; body: Record<string, unknown> };
type Server = { step: (id: string) => Step; writes: Write[]; release: () => void; begins: number };

/// `hold`: the first merge to `at` (s1) waits until the test lets it go.
/// `refuse`: it is then refused. `humanOnly`: s1 completes on a passkey, and the
/// gateway refuses to begin the ceremony.
type Opts = { at?: string; hold?: boolean; refuse?: boolean; humanOnly?: boolean };

async function server(page: Page, opts: Opts = {}): Promise<Server> {
  await recordPageRequests(page);
  const mk = (id: string, title: string, order: number, over: Record<string, unknown>): Step => ({
    id, job_id: JOB_ID, kind: 'task', title, status: 'ready', assignee_id: null,
    sort_order: order, blocked_by: [], sign_offs_required: [], sign_offs: [],
    completed_on: null, notes: null, metadata: {}, fields: [], ...over,
  });
  const steps: Step[] = [
    mk('s1', 'review the finding', 0, {
      notes: 'the notes as first drawn',
      metadata: { finding: 'first finding', ...(opts.humanOnly ? { human_only: true } : {}) },
      fields: [
        { name: 'finding', field_type: 'string' },
        { name: 'only_on_one', field_type: 'string' },
      ],
    }),
    mk('s2', 'review the repair', 1, {
      notes: 'the second step\'s notes',
      metadata: { finding: 'second finding' },
      fields: [{ name: 'finding', field_type: 'string' }],
    }),
    mk('s3', 'approve the repair', 2, { kind: 'sign-off' }),
  ];
  let release: () => void = () => {};
  const held = new Promise<void>((r) => {
    release = r;
  });
  const s: Server = {
    step: (id) => steps.find((x) => x.id === id)!,
    writes: [],
    release: () => release(),
    begins: 0,
  };

  await page.route('**/api/**', (r) => json(r, []));
  await serveCompletionCheck(page);
  await page.route(/\/api\/jobs\/live$/, (r) =>
    json(r, { counts: {}, open_total: 0, recent: [], sim_clock: {} }));
  await page.route(new RegExp(`/api/jobs/${JOB_ID}$`), (r) => json(r, {
    id: JOB_ID, kind: 'review-a-finding', title: 'A finding',
    status: 'open', opened_on: '2026-12-01', due_on: null, closed_on: null,
    owner_id: OPERATOR.id, priority: 'standard', simulated: false, tags: [],
    subject: { subject_kind: 'custom', id: 'finding-1' }, metadata: {},
    steps: structuredClone(steps),
  }));
  await page.route(/\/api\/jobs\/step-types$/, (r) => json(r, [
    { kind: 'task', label: 'Task', category: 'generic', ux: 'inline', description: '' },
    { kind: 'sign-off', label: 'Sign-off', category: 'approval', ux: 'inline',
      description: '', surface: 'approval' },
  ]));
  await page.route(/\/api\/people$/, (r) => json(r, [OPERATOR]));
  await servePeopleRows(page, [OPERATOR]);
  await page.route(/\/api\/session$/, (r) =>
    json(r, { username: 'david', employee_id: OPERATOR.id, role: OPERATOR.role }));
  await page.route(/\/api\/auth\/passkey\/assert\/begin$/, (r) => {
    s.begins += 1;
    return json(r, { error: 'this step changed since it was shown' }, 412);
  });
  const doors = new RegExp(`/api/jobs/${JOB_ID}/steps/(s1|s2|s3)(/metadata|/claim)?(\\?.*)?$`);
  let waited = false;
  await page.route(doors, async (r) => {
    const req = r.request();
    const m = doors.exec(req.url());
    const step = s.step(m?.[1] ?? '');
    const door = m?.[2] ?? '';
    const body = (req.postData() ? req.postDataJSON() : {}) as Record<string, unknown>;
    if (!req.headers()['x-test-writer']) {
      s.writes.push({ step: step.id, door, body });
      if (step.id === (opts.at ?? 's1') && door === '/metadata' && !waited) {
        waited = true;
        if (opts.hold) await held;
        if (opts.refuse) return json(r, { error: 'the server refused it' }, 403);
      }
    }
    if (door === '/metadata') {
      for (const [k, v] of Object.entries(body)) {
        if (v === null) delete step.metadata[k];
        else step.metadata[k] = v;
      }
      return json(r, step);
    }
    if (door === '/claim') {
      step.status = 'active';
      step.assignee_id = OPERATOR.id;
      return json(r, step);
    }
    if (body['status'] === 'completed') {
      if (step.metadata['human_only'] === true) {
        return json(r, { error: 'presence', required: 'presence', produced: 'session',
          human_only: true }, 422);
      }
      step.status = 'completed';
    }
    if ('notes' in body) step.notes = body['notes'] as string | null;
    return json(r, step);
  });
  return s;
}

/// Another writer changes s1 after the page was drawn. The page is not
/// told: it is a page left open.
async function otherWriter(page: Page, door: '' | '/metadata', body: Record<string, unknown>): Promise<void> {
  const status = await page.evaluate(async ([job, path, sent]) => {
    const r = await fetch(`/api/jobs/${job}/steps/s1${path}`, {
      method: path === '' ? 'PUT' : 'PATCH',
      headers: { 'content-type': 'application/json', 'x-test-writer': 'reviewer' },
      body: JSON.stringify(sent),
    });
    return r.status;
  }, [JOB_ID, door, body] as const);
  expect(status).toBe(200);
}

const titled = (page: Page): Locator => page.locator('.sg-detail h3');
const notesBox = (page: Page): Locator => page.locator('.sg-detail textarea[id^="notes-"]');
const fieldBox = (page: Page, name: string): Locator =>
  page.locator(`.sg-detail [data-field="${name}"] textarea`);
const press = (page: Page, name: string): Promise<void> =>
  page.locator('.sg-detail').getByRole('button', { name, exact: true }).click();
const refusal = (page: Page): Locator => page.locator('.sg-detail .step-write-error');

async function open(page: Page): Promise<void> {
  await page.goto(`/ux/jobs/${JOB_ID}`);
  await expect(titled(page)).toHaveText('review the finding');
}
async function rail(page: Page, title: string): Promise<void> {
  await page.locator('.sg-rail .rail-row', { hasText: title }).click();
  await expect(titled(page)).toHaveText(title);
}

/// Every notes value the page sent, whichever step it sent it to.
const notesSent = (s: Server): unknown[] =>
  s.writes.filter((w) => 'notes' in w.body).map((w) => w.body['notes']);
const sentTo = (s: Server, step: string): Write[] => s.writes.filter((w) => w.step === step);

test('a page left open does not revert notes another writer changed', async ({ page }) => {
  const s = await server(page);
  await open(page);
  await expect(notesBox(page)).toHaveValue('the notes as first drawn');

  await otherWriter(page, '', { notes: 'the reviewer\'s newer notes' });
  await press(page, 'Start');

  await expect.poll(() => s.step('s1').status).toBe('active');
  expect(notesSent(s), 'the page sent no notes the operator did not edit').toEqual([]);
  expect(s.step('s1').notes).toBe('the reviewer\'s newer notes');
  // Nothing was edited, so Start is the claim and nothing else.
  expect(sentTo(s, 's1').map((w) => w.door)).toEqual(['/claim']);
  // The re-read puts the record's notes in the untouched box.
  await expect(notesBox(page)).toHaveValue('the reviewer\'s newer notes');
});

test('edited notes are sent once, and not again over a newer write', async ({ page }) => {
  const s = await server(page);
  await open(page);
  await notesBox(page).fill('what the operator saw');
  await press(page, 'Start');
  await expect(page.locator('.sg-detail .step-status')).toHaveText('active');
  expect(s.step('s1').notes).toBe('what the operator saw');

  await otherWriter(page, '', { notes: 'the conductor\'s correction' });
  await press(page, 'Complete');

  await expect.poll(() => s.step('s1').status).toBe('completed');
  expect(notesSent(s)).toEqual(['what the operator saw']);
  expect(s.step('s1').notes).toBe('the conductor\'s correction');
});

test('a passkey Complete sends no notes the operator did not edit, and its refusal outlives the re-read', async ({ page }) => {
  const s = await server(page, { humanOnly: true });
  await open(page);
  await otherWriter(page, '', { notes: 'the reviewer\'s newer notes' });
  await fieldBox(page, 'finding').fill('checked by hand');
  await press(page, 'Complete');

  await expect.poll(() => s.begins).toBe(1);
  // The re-read has happened — the untouched notes box follows it — and
  // the refusal it used to clear still stands (14f4a98c).
  await expect(notesBox(page)).toHaveValue('the reviewer\'s newer notes');
  await expect(refusal(page)).toContainText('this step changed since it was shown');
  expect(notesSent(s)).toEqual([]);
  expect(s.step('s1').notes).toBe('the reviewer\'s newer notes');
});

test('an edit left on one step is not sent to the step the rail moves to', async ({ page }) => {
  const s = await server(page);
  await open(page);
  await fieldBox(page, 'finding').fill('meant for the first step');
  // s2 does not declare this key, so nothing on s2 would show it.
  await fieldBox(page, 'only_on_one').fill('a key the second step does not declare');
  await notesBox(page).fill('notes meant for the first step');
  await page.locator('#due-s1').fill('2026-12-24');

  await rail(page, 'review the repair');
  await expect(fieldBox(page, 'finding')).toHaveValue('second finding');
  await expect(notesBox(page)).toHaveValue('the second step\'s notes');
  await expect(page.locator('#due-s2')).toHaveValue('');
  await press(page, 'Start');

  await expect.poll(() => s.step('s2').status).toBe('active');
  expect(sentTo(s, 's2').map((w) => w.door)).toEqual(['/claim']);
  expect(s.step('s2').metadata).toEqual({ finding: 'second finding' });
  expect(s.step('s2').notes).toBe('the second step\'s notes');
  expect(sentTo(s, 's1')).toEqual([]);
});

test('a save in flight when the rail moves on finishes on its own step and leaves the next one\'s boxes alone', async ({ page }) => {
  const s = await server(page, { hold: true });
  await open(page);
  await fieldBox(page, 'finding').fill('the first step\'s answer');
  await press(page, 'Start');
  await expect.poll(() => s.writes.length).toBe(1);
  await rail(page, 'review the repair');
  s.release();
  // The gesture was aimed at s1, and s1 is what it claims.
  await expect.poll(() => s.writes.filter((w) => w.door === '/claim').map((w) => w.step)).toEqual(['s1']);

  // s2's untouched box still equals what its record holds, so Start on it
  // sends nothing.
  await press(page, 'Start');
  await expect.poll(() => s.step('s2').status).toBe('active');
  expect(sentTo(s, 's2').map((w) => w.door)).toEqual(['/claim']);
  expect(s.step('s2').metadata).toEqual({ finding: 'second finding' });
});

test('a save in flight across a switch away and back is not followed by a revert of itself', async ({ page }) => {
  const s = await server(page, { hold: true });
  await open(page);
  await fieldBox(page, 'finding').fill('the first step\'s answer');
  await press(page, 'Start');
  await expect.poll(() => s.writes.length).toBe(1);
  await rail(page, 'review the repair');
  await rail(page, 'review the finding');
  s.release();
  await expect(page.locator('.sg-detail .step-status')).toHaveText('active');
  await expect(fieldBox(page, 'finding')).toHaveValue('the first step\'s answer');
  await press(page, 'Complete');

  await expect.poll(() => s.step('s1').status).toBe('completed');
  expect(s.step('s1').metadata).toEqual({ finding: 'the first step\'s answer' });
  expect(sentTo(s, 's1').filter((w) => w.door === '/metadata').length).toBe(1);
});

for (const [next, kind] of [['review the repair', 'the same surface'], ['approve the repair', 'another surface']] as const) {
  test(`a refusal that arrives after the rail moved to ${kind} shows on its own step alone`, async ({ page }) => {
    const s = await server(page, { hold: true, refuse: true });
    await open(page);
    await fieldBox(page, 'finding').fill('the first step\'s answer');
    await press(page, 'Start');
    await expect.poll(() => s.writes.length).toBe(1);
    await rail(page, next);
    s.release();
    await answerRead(page, /\/steps\/s1\/metadata$/);
    await expect(refusal(page)).toHaveCount(0);

    await rail(page, 'review the finding');
    await expect(refusal(page)).toContainText('the server refused it');
    // Nothing of the refused gesture was claimed or sent elsewhere.
    expect(s.writes.map((w) => `${w.step}${w.door}`)).toEqual(['s1/metadata']);
  });
}

test('an approval refusal that arrives after the rail moved to another surface is there when it comes back', async ({ page }) => {
  const s = await server(page, { at: 's3', hold: true, refuse: true });
  await open(page);
  await rail(page, 'approve the repair');
  await press(page, 'Approve');
  await expect.poll(() => s.writes.length).toBe(1);
  // The generic surface replaces the approval surface, which is destroyed
  // with its gesture still in flight.
  await rail(page, 'review the finding');
  s.release();
  await answerRead(page, /\/steps\/s3\/metadata$/);
  await expect(refusal(page)).toHaveCount(0);

  await rail(page, 'approve the repair');
  await expect(refusal(page)).toContainText('the server refused it');
  expect(s.writes.map((w) => `${w.step}${w.door}`)).toEqual(['s3/metadata']);
});
