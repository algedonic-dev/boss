import { describe, expect, it } from 'bun:test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { parse, type AST } from 'svelte/compiler';
import { OWN_SPACE } from '../tests/fixtures/page-space';

// THE SPACE AROUND A PAGE LIVES ONCE, on `.theme-exec` in styles.css
// (feedback bb56c862, David: "Not enough visual buffer between the bottom
// of the top navbar and and content panel").
//
// It starts from App.svelte, the one place a route becomes a page, and
// walks every branch to the first element it can draw: that element has the
// class and no padding of its own. Until backlog 81b33aec this looked only
// at elements that had the class, so a page without it was never read, and
// five stood against the bar. The browser spec beside it
// (a-pages-title-clears-the-top-bar) measures the pixels; this one reads the
// states its mocks do not reach: a refusal, a guest, an unread manifest.

type Node = AST.Fragment['nodes'][number];
type First = Readonly<{ at: string; tag: string; kind: string | null; css: string }>;

const SRC = import.meta.dir;
const WEB_KIT = join(SRC, '../../../libs/web-kit/src');

function read(file: string) {
  const src = readFileSync(file, 'utf8');
  const root = parse(src, { modern: true });
  const imports = new Map([...src.matchAll(/import\s+(\w+)\s+from\s+'([^']+\.svelte)'/g)].map(([, name, from]) => [
    name!,
    from!.startsWith('@boss/web-kit/') ? join(WEB_KIT, from!.slice('@boss/web-kit/'.length)) : join(dirname(file), from!),
  ]));
  const css = root.css === null ? '' : root.css.content.styles.replace(/\/\*[\s\S]*?\*\//g, '');
  return { file, src, root, imports, css };
}
type Source = ReturnType<typeof read>;

/** What a run of nodes can draw first, and whether it can draw nothing. */
function firsts(nodes: ReadonlyArray<Node>, from: Source, kind: string | null): { found: First[]; empty: boolean } {
  const found: First[] = [];
  for (const node of nodes) {
    const one = first(node, from, kind);
    found.push(...one.found);
    if (!one.empty) return { found, empty: false };
  }
  return { found, empty: true };
}

function first(node: Node, from: Source, kind: string | null): { found: First[]; empty: boolean } {
  const branches = (all: ReadonlyArray<AST.Fragment | null>, on = kind) => {
    const each = all.map((f) => (f === null ? { found: [], empty: true } : firsts(f.nodes, from, on)));
    return { found: each.flatMap((b) => b.found), empty: each.some((b) => b.empty) };
  };
  switch (node.type) {
    case 'Text':
      if (!node.data.trim()) return { found: [], empty: true };
      break;
    case 'Comment': case 'ConstTag': case 'SnippetBlock': case 'SvelteHead': case 'SvelteWindow': case 'SvelteDocument':
      return { found: [], empty: true };
    case 'IfBlock': {
      const { start, end } = node.test as unknown as { start: number; end: number };
      const named = /^route\.kind === '(\w+)'$/.exec(from.src.slice(start, end))?.[1] ?? kind;
      const yes = branches([node.consequent], named);
      const no = branches([node.alternate]);
      return { found: [...yes.found, ...no.found], empty: yes.empty || no.empty };
    }
    case 'KeyBlock':
      return branches([node.fragment]);
    case 'EachBlock':
      return branches([node.body, node.fallback ?? null]);
    case 'AwaitBlock':
      return branches([node.pending, node.then, node.catch]);
    case 'Component': {
      const file = from.imports.get(node.name);
      if (file === undefined) break;
      const child = read(file);
      return firsts(child.root.fragment.nodes, child, kind);
    }
  }
  const body = 'fragment' in node && node.fragment.nodes.length > 0 ? node.fragment.nodes[0]!.start : node.end;
  const at = `${from.file.slice(from.file.lastIndexOf('/src/') + 5)}:${from.src.slice(0, node.start).split('\n').length}`;
  return { found: [{ at, tag: from.src.slice(node.start, body), kind, css: from.css }], empty: false };
}

/** Why an element does not take the shared space, or null when it does. */
function lacks(tag: string, css: string): string | null {
  const names = (/\bclass="([^"]*)"/.exec(tag)?.[1] ?? '').split(/\s+/);
  if (!names.includes('theme-exec')) return 'has no theme-exec';
  const top = /\bpadding(-top|-block|-block-start)?\s*:/;
  if (top.test(/\bstyle="([^"]*)"/.exec(tag)?.[1] ?? '')) return 'sets its own padding inline';
  const own = [...css.matchAll(/([^{}]*)\{([^{}]*)\}/g)].find(([, selectors, body]) =>
    top.test(body!) && selectors!.split(',').some((s) => names.some((n) => new RegExp(`\\.${n}(?![\\w-])[^\\s>+~]*$`).test(s.trim()))));
  return own === undefined ? null : `sets its own padding: ${own[1]!.trim()}`;
}

/** Everything App.svelte can draw first inside the shell. */
function pages(): ReadonlyArray<First> {
  const app = read(join(SRC, 'App.svelte'));
  const shells: AST.Component[] = [];
  JSON.stringify(app.root.fragment, (_, value) => {
    if (value?.type === 'Component' && value.name === 'AppShell') shells.push(value);
    return value;
  });
  expect(shells).toHaveLength(1);
  return firsts(shells[0]!.fragment.nodes, app, null).found;
}

describe('the space around a page', () => {
  it('is the shared one on every branch of every route', () => {
    const wrong = pages().flatMap(({ at, tag, kind, css }) => {
      const why = lacks(tag, css);
      return why === null || (kind !== null && kind in OWN_SPACE) ? [] : [`${kind ?? 'no route'} ${at} ${why}`];
    });
    expect(wrong).toEqual([]);
  });

  it('names no exception that has taken the shared one', () => {
    const own = pages().filter(({ tag, css }) => lacks(tag, css) !== null).map(({ kind }) => kind);
    expect(Object.keys(OWN_SPACE).filter((kind) => !own.includes(kind))).toEqual([]);
  });

  it('is found missing in each shape that has hidden it', () => {
    expect(lacks('<div class="xx-root">', '.xx-root { padding: 0 32px 32px; }')).toBe('has no theme-exec');
    expect(lacks('<div class="theme-exec" style="padding:0 32px">', '')).not.toBeNull();
    for (const css of ['.a { padding: 0 }', '.a, .b { padding: 0 }', '.a { padding-block: 0 }', 'div.a { padding-top: 1px }',
      '@media (max-width: 720px) { .a { padding: 0 } }']) {
      expect(lacks('<div class="theme-exec a">', css), css).not.toBeNull();
    }
    for (const css of ['.a { padding-bottom: 0 }', '.ab { padding: 0 }', '.a td { padding: 0 }', '.a + .b { padding: 0 }']) {
      expect(lacks('<div class="theme-exec a">', css), css).toBeNull();
    }
  });
});
