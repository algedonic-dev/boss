# Priority bands — the words are ranges over a number

Design 67f17da0 (David, 2026-10-31, backlog 9ca42fe5) makes priority an
integer **0..=1000, and higher drains first** (D1), and makes a word
such as Critical, High or Standard a BAND: a named contiguous range over
that number, declared here, one file per band (D2). The number orders
the work; a band's flags only say which boards, alarms and guards it
appears in. `<name>.toml` holds one band whose `name` is the file name, and a
`version`: an edited band bumps it, and the seed refuses an edit
without a bump, naming the field.

## What reads it today

As of 2026-12-13 (backlog 9ca42fe5), a packet's priority is a NUMBER,
set, stored and SERVED as one: every read gives `priority` as an integer
0..=1000 with `priority_band` beside it on a job read, and every event
recorded from here carries that integer. Events before it spell one of
the four old words, which still reads as the number it migrated to, so
the log rebuilds to the same rows. `job::Priority` is a u16
(car 2b-2b-2a); `jobs.priority_number` holds it and every read selects it
(car 2b-2b-2c), and since the writers car every write names it, so a
number between the old words — a High 500, a Critical 750 — is admitted
at the create, the job PUT and the priority door, stored, and served as
itself with `priority_band` beside it. The TEXT `jobs.priority` column
stays only because it is NOT NULL behind a CHECK of the four old words:
it holds the old word at or below the number
(`boss_jobs::priority::stored_word`), which nothing reads, until the car
that drops it. A saved view shows the number and filters on it; a band's
name or an old word in its filter is read as the numbers it names
(`boss_core::priority::numbers_named`). `boss job priority` takes a number 0..=1000 or a
band's name (which sets its `default`: `high` sets 500); it and the
bundle parent raise send the priority as the wire serialises it, the
number (note_raise_parent_wire). The create, the job PUT and the priority
door take the same two from any caller. They refuse `emergency`, `urgent`
and `scheduled` 422, naming the band and the number to send (D4,
`boss_core::priority::refuse_old_word`), and any other text naming the
bands. A value read from a name is stored and recorded as its number, so
no event spells a band.

What orders by the number: the station queue's discipline and the
bundle raise (car b1a0a277), the CLI's drain order — NEEDS YOU, MY WORK,
the dock walk and `dispatch --next` (car fbf58ac3) — and the URGENT
FIRST door's candidate order. What reads a band's flag: escalation and
the receiving region's tally (`triggers_escalation`, car 2b-1), the top
board's OUTRANKS row (car 1616f91b), the gate line's front tier and
NEEDS YOU's outranking count (`outranks_standard`), and the URGENT FIRST
door (`first_dispatch_guard`, car b1a0a277). Three readers ask about one
old word inside Critical — the company-outcome share and the outcome
claims give an emergency its own lane, the diagnostic drain takes urgent
first — and ask it by name, `is_emergency` and `is_urgent`, answered
from the number. Since
car 2b-2a (2026-12-07) the web's readers — `jobs/position.ts`,
`me/assignments.ts`, `it/yard/human-needs.ts`,
`it/receiving/receiving.ts` and the `Job` type — read the stored word
through the web's one reader, `apps/web/src/jobs/priority.ts`
(`priorityRank`, `priorityRankOr`, `isUrgent`, `isStandard`), each with
the same answer as the table it replaced. Its `PRIORITY_WORDS` is the
web's copy of the drain order, held equal to the registry by
`the_web_priority_reader_ranks_as_the_registry.rs`, so car 2b-2 changes
one web file, not four. Since car 2b-2b-1 (2026-12-07) that reader takes
the NUMBER the next car serves as well as the word (`priorityNumber`,
`priorityBand`, `escalates`, `priorityText`), reading a word as the
number it migrates to, so today's wire ranks and prints as before; it
holds the web's copy of each word's number and of the bands, both held
equal to this directory by the same test. Every web read that refused or
dropped a non-string priority — the Needs-You board, My Day, the
department tables, receiving, the station floor — now reads either, and
the receiving tally counts the band that escalates, emergency included,
as the Rust region does (backlog cff9ba35). What reads the directory:

- `boss_core::priority`, the one reader, compiled in by boss-core's
  `build.rs`;
- every job read (`GET /api/jobs`, `GET /api/jobs/{id}` and the reads
  that hand out its `JobDetail`, `GET /api/jobs/live`), which serves
  `priority_band` — the band the number falls in, with its label and
  three flags — beside `priority`, the number itself;
- `boss job priority`, and since 2026-12-17 the jobs API wire
  (`job::Priority`'s `Deserialize`), which read a band's name as its
  `default`;
- `GET /api/priority-bands`, the rows with each band's ceiling, under
  the workflow read;
- `boss-platform-workflow-seed`, which publishes the directory into the
  `priority_bands` table insert-if-missing by (name, version), each
  publish a `jobs.priority_band.published` fact. Nothing reads the
  table yet; `the_priority_band_table_is_the_directory_pg` pins it equal
  to the compiled directory;
- `infra/lint/priority-is-read-through-its-reader.sh`, which REFUSES
  every such line in Rust (since car 2b-1) and in TypeScript and Svelte
  (since car 2b-2a), held on the trunk or not, outside the two readers —
  any line that compares a
  `Priority::` variant (`==`, `!=`, a match arm, guarded or not,
  `matches!`) or match a quoted `urgent`/`emergency` in one of the
  shapes the trunk's word and rank tables take — an equality, a match
  arm (guarded or not), a `matches!`, an alternation (a TypeScript union
  included), a `case`, a `("urgent", 1)` pair or an `urgent: 1` key.
  The variant or word counts bare or wrapped in `Some(…)`, so
  `== Some("urgent")` and a `Some("emergency") =>` arm are seen, and a
  variant counts path-qualified too (`boss_core::job::Priority::Urgent`).
  Behind an equality it counts inside any call or reference,
  `rank(p) == rank(Priority::Urgent)` included; it counts the
  let-patterns (`if let`, `while let`, `let … else`), the `.eq`/`.ne`
  methods (and `.eq_ignore_ascii_case` on a word) with the operand on
  either side, `Priority::Urgent.eq(&p)` and `"urgent".eq(w)` included,
  and an import of the variants by glob, group or alias, or of one
  variant alone, `use …Priority::Urgent;`, with a path before the type
  or none, `use Priority::Urgent;` and `use Priority::*;` included
  (reviews 1157e2b7, feca7480 and 77be069f). It does not count an
  ordering of ranks (`<`, `<=`), a
  test's `assert_eq!`, the type's own import, or an import spread one
  name per line. Nor does it see these, which do compare: `Self::Urgent`
  inside an impl for the type, a variant array's `.contains(&p)`, a
  variant reached through a const or a type alias, the rank number
  (`rank(p) == 1`), a raw string or a word in capitals; and, from review
  77be069f, one line each:
  - fully-qualified call syntax, `PartialEq::eq(&p, &Priority::Urgent)`
    or `str::eq("urgent", w)`;
  - a left operand followed by a method call,
    `Priority::Urgent.word() == w` or `"urgent".to_owned() == w`;
  - a word reached through a const, `const URGENT: &str = "urgent";`
    then `w == URGENT`.

  Those are for the review to catch. It does count, wrongly but loudly,
  a compared variant of another type whose name ends in `Priority`,
  `BulletinPriority::Urgent == b` (no line in the tree has it). It also
  counts a counter's initialiser and display text that
  hold an unquoted `urgent: 0`, which a line cannot tell from a rank
  table. It does not see a word written as a value (an argument, an
  assignment, a field, a default or closure such as
  `unwrap_or_else(|| "urgent")`: a writer, car 2b's), a bare list of
  the words, a word after a bar whose left side is a bare type name, or
  an arm split across lines; its header lists each shape, and a fixture
  test pins each one.

The rest of the plan (D7) is owed on backlog 9ca42fe5, as of
2026-12-13:

- the variant-named consts are deleted, keeping the word each number was
  recorded under (`boss_core::priority::word`), which a bounded close's
  digest is reproduced with;
- the TEXT `jobs.priority` column and its trigger are dropped once every
  image a deploy can roll back to reads and writes `priority_number`
  alone (`boss-views`, its last reader, moved to the number);
- car 3, the 2026-10-31 sweep's items move to High, each by the
  priority verb, and the per-handler band choice.

## The keys

The right column is what each key drives once its reader lands (car 2),
as D2 defines it.

| key | what it will drive |
|---|---|
| `name` | the band's id, the file name; the string a verb or a rule names |
| `version` | the row's version, 1 or above: the seed publishes insert-if-missing by (name, version), so an edit is a bump |
| `label` | the word a surface prints |
| `floor` | the lowest number in the band; the band runs to the next band's floor less one, the top band to 1000 |
| `default` | the number a packet gets when a filer or verb names the band instead of a number |
| `meaning` | when the band is the right one, printed by triage and by the dispatch guard's refusal |
| `outranks_standard` | the band is listed on the top board and in `boss orient`'s outranks row — a board flag, not the drain order: High drains before Standard by its number with this flag false |
| `triggers_escalation` | the escalation router fires for it |
| `first_dispatch_guard` | the URGENT FIRST guard: a dispatch of work below this band is refused while the actor holds ready work in it |
| `expires_after_hours` | optional: how long a priority in the band holds after it was last set or reaffirmed. Past it, an open backlog item with no car in flight lapses to the band below (`jobs.urgent_item_watch`, hourly), except an alarm a machine filed whose fault no machine has read ended. Left out, the band never lapses |
| `max_open` | optional: how many open backlog items the band holds. A person or an agent filing or raising one more is refused, and the refusal lists the items that could be lowered to make room. An alarm a machine files is let in, and its record says by how much the band is over. Nothing is lowered to get back under. Left out, the band has no limit |
| `[migrates_from]` | each word of the old closed enum this band absorbs, and the number it becomes |

## The rules a set of bands keeps

The bands must cover the range with no gap and no overlap: the lowest
floor is 0, each default and each migrated number sits inside its own
band, and every word of the old enum (emergency, urgent, standard,
scheduled) migrates into exactly one band. A window that could not work,
of 0 hours or on the lowest band, is refused too, and so is a limit of 0. **Adding a band is dropping
a file in**; the wide gaps between floors are there so a new band fits
without renumbering a packet.

`boss_core::priority` is the one reader (D3). boss-core's `build.rs`
compiles every `*.toml` here in, so the directory is the roster and a
running binary answers without a checkout. The reader refuses, at
parse, a set of bands that breaks any rule above, and its tests pin the
three rows David decided.
