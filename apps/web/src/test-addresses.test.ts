// A BROWSER TEST OPENS A PAGE THAT EXISTS (backlog 4efb4ebe).
//
// A car retired /inbox and repointed fifteen specs, and missed one. Every
// local check passed, because nothing compared a spec's address with the
// router, and the gate went red two hours later. So each address a spec
// opens is asked of the router here, on the fixture tree the specs are
// served. A spec that opens a missing page on purpose says so below.
import { describe, expect, it } from 'bun:test';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';
import { ADDRESSES } from '../tests/fixtures/station-tree';
import { DEPARTMENTS } from '../tests/mocked/_smokeMocks';
import { parseRoute } from './router';
import { withRoster } from './shell/sections';
import { readSources } from './source-scan';

const TESTS = join(import.meta.dir, '../tests');

/** `<spec>: <address>` for each address opened to see it is NOT a page. */
const MISSING_ON_PURPOSE: ReadonlyArray<string> = [
  // A department this instance has only in the spec's own registry answer.
  'mocked/department-routing-from-the-registry.mocked.spec.ts: /hosting',
  'mocked/department-routing-from-the-registry.mocked.spec.ts: /hosting/jobs',
  // A retired address, opened to see that it is not found.
  'mocked/department-routing-from-the-registry.mocked.spec.ts: /ux/departments/sales',
  // A page the spec itself serves, not the app.
  'mocked/ledger-period-write.mocked.spec.ts: /__period_test',
  // The not-found page's own spec.
  'mocked/unmatched-path-not-found.mocked.spec.ts: /it/no-such',
];

const ROSTER = DEPARTMENTS as unknown as Parameters<typeof withRoster>[2];

type Opened = Readonly<{ at: string; path: string | null }>;

/** The literal addresses `text` opens with goto() or mountPage(). A
 *  bare NAME, or a leading `${NAME}`, is read from the same file's
 *  `const NAME = '…'`, and every later `${…}` stands for one segment. `path` is
 *  null where the address starts with something this cannot read. */
export function addressesIn(text: string): ReadonlyArray<Opened> {
  const named = new Map([...text.matchAll(/\bconst (\w+)(?:: string)? = (['"`])([^'"`]*)\2/g)].map((m) => [m[1]!, m[3]!]));
  const fill = (s: string, depth = 0): string =>
    s.replace(/\$\{(\w+)\}/g, (whole, name: string) => {
      const v = named.get(name);
      return v === undefined || depth > 3 ? whole : fill(v, depth + 1);
    });
  const opened = (at: string): Opened => {
    const filled = fill(at);
    return { at, path: filled.startsWith('/') ? filled.replace(/\$\{[^}]*\}/g, 'x') : null };
  };
  const quoted = [...text.matchAll(/\b(?:goto|mountPage)\(\s*(?:\w+,\s*)?(['"`])((?:\$\{[^}]*\}|(?!\1).)*)\1/g)];
  const byName = [...text.matchAll(/\b(?:goto\(|mountPage\(\s*\w+,)\s*(\w+)\s*[,)]/g)];
  return [...quoted.map((m) => opened(m[2]!)), ...byName.map((m) => opened(`\${${m[1]!}}`))];
}

const routed = (address: string): string => {
  const u = new URL(address, 'http://x');
  // One segment reads as a department until the registry says which ones
  // are here, so a retired /inbox is missing only once that is asked too.
  return withRoster(parseRoute(u.pathname, u.search, ADDRESSES), u.pathname, ROSTER, ADDRESSES).kind;
};

describe('every address a browser test opens', () => {
  it('is a page the router answers, unless the spec says it is missing on purpose', async () => {
    const files = readdirSync(TESTS, { recursive: true, encoding: 'utf8' }).filter((f) => f.endsWith('.spec.ts')).sort();
    const sources = await readSources(TESTS, files, 20_000);
    const opened = sources.flatMap((s) => addressesIn(s.text).map((o) => ({ ...o, file: s.path })));
    // A reader that matched nothing would make this pass over nothing.
    expect(opened.filter((o) => o.path !== null).length).toBeGreaterThan(300);
    const missing = opened.filter((o) => o.path !== null && routed(o.path) === 'notFound').map((o) => `${o.file}: ${o.at}`);
    expect([...new Set(missing)].sort()).toEqual([...MISSING_ON_PURPOSE].sort());
  });
});

describe('addressesIn', () => {
  it('reads literals, a named prefix and a filled-in id, and says which it cannot read', () => {
    const text = [
      "const PATH = '/finance';",
      "await page.goto('/inbox');",
      'await mountPage(page, `${PATH}?tab=${tab}`);',
      'await page.goto(`/ux/jobs/${JOB_ID}/steps/${s.id}`);',
      'await page.goto(`${base.url}/me`);',
      'await mountPage(page, PATH, {});',
      'for (const path of ROUTES) await page.goto(path);',
    ].join('\n');
    expect(addressesIn(text).map((o) => o.path)).toEqual(['/inbox', '/finance?tab=x', '/ux/jobs/x/steps/x', null, '/finance', null]);
  });

  it('a retired address is not a page, and a kept one is', () => {
    expect(routed('/inbox')).toBe('notFound');
    expect(routed('/me/inbox?x=1')).not.toBe('notFound');
  });
});
