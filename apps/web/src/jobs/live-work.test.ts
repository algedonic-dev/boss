import { describe, expect, test } from 'bun:test';
import { OPENING, SHOWN, heard, interrupted, runOf, standing, type Work } from './live-work';
import type { Job } from './types';

const says = (seq: number, line = `line ${seq}`) => ({
  seq, at: '2026-12-29T02:00:00Z', kind: 'text', line,
});
const all = (...events: readonly (readonly [string, unknown])[]): Work =>
  events.reduce((work, [event, data]) => heard(work, event, data), OPENING);

const job = (over: Record<string, unknown>): Job =>
  ({ id: 'run-1', kind: 'agent-run', status: 'open', steps: [], ...over }) as unknown as Job;
const step = (over: Record<string, unknown>) => ({ status: 'active', metadata: {}, ...over });

describe('the run a page watches', () => {
  test('is the packet itself, only while it builds', () => {
    expect(runOf(job({ steps: [step({ spec_slug: 'building' })] }))).toBe('run-1');
    expect(runOf(job({ steps: [step({ spec_slug: 'briefed' })] }))).toBeNull();
    expect(runOf(job({ status: 'closed', steps: [step({ spec_slug: 'building' })] }))).toBeNull();
  });
  test('or the run on the step being worked', () => {
    const at = (status: string) =>
      job({ kind: 'backlog-item', steps: [step({ status, metadata: { agent_run: 'run-9' } })] });
    expect(runOf(at('active'))).toBe('run-9');
    expect(runOf(at('completed'))).toBeNull();
    expect(runOf(job({ kind: 'backlog-item', steps: [step({})] }))).toBeNull();
  });
});

describe('what is heard', () => {
  test('a line sent twice is shown once, and a bad one not at all', () => {
    const work = all(['open', { held: 2, lines: 'held' }], ['line', says(1)], ['line', says(2)],
      ['line', says(1)], ['line', { seq: 'x' }], ['line', null]);
    expect(work.lines.map((l) => l.seq)).toEqual([1, 2]);
    expect(standing(work)).toBe('Live');
  });
  test('only the newest are kept, and the page is told', () => {
    const many = Array.from({ length: SHOWN + 1 }, (_, i) => ['line', says(i + 1)] as const);
    const work = all(...many);
    expect(work.lines.length).toBe(SHOWN);
    expect(work.lines[0]?.seq).toBe(2);
    expect(work.cut).toBe(true);
    expect(all(['missing', { from: 1, to: 4 }]).cut).toBe(true);
  });
  test('silence says why', () => {
    expect(standing(all(['open', { held: 0, lines: 'none' }]))).toContain('said nothing yet');
    expect(standing(all(['open', { held: 0, lines: 'unknown' }]))).toContain('restarted');
    expect(standing(all(['unavailable', {}]))).toContain('Not updating');
    expect(standing(all(['line', says(1)], ['ended', { held: 1 }]))).toContain('last lines');
    expect(standing(all(['gone', {}]))).toContain('no longer');
  });
  test('a broken connection is not live, and keeps its lines', () => {
    const work = all(['open', { held: 1, lines: 'held' }], ['line', says(1)]);
    const broken = interrupted(work, false);
    expect(standing(broken)).toContain('Reconnecting');
    expect(broken.lines).toEqual(work.lines);
    const again = heard(heard(broken, 'open', { held: 1, lines: 'held' }), 'line', says(1));
    expect(standing(again)).toBe('Live');
    expect(again.lines.length).toBe(1);
    expect(standing(interrupted(work, true))).toContain('refused');
  });
  test('a reading that recovers is live again, with no new line', () => {
    expect(standing(all(['line', says(1)], ['unavailable', {}], ['available', {}]))).toBe('Live');
  });
  test('a line after a failed reading is live again', () => {
    expect(all(['unavailable', {}], ['line', says(1)]).state).toBe('live');
  });
});
