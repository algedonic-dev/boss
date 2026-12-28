import { describe, expect, test } from 'bun:test';
import { RETURN_STEP, carReviewStepId, carStanding } from './heldCar';

const review = (metadata: Record<string, unknown>, over: Record<string, unknown> = {}) => ({
  status: 'active',
  metadata,
  ...over,
});

describe('what a review step says of its car', () => {
  test('a hold is read as the server reads it', () => {
    expect(carStanding(review({ hold: ' waits ' }), true)).toEqual({ kind: 'held', reason: 'waits' });
    expect(carStanding(review({ hold: true }), true)).toEqual({ kind: 'held', reason: 'no reason recorded' });
    for (const hold of [false, null, ' ', undefined]) expect(carStanding(review({ hold }), true)).toBeNull();
  });

  test('a lifted hold with its release record is a released car, and a new hold wins', () => {
    const release = { by: 'emp-david', review: 'run-1', sha: 'a' };
    expect(carStanding(review({ release }), true)).toEqual({ kind: 'released', by: 'emp-david', review: 'run-1' });
    expect(carStanding(review({ release, hold: 'a red train' }), true)?.kind).toBe('held');
  });

  test('no other step and no closed review speaks for a car', () => {
    expect(carStanding(review({ hold: 'h' }), false)).toBeNull();
    expect(carStanding(review({ hold: 'h' }, { status: 'completed' }), true)).toBeNull();
  });

  test('the step release is named as a return, in words the stations use', () => {
    const words = Object.values(RETURN_STEP).join(' ');
    expect(RETURN_STEP.label).toBe('Return this step');
    expect(words).toContain('does not release the car');
    expect(words).not.toMatch(/\b(yard|dock)\b/i);
  });
});

// The server finds a car's review by slug, then by title (`car::find_step`);
// a car whose step carries no slug was shown the old "Release this step" and
// no car release (review b10a6b8c F2).
describe("which step is a car's review", () => {
  const legacy = { id: 's1', title: 'Open for review' };
  const slugged = { id: 's2', title: 'Review it', spec_slug: 'review' };
  const car = (...steps: object[]) => ({ kind: 'ship-a-change', steps: steps as never });

  test('a step with no slug is found by its title', () => {
    expect(carReviewStepId(car({ id: 's0', title: 'Build' }, legacy))).toBe('s1');
  });

  test('the slug wins over the title, as the server reads it', () => {
    expect(carReviewStepId(car(legacy, slugged))).toBe('s2');
  });

  test('a step of another protocol with the same title is no car review', () => {
    expect(carReviewStepId({ kind: 'backlog-item', steps: [legacy] })).toBeNull();
    expect(carReviewStepId({ steps: [slugged] })).toBeNull();
    expect(carReviewStepId(car({ id: 's0', title: 'Build' }))).toBeNull();
  });
});
