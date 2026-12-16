// The dry run judges the row the publish will (backlog baac0b65): the
// server asks whether each step's `at` stands in the owner's subtree,
// and the owner is on the row's metadata. Sent the steps alone, it
// answered "no problems" for a placement the publish then refused.
import { afterEach, expect, test } from 'bun:test';
import { validateDraft } from './liveLint';

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

test('the dry run sends the owner the publish judges the steps against', async () => {
  const sent: unknown[] = [];
  globalThis.fetch = (async (_url: unknown, init?: RequestInit) => {
    sent.push(JSON.parse(String(init?.body)));
    return new Response(JSON.stringify({ ok: true, problems: [] }));
  }) as unknown as typeof fetch;
  await validateDraft('plan-a-campaign', [], { owner: 'a-station-id' });
  expect(sent).toEqual([{ kind: 'plan-a-campaign', steps: [], metadata: { owner: 'a-station-id' } }]);
});
