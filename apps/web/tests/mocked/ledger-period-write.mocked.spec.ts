import { readFile } from 'node:fs/promises';
import { expect, test, type Page } from './_test';

const script = await readFile(new URL('../../../../infra/step-plugins/ledger-period-write.js', import.meta.url), 'utf8');
// One wire shape is tested against the real Rust API and this browser.
const wire = JSON.parse(await readFile(new URL('../../../../crates/modules/boss-ledger/tests/fixtures/reopening-request.json', import.meta.url), 'utf8')) as Record<string, string>;
const jobId = wire.approval_job!;
const own = { id: 'write-step', kind: 'ledger-period-write', spec_slug: 'unlock', status: 'ready', metadata: { operation: 'reopen', approval_step: 'approve' } };
const approval = { id: wire.approval_step, kind: 'sign-off', spec_slug: 'approve', title: 'Review this lock', status: 'completed', metadata: {
  decision: 'approved', period_id: 'month', reason: wire.reason, locked_at: wire.locked_at, locked_checksum: wire.locked_checksum,
} };
const period = { id: 'month', kind: 'month', status: 'locked', starts_on: '2026-09-01', ends_on: '2026-09-30', locked_at: approval.metadata.locked_at, locked_checksum: approval.metadata.locked_checksum };

async function mountScript(page: Page, step: typeof own | { metadata: { operation: string; approval_step: string } }): Promise<void> {
  await page.goto('/__period_test');
  await page.evaluate(expectedKind => {
    const harness = window as unknown as {
      __boss_register_step_plugin: (kind: string, mount: unknown) => void;
      periodMount: unknown;
    };
    harness.__boss_register_step_plugin = (kind, mount) => { if (kind === expectedKind) harness.periodMount = mount; };
  }, own.kind);
  await page.addScriptTag({ content: script });
  await page.evaluate(({ step, jobId }) => {
    const harness = window as unknown as { periodMount: (container: HTMLElement, props: unknown) => void };
    harness.periodMount(document.body, { step, jobId, onUpdate: () => {} });
  }, { step, jobId });
}

async function mount(page: Page, changed: { pending?: boolean; stale?: boolean; year?: boolean } = {}): Promise<void> {
  await page.route('**/__period_test', route => route.fulfill({ contentType: 'text/html', body: '<!doctype html><body></body>' }));
  await page.route(`**/api/jobs/${jobId}`, route => route.fulfill({ json: { id: jobId, steps: [own, { ...approval, status: changed.pending ? 'ready' : 'completed' }] } }));
  await page.route('**/api/ledger/periods', route => route.fulfill({ json: [{ ...period, locked_checksum: changed.stale ? 'sha256:later' : period.locked_checksum, kind: changed.year ? 'year' : 'month' }] }));
  await mountScript(page, own);
}

test('the packet surface sends the signed decision and waits for the ledger event', async ({ page }) => {
  let posted: unknown;
  await page.route('**/api/ledger/periods/month/unlock', async route => {
    posted = route.request().postDataJSON();
    await route.fulfill({ json: { status: 'open' } });
  });
  await mount(page);
  await page.getByRole('button', { name: 'Reopen reviewed month' }).click();
  await expect(page.locator('body')).toContainText('This packet advances from its recorded ledger event.');
  expect(posted).toEqual(wire);
});

for (const [name, options] of [
  ['unapproved decision', { pending: true }], ['later lock', { stale: true }], ['fiscal year', { year: true }],
] as const) {
  test(`the packet surface refuses ${name}`, async ({ page }) => {
    await mount(page, options);
    await expect(page.locator('body')).toContainText('Period write unavailable:');
    await expect(page.getByRole('button')).toHaveCount(0);
  });
}

test('a ledger refusal stays visible and does not offer a blind repeat', async ({ page }) => {
  await page.route('**/api/ledger/periods/month/unlock', route => route.fulfill({ status: 409, body: 'approval is stale' }));
  await mount(page);
  await page.getByRole('button', { name: 'Reopen reviewed month' }).click();
  await expect(page.locator('body')).toContainText('HTTP 409: approval is stale');
  await expect(page.getByRole('button')).toBeDisabled();
});

test('a lost write response is unconfirmed rather than a claimed refusal', async ({ page }) => {
  await page.route('**/api/ledger/periods/month/unlock', route => route.abort('failed'));
  await mount(page);
  await page.getByRole('button', { name: 'Reopen reviewed month' }).click();
  await expect(page.locator('body')).toContainText('The period write was not confirmed:');
  await expect(page.getByRole('button')).toBeDisabled();
});

// The year's close names the signed step and nothing else: the ledger
// reads the entries again and compares them with what was signed.
const yearClose = { ...own, metadata: { operation: 'close', approval_step: 'approve' } };
const digest = `sha256:${'a'.repeat(64)}`;
// The two answers POST /close gives with HTTP 200 (periods.rs): the close
// it wrote, and the idempotent one, which writes nothing.
const closedNow = { status: 'locked', checksum: 'sha256:closed', fact_id: '0f000000-0000-4000-8000-00000000000f',
  revenue_closed_cents: 900, expense_closed_cents: 400, net_income_cents: 500, wip_variance_cents: 0, preview_digest: digest };
const closedBefore = { status: 'locked', checksum: 'sha256:closed', note: 'already closed' };

async function mountYear(page: Page, changed: { unsignedPreview?: boolean; month?: boolean; closed?: boolean } = {}): Promise<void> {
  await page.route('**/__period_test', route => route.fulfill({ contentType: 'text/html', body: '<!doctype html><body></body>' }));
  await page.route(`**/api/jobs/${jobId}`, route => route.fulfill({ json: { id: jobId, steps: [yearClose, { ...approval, metadata: {
    decision: 'approved', operation: 'ledger-year-close', period_id: 'year', preview_digest: changed.unsignedPreview ? '' : digest,
  } }] } }));
  await page.route('**/api/ledger/periods', route => route.fulfill({ json: [{ id: 'year', kind: changed.month ? 'month' : 'year',
    status: changed.closed ? 'locked' : 'open', starts_on: '2026-01-01', ends_on: '2026-12-31' }] }));
  await mountScript(page, yearClose);
}

test('the year is closed with its signed step and nothing typed', async ({ page }) => {
  let posted: unknown;
  await page.route('**/api/ledger/periods/year/close', async route => {
    posted = route.request().postDataJSON();
    await route.fulfill({ json: closedNow });
  });
  await mountYear(page);
  await expect(page.locator('body')).toContainText(digest);
  await page.getByRole('button', { name: 'Close reviewed year' }).click();
  await expect(page.locator('body')).toContainText('This packet advances from its recorded ledger event.');
  expect(posted).toEqual({ approval_job: jobId, approval_step: approval.id });
});

test('a year another packet closed first is said to be closed before, never by this write', async ({ page }) => {
  await page.route('**/api/ledger/periods/year/close', route => route.fulfill({ json: closedBefore }));
  await mountYear(page);
  await page.getByRole('button', { name: 'Close reviewed year' }).click();
  await expect(page.locator('body')).toContainText('Nothing was written: this year was already closed, with checksum sha256:closed.');
  await expect(page.locator('body')).not.toContainText('accepted the write');
  await expect(page.getByRole('button')).toBeDisabled();
});

for (const [name, answer] of [
  ['no fact', { ...closedNow, fact_id: undefined }], ['no digest', { ...closedNow, preview_digest: undefined }],
  ['another preview', { ...closedNow, preview_digest: `sha256:${'b'.repeat(64)}` }], ['no checksum', { ...closedBefore, checksum: undefined }],
] as const) {
  test(`a close answered with ${name} is unconfirmed`, async ({ page }) => {
    await page.route('**/api/ledger/periods/year/close', route => route.fulfill({ json: answer }));
    await mountYear(page);
    await page.getByRole('button', { name: 'Close reviewed year' }).click();
    await expect(page.locator('body')).toContainText('The period write was not confirmed: Error: The ledger returned no matching receipt');
    await expect(page.locator('body')).not.toContainText('accepted the write');
    await expect(page.getByRole('button')).toBeDisabled();
  });
}

for (const [name, options] of [
  ['a signature over no preview', { unsignedPreview: true }], ['a month', { month: true }], ['a closed year', { closed: true }],
] as const) {
  test(`the year close refuses ${name}`, async ({ page }) => {
    await mountYear(page, options);
    await expect(page.locator('body')).toContainText('Period write unavailable:');
    await expect(page.getByRole('button')).toHaveCount(0);
  });
}
