import { describe, expect, test } from 'bun:test';
import { FEEDBACK_WINDOW } from '../me/packetTrack';
import { jobsWindowUrl } from './paginated';

/** A read of the jobs list that wants the whole set pages to its total
 *  (backlog b68a9dde, 2026-09-27).
 *
 *  Seven pages read `/api/jobs?…&limit=200` once and kept the page with
 *  no look at `total`. Two lost rows that day — the yard and the
 *  conductor's feed read ship-a-change (978 packets) and the triage flow
 *  read open backlog-items (361) — and five more were waiting for their
 *  kind to grow. Each now reads through `fetchEvery` (paginated.ts),
 *  which pages until the rows it holds reach the total or says it
 *  stopped.
 *
 *  This pin catches a Jobs list URL capped at 200 or more by a literal
 *  or a numeric constant declared in the same file. Whole reads use
 *  `fetchEvery`. Bounded windows use `jobsWindowUrl` to state their
 *  intent. `fetchPaged` keeps the page's total visible to its caller. */

/** The jobs-list URL every offending line contains, as a fixed string. */
const JOBS_LIST = '/api/jobs?';

const LITERAL_LIMIT = /\/api\/jobs\?[^'"`\s]*\blimit=(\d+)\b/;
const NAMED_LIMIT = /\/api\/jobs\?[^'"`\s]*\blimit=\$\{\s*([A-Za-z_$][\w$]*)\s*\}/;
const NUMERIC_CONST = /^\s*(?:export\s+)?const\s+([A-Za-z_$][\w$]*)\s*(?::\s*number\s*)?=\s*(\d+)\s*(?:as const\s*)?;?\s*(?:\/\/.*)?$/;
const CONST_PREFILTER = 'const[[:space:]]+[[:alnum:]_$]+[[:space:]]*([:][[:space:]]*number[[:space:]]*)?=[[:space:]]*[0-9]+';

// These two URL producers carry the total to a named truncation check
// or a bounded pager. Their callers use a domain envelope parser.
const DOMAIN_PAGE_READS: Readonly<Record<string, string>> = {
  'apps/web/src/departments/department.ts': '/api/jobs?department=${encodeURIComponent(code)}&terminal=false&limit=${LIVE_PAGE}',
  'apps/web/src/it/yard/human-needs.ts': '/api/jobs?status=open&department=it&human_required_view=true&limit=${NEEDS_YOU_LIMIT}',
};

/** Every bounded window, and why its page does not pass for the whole
 *  set. `jobsWindowUrl` answers a bare URL, so nothing makes its caller
 *  hold the page's total: the guest home dropped it and counted the
 *  newest 100 feedback packets as all of them (backlog 421437e5). A read
 *  that has no such reason goes through `fetchPaged` or `fetchEvery`.
 *  Naming the call in full also holds the page's 100 to the bound the
 *  track judges a full window by. */
const WINDOWS: Readonly<Record<string, string>> = {
  [`apps/web/src/me/GuestHome.svelte: jobsWindowUrl('/api/jobs?kind=user-feedback', ${FEEDBACK_WINDOW})`]:
    'placeOnTrack marks a full window and the page says its counts cover the newest',
  "apps/web/src/it/yard/yard.ts: jobsWindowUrl('/api/jobs?kind=pr-train', 40, { full: true })":
    'the newest 40 trains, drawn as a window; the day is counted from a whole read',
  "apps/web/src/it/yard/yard.ts: jobsWindowUrl('/api/jobs?kind=gate-run', 60, { full: true })":
    'the stamps the signals panel reads, two days of gating; nothing is counted',
};

/** The window calls on a line, but for one whose page `fetchPaged` takes. */
function windowCalls(name: string, line: string): ReadonlyArray<string> {
  if (COMMENT.test(line) || line.includes('export function jobsWindowUrl(')) return [];
  return [...line.matchAll(/(\bfetchPaged(?:<[^>]*>)?\(\s*)?(\bjobsWindowUrl\([^)]*\)?)/g)]
    .flatMap(([, paged, call]) => (paged === undefined ? [`${name}: ${call}`] : []));
}

/** A comment line naming the old shape is history, not a read. */
const COMMENT = /^\s*(\/\/|\*|\/\*)/;

function numericConstants(lines: Iterable<string>): ReadonlyMap<string, number> {
  const limits = new Map<string, number>();
  for (const line of lines) {
    const [, name, amount] = NUMERIC_CONST.exec(line) ?? [];
    if (name !== undefined) limits.set(name, Math.max(limits.get(name) ?? 0, Number(amount)));
  }
  return limits;
}

function offending(name: string, line: string, limits: ReadonlyMap<string, number>): boolean {
  if (COMMENT.test(line) || line.includes('fetchPaged')) return false;
  const pageUrl = DOMAIN_PAGE_READS[name];
  if (pageUrl && line.includes(`\`${pageUrl}\``)) return false;
  const literal = LITERAL_LIMIT.exec(line)?.[1];
  const constant = NAMED_LIMIT.exec(line)?.[1];
  return (literal !== undefined && Number(literal) >= 200)
    || (constant !== undefined && (limits.get(constant) ?? 0) >= 200);
}

function offenders(name: string, text: string): ReadonlyArray<string> {
  const lines = text.split('\n');
  const limits = numericConstants(lines);
  return lines.flatMap((line, i) => (offending(name, line, limits) ? [`${name}:${i + 1}: ${line.trim()}`] : []));
}

/** Jobs URLs and candidate constant declarations, read once by Git at
 *  module load (backlog a653fe65, 2026-10-09).
 *
 *  This file walked src/ in JS and read all 362 .ts/.svelte files inside
 *  the test, one at a time. 43 ms on a quiet dev pod; 139 057 ms in train gate 09d635a3
 *  (train a3ed3485), past the runner's 120 s budget — and the sister pin
 *  an-empty-list-says-why.test.ts, reading 167 .svelte files the same
 *  way, took 86 531 ms in the same run. A loaded gate reads file
 *  contents hundreds of times slower than a quiet pod, while the walk
 *  itself (the first test) still took 6.59 ms there. Two changes, and
 *  neither narrows what is pinned:
 *
 *  - `git grep` reads the tree natively on several threads and returns
 *    only Jobs URLs and numeric declarations. `offending` still judges
 *    each URL against its own file's declarations. `--untracked` keeps
 *    new files in view, as the walk had it.
 *  - It runs here rather than in a test, as the sister pin's read does.
 *    The read is synchronous, so a per-test timeout could never have
 *    interrupted it: the 120 s budget only turned a slow read into a red
 *    after it finished. The file's wall time still lands on the gate's
 *    receipt (`web_timings`), so a slow read stays visible. */
const SEARCH = Bun.spawnSync(
  [
    'git', 'grep', '-z', '-n', '--full-name', '-I', '--untracked', '--no-color', '-E',
    '-e', '/api/jobs[?]', '-e', 'jobsWindowUrl[(]', '-e', CONST_PREFILTER,
    '--', '*.ts', '*.svelte', ':!*.test.ts',
  ],
  { cwd: import.meta.dir + '/..', stdout: 'pipe', stderr: 'pipe' },
);

/** `path\0line\0text` per line (-z), path relative to the repo root. */
const MATCHES: ReadonlyArray<Readonly<{ name: string; line: number; text: string }>> = SEARCH.stdout
  .toString()
  .split('\n')
  .filter((row) => row !== '')
  .map((row) => {
    const [name = '', line = '0', ...text] = row.split('\0');
    return { name, line: Number(line), text: text.join('\0') };
  });

const CANDIDATES = MATCHES.filter((match) => match.text.includes(JOBS_LIST));

describe('a whole read of the jobs list pages to its total', () => {
  test('the pin reads the tree it pins, and catches the shape it was filed on', () => {
    // git grep answers 0 with matches and 1 with none; anything else (no
    // repo, no git) is a search that did not happen, and says why.
    expect({ status: SEARCH.exitCode, stderr: SEARCH.stderr.toString() }).toEqual({ status: 0, stderr: '' });
    // Control: the search reached both .svelte and .ts Jobs readers,
    // including a constant declaration alongside an interpolated URL.
    const names = CANDIDATES.map((c) => c.name);
    const model = 'apps/web/src/landing/SystemModelLiveView.svelte';
    expect(names).toContain(model);
    const modelLines = MATCHES.filter((m) => m.name === model).map((m) => m.text);
    expect(numericConstants(modelLines).has('RIGHT_PANEL_LIMIT')).toBe(true);
    expect(names).toContain('apps/web/src/it/yard/yard.ts');
    // … and left the test files out: this one names the shape in its
    // planted lines below, so a search that read it would red the pin.
    expect(names.filter((n) => n.endsWith('.test.ts'))).toEqual([]);
    // Control: each of the seven shapes of 2026-09-27 is caught …
    for (const line of [
      "fetch('/api/jobs?kind=ship-a-change&limit=200'),",
      'fetch(`/api/jobs?kind=${encodeURIComponent(kind)}&status=open&limit=200`),',
      "fetch('/api/jobs?kind=pr-train&closed_within=0&limit=500')",
      "fetch('/api/jobs?kind=x&limit=1000&offset=0')",
    ]) {
      expect(offenders('planted', line)).toHaveLength(1);
    }
    // … and a window, a count and a paged-with-total read are not.
    for (const line of [
      "fetch('/api/jobs?kind=pr-train&limit=40'),",
      'fetch(`/api/jobs?kind=${encodeURIComponent(kind)}&limit=1`);',
      "fetchPaged<Job>('/api/jobs?department=support&limit=5000'),",
      "fetchEvery<Job>('/api/jobs?kind=x&status=open'),",
      '  // it read `/api/jobs?kind=x&limit=200` until 2026-09-27',
    ]) {
      expect(offenders('planted', line)).toHaveLength(0);
    }
  });

  test('no source file reads the jobs list with an unmarked large limit', () => {
    const sources = new Map<string, string[]>();
    for (const { name, text } of MATCHES) {
      const lines = sources.get(name);
      if (lines) lines.push(text);
      else sources.set(name, [text]);
    }
    const limits = new Map([...sources].map(([name, lines]) => [name, numericConstants(lines)]));
    const found = CANDIDATES.flatMap(({ name, line, text }) => {
      const fileLimits = limits.get(name);
      return fileLimits && offending(name, text, fileLimits) ? [`${name}:${line}: ${text.trim()}`] : [];
    });
    expect(found).toEqual([]);
  });

  test('a numeric constant cannot hide a large limit', () => {
    const declaration = 'const JOB_CAP: number = 500;';
    const url = '`/api/jobs?kind=gate-run&limit=${JOB_CAP}`';
    expect(offenders('planted', `${declaration}\nfetch(${url})`)).toHaveLength(1);
    expect(offenders('planted', `${declaration}\nconst jobs = ${url};`)).toHaveLength(1);
    expect(offenders('planted', `${declaration}\nfetchPaged<Job>(${url})`)).toEqual([]);
    expect(offenders('planted', `const JOB_CAP = 40;\nfetch(${url})`)).toEqual([]);
    expect(offenders('planted', `${declaration}\njobsWindowUrl('/api/jobs?kind=gate-run', JOB_CAP)`)).toEqual([]);
  });

  test('every marked window says why its page does not pass for the whole set', () => {
    const found = MATCHES.flatMap(({ name, text }) => windowCalls(name, text));
    expect([...found].sort()).toEqual(Object.keys(WINDOWS).sort());
  });

  test('a new window is caught, and one whose page is read with its total is not', () => {
    for (const line of [
      "const r = await fetch(jobsWindowUrl('/api/jobs?kind=x', 100));",
      'const r = await read(jobsWindowUrl(LIST, 100));',
      'const url = jobsWindowUrl(',
    ]) {
      expect([line, windowCalls('planted', line).length]).toEqual([line, 1]);
    }
    for (const line of [
      "const page = await fetchPaged<Job>(jobsWindowUrl('/api/jobs?kind=x', 100));",
      '  // it read jobsWindowUrl(LIST, 100)',
    ]) {
      expect([line, windowCalls('planted', line)]).toEqual([line, []]);
    }
  });

  test('marked windows keep the existing query, bound and full-packet selection', () => {
    expect(jobsWindowUrl('/api/jobs?subject_id=account%201', 500)).toBe('/api/jobs?subject_id=account%201&limit=500');
    expect(jobsWindowUrl('/api/jobs?kind=user-feedback', 100)).toBe('/api/jobs?kind=user-feedback&limit=100');
    expect(jobsWindowUrl('/api/jobs?kind=pr-train', 40, { full: true })).toBe('/api/jobs?kind=pr-train&limit=40&full=true');
    expect(jobsWindowUrl('/api/jobs?kind=gate-run', 60, { full: true })).toBe('/api/jobs?kind=gate-run&limit=60&full=true');
  });
});
