// The web's one priority reader (backlog 9ca42fe5, design 67f17da0 D3,
// car 2b-2a). Behaviour is pinned IDENTICAL to the four tables it
// replaces: each caller still says what an unknown priority means for
// it, as `position.ts` (standard) and `me/assignments.ts` and
// `it/yard/human-needs.ts` (scheduled) did when they kept their own.
//
// Car 2b-2b-1 (2026-12-07): the reader takes the NUMBER the next car
// serves (D1) as well as today's stored word, and a word reads as the
// number it migrates to (D6), so today's wire ranks exactly as before.
import { describe, expect, it } from 'bun:test';
import {
  PRIORITY_BANDS, PRIORITY_MAX, PRIORITY_MIGRATED, PRIORITY_WORDS, escalates, isStandard,
  priorityBand, priorityNumber, priorityRank, priorityRankOr, priorityText,
} from './priority';

describe('priorityNumber', () => {
  it('reads a stored word as the number it migrates to', () => {
    expect(PRIORITY_WORDS.map((w) => priorityNumber(w))).toEqual([900, 800, 200, 100]);
    for (const w of PRIORITY_WORDS) expect(priorityNumber(w)).toBe(PRIORITY_MIGRATED[w]);
  });

  it('reads a number 0..1000 as itself', () => {
    for (const n of [0, 1, 399, 400, 500, 699, 700, 800, PRIORITY_MAX]) expect(priorityNumber(n)).toBe(n);
  });

  it('answers null for anything that is neither', () => {
    for (const p of [undefined, null, '', 'Urgent', 'high', 'critical', '800', -1, 1001, 2.5, NaN, {}]) {
      expect(priorityNumber(p)).toBeNull();
    }
  });
});

describe('priorityRank', () => {
  it('ranks the stored words in the order they drain, lowest first', () => {
    const ranks = PRIORITY_WORDS.map((w) => priorityRank(w) ?? -1);
    expect([...ranks].sort((a, b) => a - b)).toEqual(ranks);
    expect(new Set(ranks).size).toBe(PRIORITY_WORDS.length);
  });

  it('ranks a number by the number, the higher draining first', () => {
    expect(priorityRank(500)).toBeLessThan(priorityRank('standard') ?? -1);
    expect(priorityRank(500)).toBeGreaterThan(priorityRank('urgent') ?? -1);
    expect(priorityRank(800)).toBe(priorityRank('urgent'));
    expect(priorityRank(PRIORITY_MAX)).toBe(0);
  });

  it('answers null for anything that is not a priority', () => {
    for (const p of [undefined, null, '', 'Urgent', 'high', 'critical', 1001, {}]) {
      expect(priorityRank(p)).toBeNull();
    }
  });
});

describe('priorityRankOr', () => {
  it('reads a priority as priorityRank does', () => {
    for (const p of [...PRIORITY_WORDS, 0, 500, PRIORITY_MAX]) {
      expect(priorityRankOr(p, 'scheduled')).toBe(priorityRank(p) ?? -1);
    }
  });

  it('ranks an unknown or missing priority as the word its caller names', () => {
    for (const unknown of [undefined, null, 'bogus', 1001]) {
      expect(priorityRankOr(unknown, 'standard')).toBe(priorityRank('standard') ?? -1);
      expect(priorityRankOr(unknown, 'scheduled')).toBe(priorityRank('scheduled') ?? -1);
    }
  });
});

describe('priorityBand', () => {
  it('places a number in the band whose floor is the highest at or below it', () => {
    const name = (p: unknown) => priorityBand(p)?.name ?? null;
    expect([0, 399, 400, 699, 700, PRIORITY_MAX].map(name))
      .toEqual(['standard', 'standard', 'high', 'high', 'critical', 'critical']);
    expect(PRIORITY_WORDS.map(name)).toEqual(['critical', 'critical', 'standard', 'standard']);
    expect(name('bogus')).toBeNull();
    expect(name(1001)).toBeNull();
  });

  it('lists the bands highest floor first, the lowest at 0', () => {
    const floors = PRIORITY_BANDS.map((b) => b.floor);
    expect([...floors].sort((a, b) => b - a)).toEqual(floors);
    expect(floors[floors.length - 1]).toBe(0);
  });
});

describe('escalates', () => {
  // Backlog cff9ba35: the receiving tally counted the urgent word alone,
  // where the Rust receiving region counts the band that escalates.
  it('is the band that escalates: Critical, emergency included', () => {
    expect(PRIORITY_WORDS.filter(escalates)).toEqual(['emergency', 'urgent']);
    expect([700, 900, 699, 500, 200].map(escalates)).toEqual([true, true, false, false, false]);
    expect(escalates(undefined)).toBe(false);
  });
});

describe('isStandard', () => {
  it('is the standard word alone, not scheduled, on today\'s wire', () => {
    expect(PRIORITY_WORDS.filter(isStandard)).toEqual(['standard']);
    expect(isStandard(null)).toBe(false);
  });

  it('is the Standard band for a number', () => {
    expect([0, 100, 200, 399, 400, 800].map(isStandard)).toEqual([true, true, true, true, false, false]);
  });
});

describe('priorityText', () => {
  it('prints a stored word as it is stored, as surfaces printed it before', () => {
    for (const w of PRIORITY_WORDS) expect(priorityText(w)).toBe(w);
  });

  it('prints a number as its band label and the number', () => {
    expect(priorityText(800)).toBe('Critical 800');
    expect(priorityText(500)).toBe('High 500');
    expect(priorityText(0)).toBe('Standard 0');
  });

  it('answers null for nothing to print', () => {
    for (const p of [undefined, null, '', '  ', 1001, {}]) expect(priorityText(p)).toBeNull();
  });
});
