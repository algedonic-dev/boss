/// The web's ONE priority reader (backlog 9ca42fe5, design 67f17da0 D3,
/// car 2b-2a, 2026-12-07).
///
/// WHY. Car 2b-1 moved every Rust reader of a packet's stored priority
/// word onto `boss_core::priority`; the web kept four tables of its own
/// (`jobs/position.ts`, `me/assignments.ts`, `it/yard/human-needs.ts`,
/// `it/receiving/receiving.ts`) and a union in `jobs/types.ts`, which
/// already disagreed on where an unknown priority sorts. Each now reads
/// here, so a change of what is stored is an edit to this file, and
/// `infra/lint/priority-is-read-through-its-reader.sh` refuses a web line
/// that compares a priority word anywhere else, as it does in Rust. This
/// file and `boss_core::priority` are the two places allowed to.
///
/// THE NUMBER BEFORE IT ARRIVES (car 2b-2b-1, 2026-12-07). The next car
/// stores a number 0..1000 in place of the word and serves it as
/// `priority` (D1, D5), and readers ship before writers. Measured on
/// origin/main 7230257e, the web was not ready for it: `human-needs.ts`
/// and `me/assignment-read.ts` threw on a priority that is not a string,
/// so the Needs-You board and My Day would have read as failed whole the
/// day it landed; `departments/department.ts` refused the row; and
/// `receiving.ts` and `it/tree/station-floor.ts` read a number as none.
/// Every reader here now takes the number or a stored word, and a word
/// reads as the number it migrates to (D6). Since 2026-12-13 every read
/// serves the number, so the four old words print as `Critical 900`,
/// `Critical 800`, `Standard 200` and `Standard 100`.
///
/// THE REGISTRY LIVES TWICE. The web cannot reach the Rust reader, so the
/// stored words in drain order (`PRIORITY_WORDS`), the number each
/// migrates to (`PRIORITY_MIGRATED`), the top of the range
/// (`PRIORITY_MAX`) and the bands (`PRIORITY_BANDS`) are the web's copy
/// of `infra/platform/priority-bands/`, and
/// `the_web_priority_reader_ranks_as_the_registry.rs` holds each equal to
/// it (CLAUDE.md §9a). Keep each on the lines that test reads. Reading
/// `GET /api/priority-bands` (served since car 2a) is the collapse.

/// The top of the range; the bottom is 0, and higher drains first (D1).
export const PRIORITY_MAX = 1000;

export const PRIORITY_WORDS = ['emergency', 'urgent', 'standard', 'scheduled'] as const;

/// A priority word as a packet was served before 2026-12-13.
export type PriorityWord = (typeof PRIORITY_WORDS)[number];

/// A priority as a read serves it: the number (D1), or the word an older
/// server sends during a roll.
export type Priority = PriorityWord | number;

/// The number each stored word migrates to (D6), in `PRIORITY_WORDS` order.
export const PRIORITY_MIGRATED: Readonly<Record<PriorityWord, number>> = { emergency: 900, urgent: 800, standard: 200, scheduled: 100 };

/// A band as the web reads it: the registry row's name, label and floor,
/// and its `triggers_escalation` flag.
export type PriorityBand = Readonly<{ name: string; label: string; floor: number; escalates: boolean }>;

/// The bands, highest floor first, one per line (D2).
export const PRIORITY_BANDS: ReadonlyArray<PriorityBand> = [
  { name: 'critical', label: 'Critical', floor: 700, escalates: true },
  { name: 'high', label: 'High', floor: 400, escalates: false },
  { name: 'standard', label: 'Standard', floor: 0, escalates: false },
];

const WORDS: ReadonlyArray<unknown> = PRIORITY_WORDS;

function isWord(p: unknown): p is PriorityWord {
  return WORDS.includes(p);
}

/// The number `p` stands for: a whole number 0..PRIORITY_MAX as itself,
/// a stored word as the number it migrates to, anything else `null` —
/// the web's `boss_core::priority::on_wire`.
export function priorityNumber(p: unknown): number | null {
  if (typeof p === 'number') return Number.isInteger(p) && p >= 0 && p <= PRIORITY_MAX ? p : null;
  return isWord(p) ? PRIORITY_MIGRATED[p] : null;
}

/// The station rank of `p`, lower drains first, or `null` for anything
/// that is not a priority: the number counted down from the top, so a
/// higher number drains first and the stored words keep their order.
export function priorityRank(p: unknown): number | null {
  const n = priorityNumber(p);
  return n === null ? null : PRIORITY_MAX - n;
}

/// The rank of `p`, or of `otherwise` when `p` is not a priority: each
/// caller says what an unknown or missing priority means for it, as it
/// did when it kept its own table (backlog e7f584ab pins each caller's).
export function priorityRankOr(p: unknown, otherwise: PriorityWord): number {
  return priorityRank(p) ?? PRIORITY_MAX - PRIORITY_MIGRATED[otherwise];
}

/// The band `p` falls in — the one with the highest floor at or below
/// its number — or `null` for anything that is not a priority.
export function priorityBand(p: unknown): PriorityBand | null {
  const n = priorityNumber(p);
  return n === null ? null : PRIORITY_BANDS.find((b) => b.floor <= n) ?? null;
}

/// Does `p` fall in the band that escalates — Critical, emergency and
/// urgent alike? The question the Rust receiving region asks through the
/// band's flag (review 1157e2b7, B1); the web asked the urgent word alone
/// until backlog cff9ba35.
export function escalates(p: unknown): boolean {
  return priorityBand(p)?.escalates === true;
}

/// Is `p` the ordinary priority a surface does not call out? For the
/// number every read serves, its band is Standard, so a scheduled chore
/// at 100 is not called out; for a word, the standard word alone.
export function isStandard(p: unknown): boolean {
  return typeof p === 'number' ? priorityBand(p)?.name === 'standard' : p === 'standard';
}

/// What a surface prints for `p`: a string as the read served it, as
/// every surface printed the stored word; a number as its band's label
/// and the number (`Critical 800`); `null` for nothing to print.
export function priorityText(p: unknown): string | null {
  if (typeof p === 'string') return p.trim() === '' ? null : p;
  const band = priorityBand(p);
  return band === null ? null : `${band.label} ${p}`;
}
