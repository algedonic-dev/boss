import { describe, expect, test } from 'bun:test';
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';

/** A body that is not a list is never read as an empty one (backlog
 *  d0900959, 2026-09-29).
 *
 *  `Array.isArray(body) ? body : (body.data ?? [])` takes either list
 *  shape and turns EVERY other 200 — `{}`, an error object — into no
 *  rows, which the page then states as "not found", "0" or "$0.00". It
 *  had been copied to twelve sites by the time it was measured. The
 *  shell lint a-failed-read-is-not-an-empty-one reads a refused status
 *  and not the shape of an answer, so it could not see one of them.
 *
 *  A list read names its one wire shape: `bodyParser` over a schema
 *  (data/parseResponse.ts), `readList` or `readEnvelope` (data/shape.ts).
 *
 *  Bounded, as the lint is: this is the copied spelling on one or more
 *  lines, not a proof about every `?? []` in the tree. */

const ROOTS = ['apps/web/src', 'apps/simulator/src', 'libs/web-kit/src'];
const REPO = join(import.meta.dir, '../../../..');

/** `Array.isArray(x) ? x : …` whose other arm falls back to an empty list,
 *  `… ?? []` or `… || []`, cast and bracketed or not. `: []` alone is not
 *  it: that is how a free-form metadata field is read, not a wire list. */
const GUESSED =
  /Array\.isArray\(\s*([A-Za-z_$][\w$.]*)\s*\)\s*\?\s*\(?\s*\1(?:\s+as\s+[^?:;]+)?\s*\)?\s*:\s*[^;]{0,160}?(?:\?\?|\|\|)\s*\[\s*\]/g;

/** Comments tell the story of the spelling; they are not a read. */
const uncommented = (text: string): string =>
  text.replace(/<!--[\s\S]*?-->|\/\*[\s\S]*?\*\//g, '').replace(/(^|\s)\/\/[^\n]*/gm, '$1');

const guesses = (text: string): ReadonlyArray<string> =>
  [...uncommented(text).matchAll(GUESSED)].map((m) => m[0].replace(/\s+/g, ' '));

function sources(dir: string): ReadonlyArray<string> {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sources(path);
    return /\.(?:ts|svelte)$/.test(entry.name) && !/\.(?:test|spec)\.ts$/.test(entry.name) ? [path] : [];
  });
}

const FILES = ROOTS.flatMap((root) => sources(join(REPO, root)));

describe('a list body is checked, not guessed', () => {
  test('the pattern catches the spelling in each shape it was written in', () => {
    for (const line of [
      'pos = Array.isArray(body) ? body : (body.data ?? []);',
      'const rows: FeedbackPacket[] = Array.isArray(body) ? body : (body.data ?? []);',
      'return { read, rows: Array.isArray(body) ? body : (body.data ?? []) };',
      'vendors = Array.isArray(vBody)\n  ? vBody\n  : (vBody.data ?? []);',
      'x = Array.isArray(body) ? (body as Po[]) : ((body as { data?: Po[] }).data ?? []);',
      'x = Array.isArray(body) ? body : body.data || [];',
    ]) expect([line, guesses(line).length]).toEqual([line, 1]);
  });

  test('and leaves alone a comment about it and a read that refuses', () => {
    for (const line of [
      'const steps = Array.isArray(r.steps) ? r.steps : [];',
      '// `Array.isArray(b) ? b : (b.data ?? [])` — a `{}` became no rows',
      'const list = Array.isArray(raw) ? raw : (env?.rows as unknown[]);',
      "const strs = Array.isArray(v) ? v.filter((x) => typeof x === 'string') : [];",
      "return Array.isArray(b) ? { rows: b, read } : { rows: [], read: failedRead('x') };",
      'const body = Array.isArray(raw) ? raw : null; const rows = body ?? [];',
    ]) expect([line, guesses(line)]).toEqual([line, []]);
  });

  test('no page or module guesses', () => {
    // Control: the walk reaches each root and the pages it was found in.
    const names = FILES.map((f) => relative(REPO, f));
    for (const root of ROOTS) expect(names.some((n) => n.startsWith(`${root}/`))).toBe(true);
    for (const page of ['po/PoPage', 'po/VendorInvoicePage', 'vendors/VendorPage', 'vendors/VendorsList', 'me/GuestHome']) {
      expect(names).toContain(`apps/web/src/${page}.svelte`);
    }
    expect(FILES.flatMap((f) =>
      guesses(readFileSync(f, 'utf8')).map((g) => `${relative(REPO, f)}: ${g}`))).toEqual([]);
  });
});
