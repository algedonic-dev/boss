import { describe, expect, it } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

// The yard STATUS reading is the one an operator uses when the map is
// too small to read, and until b6522ff9 it drew every lane the server
// states except one: `held_cars` was parsed by yard-status.ts and
// rendered nowhere, so a car held out for two reds — the one state an
// operator must act on — appeared on the yard map only. This pins the
// lane to the template the way yard-page-order.test.ts pins the yard
// page: the markup iterates the server's lane, names the strikes
// through the same `redsCell` the dock table uses, and says 'none held'
// out loud rather than going quiet — a lane that vanishes when empty is
// how this one went unread in the first place.
//
// It was a page, /it/operate/yard-status, until car N3 of design
// e765b3fc (2026-09-25) made it three stations' panels on the Department
// Map — "a train's block and phase are the track's detail, and the
// boarding predicate is the dock's" — so each lane is pinned to the
// station that draws it as well as to its order.
describe('the yard status panel draws the held-cars lane', () => {
  const src = readFileSync(join(import.meta.dir, 'YardStatusPanel.svelte'), 'utf8');
  const markup = src.slice(src.indexOf('</script>'));

  it('iterates status.held_cars into a table with branch, reason, reds and since', () => {
    expect(markup).toContain('{#each s.held_cars as');
    const lane = markup.slice(markup.indexOf('{#each s.held_cars as'));
    for (const cell of ['.branch', '.reason', 'redsCell(', '.parked_since']) {
      expect(lane, `the held-cars row carries ${cell}`).toContain(cell);
    }
  });

  it('shows the owed counts and names the work above the release decision', () => {
    expect(markup).toContain('heldCarOwedSummary(s.held_cars)');
    expect(markup).toContain('{owedSummary}</p>');
    const lane = markup.slice(markup.indexOf('{#each s.held_cars as'));
    expect(lane).toContain('heldCarOwed(h)');
    expect(lane.indexOf('{owed}</div>')).toBeGreaterThan(-1);
    expect(lane.indexOf('{owed}</div>')).toBeLessThan(lane.indexOf('d.refusal'));
  });

  // Backlog ed8e5c85 (David 2026-10-09): a held car is released FROM
  // its row, through the one door `boss release --review` calls, and the
  // row shows what that release rests on. The button is offered on the
  // server's own `releasable`, never on a rule of the page's.
  it('offers Release on the server’s decision, through the one release door', () => {
    // The door is asked in one place for every page that offers it.
    expect(src).toContain('await postRelease(h)');
    const asks = readFileSync(join(import.meta.dir, 'yard-status.ts'), 'utf8');
    expect(asks).toContain('/release`');
    expect(asks).toContain("method: 'POST'");
    const lane = markup.slice(markup.indexOf('{#each s.held_cars as'));
    for (const cell of ['d.verdict', 'd.reviewed_sha', 'd.head', 'd.safe_line', 'd.model', 'd.refusal']) {
      expect(lane, `the held-cars row shows ${cell}`).toContain(cell);
    }
    expect(lane).toContain('d?.releasable');
    expect(markup).toContain('Release every reviewed car');
    expect(markup).toContain('releasableHeld(s.held_cars)');
  });

  // Backlog 36845335: a car whose work landed inside another is closed on
  // its row, never released, and only where the server names no refusal.
  it('offers the close, before any release, on a car whose work landed', () => {
    expect(src).toContain('h.landed_in ? await postCloseTwin(h) : await postRelease(h)');
    const lane = markup.slice(markup.indexOf('{#each s.held_cars as'));
    const close = lane.indexOf('{:else if h.landed_in && !h.landed_in.refusal}');
    expect(close).toBeGreaterThan(0);
    expect(close).toBeLessThan(lane.indexOf('{:else if privileged && d?.releasable}'));
  });

  // Backlog 60993cda: a held car the release rule tried and the door
  // refused shows the rule's own record on its row, in the troubled
  // tone, beside the decision — and whether or not one was stated.
  it('shows the release rule’s refusal record on the held row', () => {
    const lane = markup.slice(markup.indexOf('{#each s.held_cars as'));
    const row = lane.slice(0, lane.indexOf('{/each}'));
    expect(row).toContain('{#if h.auto_release}');
    for (const cell of ['a.why', 'a.review', 'a.at']) {
      expect(row, `the rule's record shows ${cell}`).toContain(cell);
    }
    const at = row.indexOf('{#if h.auto_release}');
    expect(row.slice(at, at + 400)).toContain('ys-mismatch');
    // Outside the decision's own {#if d === null} … {/if}: a row with no
    // stated decision still says the rule tried.
    expect(at).toBeGreaterThan(row.indexOf('d.refusal'));
  });

  // Review 4822764d N1: the one confirmation Release-all asks lists, for
  // each car, the hold's reason and the reviewer's SAFE line, and marks a
  // car whose reviewer wrote "no" — it showed only branch, review and
  // head, so a "no" rode the list with nothing to say so.
  it('lists each car’s hold reason and SAFE line in the Release-all confirmation', () => {
    const start = markup.indexOf('<ul class="ys-release-list">');
    const list = markup.slice(start, markup.indexOf('</ul>', start));
    for (const cell of ['h.reason', 'h.release?.safe_line', 'safeSaysNo(']) {
      expect(list, `the Release-all list shows ${cell}`).toContain(cell);
    }
    expect(list).toContain('ys-safe-no');
  });

  it('draws the lane beside the dock, and says none held when it is empty', () => {
    const dock = markup.indexOf('THE DOCK</div>');
    const held = markup.indexOf('HELD CARS</div>');
    const recent = markup.indexOf('RECENT TRAINS</div>');
    expect(dock).toBeGreaterThan(-1);
    expect(held).toBeGreaterThan(dock);
    expect(recent).toBeGreaterThan(held);
    expect(markup).toContain('none held');
  });
});

describe('each lane is drawn in the panel of the station it describes', () => {
  const src = readFileSync(join(import.meta.dir, 'YardStatusPanel.svelte'), 'utf8');
  const markup = src.slice(src.indexOf('</script>'));
  /** The station whose `{#if part === '…'}` block a lane's heading sits
   *  in — the nearest opening before it. */
  function stationOf(heading: string): string | null {
    const at = markup.indexOf(heading);
    if (at < 0) return null;
    const opens = [...markup.slice(0, at).matchAll(/\{#if part === '([a-z-]+)'\}/g)];
    return opens.length === 0 ? null : opens[opens.length - 1]![1]!;
  }

  it('the trains in flight and the recent trains are the track’s', () => {
    expect(stationOf('IN FLIGHT</div>')).toBe('track');
    expect(stationOf('RECENT TRAINS</div>')).toBe('track');
  });

  it('the dock, its boarding sentence and the held cars are the dock’s', () => {
    expect(stationOf('THE DOCK</div>')).toBe('dock');
    expect(stationOf('{s.boarding.summary}')).toBe('dock');
    expect(stationOf('HELD CARS</div>')).toBe('dock');
  });

  it('the stranded and the held greens are the garage’s', () => {
    expect(stationOf('STRANDED GREENS</div>')).toBe('garage');
    expect(stationOf('HELD GREENS</div>')).toBe('garage');
  });

  it('is a panel, not a page — no page header of its own', () => {
    expect(src).not.toContain('PageHeader');
  });
});
