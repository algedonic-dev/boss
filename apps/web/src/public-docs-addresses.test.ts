// The pages a visitor reads first name addresses in this app, and until
// 2026-12-01 nothing compared the two: README.md still linked /ux/jobs/
// and /it/operate/audit weeks after the router stopped answering them
// (backlog 2baefd5f). Every address they name is parsed here against the
// shared fixture's station tree, so a moved page names the doc it left
// behind. CLAUDE.md is in the list because the README sends readers to it.

import { expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { parseRoute } from './router';
import { ADDRESSES } from '../tests/fixtures/station-tree';

const ROOT = join(import.meta.dir, '..', '..', '..');

const PAGES = [
  'README.md',
  'CLAUDE.md',
  'docs/index.md',
  'docs/architecture-diagram.md',
  'docs/design/extending-boss.md',
  'infra/oss-quickstart/README.md',
];

/// A link into a local install, or a page's path in backticks. The path
/// prefixes are the ones pages have and had; `/api` and `/plugins` are
/// the gateway's and no page's.
const ADDRESS = /http:\/\/localhost:4443(\/[^\s)>`*]*)|`(\/(?:it|ux|system|engineering|operations|finance|tree|alarms|me)(?:\/[^\s`]*)?)`/g;

const addresses = (text: string): ReadonlyArray<string> =>
  [...text.matchAll(ADDRESS)].map((m) => (m[1] ?? m[2])!);

test('every address a public page names is one the app answers', () => {
  const dead = PAGES.flatMap((page) =>
    addresses(readFileSync(join(ROOT, page), 'utf8'))
      .filter((path) => parseRoute(path, '', ADDRESSES).kind === 'notFound')
      .map((path) => `${page} names ${path}`),
  );
  expect(dead).toEqual([]);
});

test('the reader finds both spellings, and the router refuses a retired one', () => {
  const found = addresses('<http://localhost:4443/operations/audit> and `/it/registry`, not `/api/jobs`');
  expect(found).toEqual(['/operations/audit', '/it/registry']);
  expect(found.map((p) => parseRoute(p, '', ADDRESSES).kind === 'notFound')).toEqual([false, true]);
  // README.md carries the visitor's links, so an empty read is a reader
  // that stopped matching, never a page with nothing to check.
  expect(addresses(readFileSync(join(ROOT, 'README.md'), 'utf8')).length).toBeGreaterThan(3);
});
