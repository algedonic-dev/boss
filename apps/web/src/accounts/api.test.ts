import { afterEach, describe, it, expect } from 'bun:test';
import { ACCOUNTS_LIST_URL, fetchAccountsPage } from './api';

// Backlog 2d1d298e (2026-09-23): GET /api/people/accounts answered an
// unbounded bare array, so every page that read it had to special-case
// the shape and none could say when the list was incomplete. It now
// answers the paged envelope, and the directory read is one helper.

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function stubFetch(fn: (url: string) => Promise<Response>) {
  globalThis.fetch = ((input: RequestInfo | URL) => fn(String(input))) as unknown as typeof fetch;
}

const ACCT = {
  id: 'acct-1',
  name: 'One',
  director: null,
  city: null,
  state: null,
  tier: null,
  customer_since: null,
  territory_rep_id: null,
  account_type: 'unspecified',
};

describe('fetchAccountsPage', () => {
  it('asks for a bounded page and hands back the envelope, total included', async () => {
    const seen: string[] = [];
    stubFetch(async (url) => {
      seen.push(url);
      return new Response(JSON.stringify({ data: [ACCT], total: 1500, limit: 1000, offset: 0 }), {
        status: 200,
      });
    });
    const res = await fetchAccountsPage();
    expect(seen).toEqual([ACCOUNTS_LIST_URL]);
    expect(ACCOUNTS_LIST_URL).toMatch(/^\/api\/people\/accounts\?limit=\d+$/);
    expect(res.kind).toBe('ready');
    if (res.kind === 'ready') expect(res.page.total).toBe(1500);
  });

  it('a failed read is failed, never an empty directory', async () => {
    stubFetch(async () => new Response('down', { status: 503 }));
    const res = await fetchAccountsPage();
    expect(res.kind).toBe('failed');
  });
});
