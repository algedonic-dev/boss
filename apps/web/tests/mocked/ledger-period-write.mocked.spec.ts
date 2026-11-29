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

async function mount(page: Page, changed: { pending?: boolean; stale?: boolean; year?: boolean } = {}): Promise<void> {
  await page.route('**/__period_test', route => route.fulfill({ contentType: 'text/html', body: '<!doctype html><body></body>' }));
  await page.route(`**/api/jobs/${jobId}`, route => route.fulfill({ json: { id: jobId, steps: [own, { ...approval, status: changed.pending ? 'ready' : 'completed' }] } }));
  await page.route('**/api/ledger/periods', route => route.fulfill({ json: [{ ...period, locked_checksum: changed.stale ? 'sha256:later' : period.locked_checksum, kind: changed.year ? 'year' : 'month' }] }));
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
  }, { step: own, jobId });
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
