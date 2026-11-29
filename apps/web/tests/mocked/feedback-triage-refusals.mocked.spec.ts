import { expect, test } from './_test';
import { installSmokeMocks, servePeopleRows } from './_smokeMocks';

const EMPLOYEE = {
  id: 'emp-feedback', name: 'Feedback operator', email: 'feedback@example.invalid',
  role: 'platform-admin', department: 'it', hire_date: '2023-01-01', status: 'active',
  location: 'loc-hq', employment_type: 'full-time', skills: [], certifications: [],
};
const JOB = '81b7dc54-da2d-4cf5-a07a-eca462a9df9e';
const STEP = '7dbab2a3-f297-4cdf-a9a3-dcc835c4efb7';

for (const refusal of ['read', 'merge', 'status'] as const) {
  test(`shows the feedback receipt and the ${refusal} refusal without resubmitting`, async ({ page }) => {
    await installSmokeMocks(page);
    await servePeopleRows(page, [EMPLOYEE]);
    await page.route('**/api/session', route =>
      route.fulfill({ json: { username: EMPLOYEE.email, employee_id: EMPLOYEE.id, role: EMPLOYEE.role } }));

    let creates = 0;
    const writes: Array<{ method: string; body: unknown }> = [];
    await page.route('**/api/jobs', async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      creates += 1;
      await route.fulfill({ status: 201, json: { id: JOB } });
    });
    await page.route(`**/api/jobs/${JOB}`, route => refusal === 'read'
      ? route.fulfill({ status: 403, json: { error: 'Fixture read refused' } })
      : route.fulfill({ json: { steps: [{ id: STEP, title: 'Triage feedback', status: 'ready' }] } }));
    await page.route(`**/api/jobs/${JOB}/steps/${STEP}/metadata`, route => {
      const request = route.request();
      writes.push({ method: request.method(), body: request.postDataJSON() });
      return refusal === 'merge'
        ? route.fulfill({ status: 403, json: { error: 'Fixture merge refused' } })
        : route.fulfill({ json: {} });
    });
    await page.route(`**/api/jobs/${JOB}/steps/${STEP}`, route => {
      const request = route.request();
      writes.push({ method: request.method(), body: request.postDataJSON() });
      return route.fulfill({ status: 409, json: { error: 'Fixture status refused' } });
    });

    await page.goto('/me');
    await page.getByRole('button', { name: 'Feedback', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'Send feedback' });
    await expect(dialog.getByRole('checkbox', { name: /triage now/i })).toBeChecked();
    await dialog.getByLabel('What happened').fill('A receipt was missing.');
    await dialog.getByLabel('What you expected').fill('See the receipt and the reason.');
    await dialog.getByRole('button', { name: 'Send', exact: true }).click();

    await expect(dialog.getByText(/opened a feedback Job for/)).toContainText('/me');
    await expect(dialog.getByRole('alert')).toContainText(`Fixture ${refusal} refused`);
    await expect(dialog.getByRole('button', { name: 'Send', exact: true })).toHaveCount(0);
    const close = dialog.getByRole('button', { name: 'Close' });
    await close.press('Control+Enter');
    await expect(close).toBeVisible();
    expect(creates).toBe(1);
    expect(writes).toEqual([
      ...(refusal === 'read' ? [] : [{ method: 'PATCH', body: { disposition: 'reproduce' } }]),
      ...(refusal === 'status' ? [{ method: 'PUT', body: { status: 'completed' } }] : []),
    ]);
  });
}
