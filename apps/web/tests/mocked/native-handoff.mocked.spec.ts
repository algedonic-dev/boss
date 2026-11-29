import { expect, test } from './_test';
import { installApiFloor } from './_smokeMocks';

test('the person sees the registered app and consents through a browser POST navigation', async ({ page }) => {
  await installApiFloor(page);
  await page.route('**/api/auth/native/info', (r) => r.fulfill({ contentType: 'application/json', body: JSON.stringify({ client: 'fixture', display_name: 'Registered fixture app', username: 'person@example.com', employee_id: 'employee-fixture', access_tier: 'user', operator_transfer_ready: true }) }));
  await page.goto('/native/handoff?client=spoofed-app-name');
  await expect(page.getByRole('heading', { name: 'Continue to Registered fixture app' })).toBeVisible();
  await expect(page.getByText('person@example.com', { exact: false })).toBeVisible();
  await expect(page.getByText('spoofed-app-name')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Elevate with passkey' })).toBeVisible();
  const consent = page.getByRole('button', { name: 'Continue to Registered fixture app', exact: true });
  await page.route('**/api/auth/native/complete', (r) => r.fulfill({ contentType: 'text/html', body: '<p>Consent navigation observed</p>' }));
  const requested = page.waitForRequest((r) => new URL(r.url()).pathname === '/api/auth/native/complete');
  await consent.click();
  const request = await requested;
  expect(request.method()).toBe('POST');
  expect(request.isNavigationRequest()).toBe(true);
  await expect(page.getByText('Consent navigation observed')).toBeVisible();
});

test('an unread or malformed handoff never offers consent', async ({ page }) => {
  await installApiFloor(page);
  await page.route('**/api/auth/native/info', (r) => r.fulfill({ status: 503, contentType: 'application/json', body: '{"error":"unavailable"}' }));
  await page.goto('/native/handoff');
  await expect(page.getByRole('alert')).toContainText('Restart sign-in from the native app');
  await expect(page.locator('form[action="/api/auth/native/complete"]')).toHaveCount(0);
  await page.route('**/api/auth/native/info', (r) => r.fulfill({ contentType: 'application/json', body: '{"display_name":"untrusted partial response"}' }));
  await page.reload();
  await expect(page.getByRole('alert')).toContainText('Restart sign-in from the native app');
  await expect(page.locator('form[action="/api/auth/native/complete"]')).toHaveCount(0);
});

test('a pre-existing operator session must complete the existing passkey UI before consent', async ({ page }) => {
  await installApiFloor(page);
  // Browser API fixture for UI wiring only. The gateway integration
  // test separately verifies real P-256 signatures and ledger rows.
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'credentials', { configurable: true, value: {
      get: async (options: CredentialRequestOptions) => {
        if (options.publicKey?.userVerification !== 'required') throw new Error('user verification was not requested');
        const bytes = () => new Uint8Array([1, 2, 3]).buffer;
        return { id: 'cred-fixture', rawId: bytes(), type: 'public-key', response: {
          authenticatorData: bytes(), clientDataJSON: bytes(), signature: bytes(), userHandle: null,
        } };
      },
    } });
  });
  let finished = false;
  let begins = 0;
  await page.route('**/api/auth/native/info', (r) => r.fulfill({ contentType: 'application/json', body: JSON.stringify({ client: 'fixture', display_name: 'Fixture app', username: 'person@example.com', employee_id: 'employee-fixture', access_tier: 'operator', operator_transfer_ready: finished }) }));
  await page.route('**/api/auth/passkey/elevate/begin', (r) => {
    expect(r.request().method()).toBe('POST'); begins += 1;
    return r.fulfill({ contentType: 'application/json', body: JSON.stringify({ challenge_id: 'this-ceremony', publicKey: { challenge: 'AQID', allowCredentials: [{ type: 'public-key', id: 'AQID' }], userVerification: 'required', timeout: 60000 } }) });
  });
  await page.route('**/api/auth/passkey/elevate/finish', (r) => {
    expect(r.request().method()).toBe('POST');
    const body = r.request().postDataJSON();
    expect(body.challenge_id).toBe('this-ceremony');
    expect(body.credential.response.signature).toBe('AQID');
    finished = true;
    return r.fulfill({ contentType: 'application/json', body: '{"access_tier":"operator","elevated_at":1,"expires_at":2}' });
  });
  await page.goto('/native/handoff');
  const consent = page.getByRole('button', { name: 'Continue to Fixture app', exact: true });
  await expect(consent).toBeDisabled();
  await page.getByRole('button', { name: 'Elevate with passkey' }).click();
  await expect(consent).toBeEnabled();
  expect(begins).toBe(1);
  expect(finished).toBe(true);
});
