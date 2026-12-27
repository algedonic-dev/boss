// A held car's review step carries two acts that shared one word
// (backlog d13c6642; fddcda35). Releasing the CAR lifts its hold, on its
// review's verdict, through POST /api/jobs/{car}/release. Releasing the
// STEP hands the review back to its station, and took that verdict off:
// emp-david pressed it three times meaning the first. So this step's page
// offers the car's release under the word, and calls the other a return.

type ReviewStep = Readonly<{
  status: string;
  metadata: Readonly<Record<string, unknown>>;
}>;

type PacketStep = Readonly<{ id: string; spec_slug?: string | null; title?: string }>;

/** As much of a packet as says which of its steps is a car's review. */
export type Packet = Readonly<{ kind?: string; steps?: ReadonlyArray<PacketStep> }>;

const CAR_KIND = 'ship-a-change';
const REVIEW_SLUG = 'review';
/** `boss_jobs::car::REVIEW`, the title a car's review step carried before
 *  steps carried their slug. */
const REVIEW_TITLE = 'Open for review';

/** The id of `packet`'s review step, found as the server finds it
 *  (`boss_jobs::car::find_step`): the first step with the slug, else the
 *  first with the title, so a car whose step carries no slug still has
 *  one (review b10a6b8c F2). `null` for any packet that is not a car: a
 *  step of another protocol with the same title is no car's review. */
export function carReviewStepId(packet: Packet): string | null {
  if (packet.kind !== CAR_KIND) return null;
  const steps = packet.steps ?? [];
  const found = steps.find((s) => s.spec_slug === REVIEW_SLUG) ?? steps.find((s) => s.title === REVIEW_TITLE);
  return found?.id ?? null;
}

/** What this step says of its car: held, with the reason; released, by
 *  whom and on which review; or `null` — it is no open car review, or
 *  nothing has held it. */
export type CarStanding =
  | Readonly<{ kind: 'held'; reason: string }>
  | Readonly<{ kind: 'released'; by: string | null; review: string | null }>
  | null;

const said = (v: unknown): string | null => (typeof v === 'string' && v.trim() !== '' ? v.trim() : null);

/** The hold as `boss_jobs::stranded::marked` reads it: a reason, or a
 *  bare mark with none; `false`, `null` and a blank are no hold.
 *  `carReview` is whether this step is its packet's car review
 *  ({@link carReviewStepId}), which the step alone cannot say. */
export function carStanding(step: ReviewStep, carReview: boolean): CarStanding {
  if (!carReview || (step.status !== 'ready' && step.status !== 'active')) return null;
  const { hold, release } = step.metadata;
  const reason = said(hold) ?? (hold === true || typeof hold === 'number' ? 'no reason recorded' : null);
  if (reason !== null) return { kind: 'held', reason };
  if (typeof release !== 'object' || release === null) return null;
  const record = release as Record<string, unknown>;
  return { kind: 'released', by: said(record['by']), review: said(record['review']) };
}

/** The step release's words on a held car's review. */
export const RETURN_STEP = {
  label: 'Return this step',
  title:
    'Returns this review to its station for another holder. It does not release the car: the car stays held.',
  question:
    'Why are you returning this review step? It goes back to its station and the car stays held. ' +
    "To let the car board, cancel and use the car's release on this page.",
} as const;
