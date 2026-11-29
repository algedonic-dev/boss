import { expect, test } from 'bun:test';
import { freePort } from '../src/dev-tree';

test('GitHub receives the planted browser throw as a plain diagnostic', async () => {
  // The incident-review spec declares this throw and fails if it never
  // arrives. Run the real mocked runner so we see what its Bun child
  // would send to the mirror's Gate as well as what Playwright judged.
  const proc = Bun.spawn([
    'bun', 'tests/run-mocked.ts', 'tests/mocked/incident-review.mocked.spec.ts',
    '-g', 'the throw guard catches a plugin that throws when its data arrives',
  ], {
    cwd: new URL('..', import.meta.url).pathname,
    env: {
      ...process.env,
      CI: 'true',
      GITHUB_ACTIONS: 'true',
      AGENT: '0', // Bun otherwise suppresses annotations in agent sessions.
      PORT: String(await freePort()),
    },
    stdin: 'ignore',
    stdout: 'pipe',
    stderr: 'pipe',
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  const output = `${stdout}\n${stderr}`;
  expect(code, output).toBe(0);
  expect(output).toContain('1 passed');
  expect(output).toMatch(/frontend[^\n]*error: late plugin throw/);
  expect(output).not.toMatch(/^\s*::error(?: |::)/m);
}, 300_000);
