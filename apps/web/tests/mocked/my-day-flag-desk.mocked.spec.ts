import { expect, test, type Page, type Route } from './_test';
import { servePeopleRows } from './_smokeMocks';

// My Day's flag desk with flags on it (backlog 0b17b211, 23349af5,
// 33a6d535). Until these, no spec mounted the desk with a row, so the
// gate never ran its answer path: words typed beside an approval were
// dropped, the receipt left with its row, and a lost reply read as "Not
// recorded". Led by the probes of landed review c518a3c9.

const EMP = { id: 'emp-david', name: 'David', email: 'd@a', role: 'platform-admin',
  department: 'it', hire_date: '2023-01-01', status: 'active', location: 'loc-hq',
  employment_type: 'full-time', skills: [], certifications: [] };

const DECISION = 'decision_20261214T103000Z_emp-david';
const NONE = 'No job has flagged a decision for you.';

type Row = { job_id: string } & Record<string, unknown>;
const flagged = (n: number, flag: Record<string, unknown> = {}): Row => ({
  job_id: `job-${n}`, job_kind: 'backlog-item', job_title: `Flagged job ${n}`, job_status: 'open',
  age_seconds: 7200, routed: { by: 'fallback', seated_at: null, walked_from: 'engineering' },
  flag: { id: `f${n}`, question: `Question ${n}?`, context_md: `Context ${n}`, proposal: `Proposal ${n}`,
    why: null, flagged_by: 'agent-claude', at: '2026-12-14T04:00:00Z', station: null, ...flag },
});

type World = {
  rows: Row[];
  deskFails: boolean;
  deskReads: number;
  posts: { path: string; body: string | null }[];
  /// What the answer door does with a POST; null accepts it.
  onPost: ((route: Route, jobId: string) => Promise<void>) | null;
};

const json = (r: Route, body: unknown, status = 200) =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

function accept(w: World, r: Route, jobId: string): Promise<void> {
  w.rows = w.rows.filter(x => x.job_id !== jobId);
  return json(r, { job_id: jobId, decision_key: DECISION });
}

async function openDesk(page: Page, rows: Row[]): Promise<World> {
  const w: World = { rows, deskFails: false, deskReads: 0, posts: [], onPost: null };
  await page.route('**/api/**', r => json(r, { data: [], total: 0 }));
  await servePeopleRows(page, [EMP]);
  await page.route(/\/api\/people$/, r => json(r, [EMP]));
  await page.route(/\/api\/session$/, r => json(r, { username: 'david', employee_id: EMP.id, role: EMP.role }));
  await page.route(/\/api\/flags\/desk\//, r => {
    w.deskReads++;
    return w.deskFails
      ? json(r, { error: 'the flag desk cannot be computed: the station tree: timeout' }, 503)
      : json(r, { person: EMP.id, read_at: 'x', count: w.rows.length, flags: w.rows, unreadable_jobs: [] });
  });
  await page.route(/\/api\/jobs\/[^/]+\/flags\/[^/]+\/answer$/, r => {
    const path = new URL(r.request().url()).pathname;
    const jobId = path.split('/')[3]!;
    w.posts.push({ path, body: r.request().postData() });
    return w.onPost ? w.onPost(r, jobId) : accept(w, r, jobId);
  });
  await page.goto('/me');
  await expect(section(page)).toBeVisible();
  return w;
}

const section = (page: Page) =>
  page.getByRole('heading', { name: 'Flagged for your decision', exact: true }).locator('..');
const row = (page: Page, n: number) => page.getByRole('article', { name: `Question ${n}?`, exact: true });
const press = (page: Page, n: number, name: string) => row(page, n).getByRole('button', { name, exact: true });

const APPROVE = 'Approve the proposal';

test('an approval with words in the box sends nothing, keeps the words and offers choose or reply', async ({ page }) => {
  const w = await openDesk(page, [flagged(1)]);
  const typed = 'yes, but only after the backup is verified';
  const box = row(page, 1).getByRole('textbox');
  await box.fill(typed);
  await press(page, 1, APPROVE).click();
  await expect(row(page, 1)).toContainText(
    'Nothing was sent. An approval carries no words. To send yours, press Choose this instead or Reply.',
  );
  await expect(box).toHaveValue(typed);
  expect(w.posts).toEqual([]);

  // The way out it offers works, and carries the words.
  await press(page, 1, 'Reply').click();
  await expect(row(page, 1)).toHaveCount(0);
  expect(w.posts).toEqual([
    { path: '/api/jobs/job-1/flags/f1/answer', body: JSON.stringify({ kind: 'reply', text: typed }) },
  ]);
});

test('the receipt stays on the page after its row leaves', async ({ page }) => {
  const w = await openDesk(page, [flagged(1), flagged(2)]);
  await press(page, 1, APPROVE).click();
  await expect(row(page, 1)).toHaveCount(0);
  await expect(row(page, 2)).toBeVisible();
  await expect(section(page).getByText(`Recorded as ${DECISION}.`)).toBeVisible();
  await expect(section(page).getByRole('link', { name: 'Flagged job 1', exact: true })).toHaveAttribute(
    'href', /job-1$/,
  );
  expect(w.posts).toEqual([{ path: '/api/jobs/job-1/flags/f1/answer', body: '{"kind":"approve"}' }]);

  // The last row leaving keeps both receipts.
  await press(page, 2, APPROVE).click();
  await expect(section(page).getByText(NONE)).toBeVisible();
  await expect(section(page).getByText(`Recorded as ${DECISION}.`)).toHaveCount(2);
});

test('a failed re-read keeps the receipt, the other rows and the words in them', async ({ page }) => {
  const w = await openDesk(page, [flagged(1), flagged(2)]);
  await row(page, 2).getByRole('textbox').fill('half a thought');
  w.deskFails = true;
  await press(page, 1, APPROVE).click();
  await expect(section(page).getByRole('alert')).toContainText('the station tree: timeout');
  await expect(section(page).getByText(`Recorded as ${DECISION}.`)).toBeVisible();
  // Answered, and still drawn off the last good read: not pressable again.
  await expect(press(page, 1, APPROVE)).toBeDisabled();
  await expect(row(page, 2).getByRole('textbox')).toHaveValue('half a thought');

  w.deskFails = false;
  await section(page).getByRole('button', { name: 'Try again' }).click();
  await expect(row(page, 1)).toHaveCount(0);
  await expect(section(page).getByRole('alert')).toHaveCount(0);
  await expect(section(page).getByText(`Recorded as ${DECISION}.`)).toBeVisible();
  await expect(row(page, 2).getByRole('textbox')).toHaveValue('half a thought');
});

test('a lost reply is unknown and the desk is read again: the flag left', async ({ page }) => {
  const w = await openDesk(page, [flagged(1)]);
  // The server took the answer; only its reply was lost.
  w.onPost = async r => {
    w.rows = [];
    await r.abort('connectionreset');
  };
  await press(page, 1, APPROVE).click();
  await expect(row(page, 1)).toHaveCount(0);
  await expect(section(page)).toContainText('whether your answer was recorded is unknown');
  await expect(section(page)).toContainText('The flag has left your desk: the job shows what was recorded.');
  await expect(section(page)).not.toContainText(/not recorded/i);
  expect([w.deskReads, w.posts.length]).toEqual([2, 1]);
});

test('a lost reply is unknown and the desk is read again: the flag is still open', async ({ page }) => {
  const w = await openDesk(page, [flagged(1)]);
  w.onPost = r => r.abort('connectionreset');
  await row(page, 1).getByRole('textbox').fill('Hold both');
  await press(page, 1, 'Choose this instead').click();
  await expect(row(page, 1)).toContainText('The flag is still on your desk, so you can answer it again.');
  await expect(row(page, 1).getByRole('textbox')).toHaveValue('Hold both');
  expect(w.deskReads).toBe(2);

  w.onPost = null;
  await press(page, 1, 'Choose this instead').click();
  await expect(row(page, 1)).toHaveCount(0);
  await expect(section(page)).toContainText(`Recorded as ${DECISION}.`);
  await expect(section(page)).not.toContainText('unknown');
});

test('a flag someone else answered says so after its row leaves', async ({ page }) => {
  const w = await openDesk(page, [flagged(1)]);
  w.onPost = r => {
    w.rows = [];
    return json(r, { error: 'this flag was answered already' }, 409);
  };
  await press(page, 1, APPROVE).click();
  await expect(row(page, 1)).toHaveCount(0);
  await expect(section(page)).toContainText('Refused (HTTP 409): this flag was answered already');
});

test('every row with an answer in flight stays disabled', async ({ page }) => {
  const w = await openDesk(page, [flagged(1), flagged(2), flagged(3)]);
  const held: (() => void)[] = [];
  w.onPost = async (r, jobId) => {
    await new Promise<void>(release => held.push(release));
    await accept(w, r, jobId);
  };
  await press(page, 1, APPROVE).click();
  await expect(press(page, 1, APPROVE)).toBeDisabled();
  await press(page, 2, APPROVE).click();
  await expect(press(page, 2, APPROVE)).toBeDisabled();
  await expect.poll(() => held.length).toBe(2);
  await expect(press(page, 1, APPROVE)).toBeDisabled();
  await expect(press(page, 1, 'Reply')).toBeDisabled();
  await expect(press(page, 3, APPROVE)).toBeEnabled();

  // The second answer landing first frees neither.
  held[1]!();
  await expect(row(page, 2)).toHaveCount(0);
  await expect(press(page, 1, APPROVE)).toBeDisabled();
  held[0]!();
  await expect(row(page, 1)).toHaveCount(0);
  expect(w.posts.length).toBe(2);
});

test('a desk with an unreadable flag says unknown, never none', async ({ page }) => {
  const w = await openDesk(page, [flagged(1, { context_md: undefined }), { ...flagged(1), flag: { id: 'f9' } }]);
  await expect(section(page).getByRole('alert')).toHaveText(
    "1 job carries flags that couldn't be read: job-1. Whether a flag waits on you is unknown.",
  );
  await expect(section(page).getByText(NONE)).toHaveCount(0);
  expect(w.deskReads).toBe(1);
});

test('at phone width a long path wraps, wherever on the desk it is said', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  const long = `crates/core/boss-jobs/tests/${'a_car_with_no_editor_'.repeat(8)}.rs`;
  const w = await openDesk(page, [flagged(1)]);
  await expect(section(page).getByRole('article')).toHaveCount(1);
  // My Day is a little wider than a phone on its own account, so the
  // desk is held to the width the page has with nothing long on it.
  const widths = () =>
    section(page).evaluate(s => ({ page: document.documentElement.scrollWidth, desk: s.scrollWidth }));
  const short = await widths();

  const everywhere: Row = {
    ...flagged(2, { question: `Keep ${long}?`, context_md: `See ${long}`, proposal: `Delete ${long}`, why: long }),
    job_title: long,
  };
  w.rows = [everywhere, { ...flagged(3, { question: undefined }), job_id: long }];
  await page.reload();
  const card = section(page).getByRole('article');
  await expect(card).toHaveCount(1);
  await card.getByText('Context', { exact: true }).click();
  await expect(card.getByText(`See ${long}`)).toBeVisible();
  expect(await widths()).toEqual(short);

  // The receipt names the job by the same long title.
  await card.getByRole('button', { name: APPROVE, exact: true }).click();
  await expect(card).toHaveCount(0);
  await expect(section(page).getByRole('link', { name: long, exact: true })).toBeVisible();
  expect(await widths()).toEqual(short);
});
