# The standing security policy

**Authority**: design `e66050b2`, *The standing security policy: seven
clauses that may decide a risk question, nine limits each must keep, and
what stays yours*, answered by David on 2026-12-03 (all three questions;
Q1 with words of his own, folded below). It answers backlog `bde10e36`,
from design `2399a2c7` Q3. This file changes only by a design David
answers (E10), and every later change cites that design here. The clause
ids are permanent: a removed clause is struck in place, keeping its id,
and an id is never reused. The test
`crates/core/boss-testing/tests/the_security_policy_clauses_are_unique_and_cited.rs`
holds every id unique with no gap in its numbering, and every D clause
and L limit cites a design. It cannot see a clause rewritten in place
under its old id.

Changed 2026-12-11 under `197882a9` (David's decision of 2026-12-01,
which he confirmed that day): L7 is struck and L10 states the
independence rule the review doors enforce (backlog `3a591bc0`).

## Status, as of 2026-12-03: it runs beside David and decides nothing

David answered Q3 "beside you first". Until every condition below holds,
**every risk question goes to David**, exactly as before this file
existed; the policy only records what it would have answered.

1. Before David answers a risk question, the design reviewer records the
   clause it would cite (or that none covers it) and the answer that
   clause would give.
2. The policy starts to decide only when ten such recorded answers in a
   row match David's, the reviewer step (backlog `8d1ae07b`, open as of
   2026-12-03) and the decided-for-you drawer with its 48-hour veto
   (backlog `d66bbe3b`, open as of 2026-12-03) are live, **and David
   says so once**.
3. A clause whose recorded answer differs from David's even once is
   struck, and comes back only by a design David answers.
4. Ten is a guess: it measures agreement on questions the clauses were
   not taken from. It is looked at again on 2027-01-31. The cost, at the
   test's rate of 13 in 81, is about sixty more risk questions to David
   first; the alternative he passed over was to start as soon as both
   builds are live, with only the veto behind it.

Who enforces the routing is `8d1ae07b` (the server refuses a risk answer
without a known clause, and one from the question's filer or builder).
Nothing in this file builds that, and the limits below are limits on
deciding, not claims about what any live gate already refuses.

## How a reviewer uses it

A clause has one verdict: **the proposal stands as written.** The policy
never says no. A question that no D clause wholly covers, that fails any
L limit, or that meets any E line is direction and goes to David
(`2399a2c7` Q3). Questions on one design that stand or fall together
travel together. If two of the options offered both satisfy the policy,
it goes to David. Doubt goes to David.

Each time a clause is cited, also ask whether it needs to change (David,
Q1: "We will get more refined rules over time. We should always ask if a
clause needs to be changed."). A clause that reads wrong, too wide or too
narrow, is not stretched or narrowed in the citing: the change is a
design David answers, and until then the question goes to him.

## The clauses that decide (D)

- **D1. A refusal added or a reach removed.** Covers a proposal that only
  adds a refusal or takes reach away from a program, a rule source or an
  agent. Does not cover: a change to who holds which privilege
  (`71f1113a` Q1: narrowing is not exempt); anything that removes a
  recovery path, a person's way in, or a way past a hold; anything
  binding David himself. From `11e60367` q3-when (changes that narrow
  defaults ride as ordinary cars) and `308ccde1` (revoking "never widens
  exposure").
- **D2. A refusal David decided stays.** Covers a proposal to leave
  standing, unchanged, a refusal that a design David answered put there.
  Does not cover a refusal an agent decided or nobody answered. From
  `788a8963` Q1, which kept `ac162341` Q1.
- **D3. A secret leaves a place that runs branch code.** Covers
  unmounting a secret from a process that runs branch-controlled code,
  when the act that needs it moves to a step that runs main-only code.
  Does not cover a new secret, scope, issuer or service account. From
  `21062f95` Q2 and `34218cf9` Q1.
- **D4. An act through a passkey door that exists.** Covers using an
  existing approval verb as it stands, with its own plan and its own
  passkey for each act. Does not cover a new verb, parameter or target
  class, or an exception to a decision. From `17835005` q1, q3, q4.
- **D5. Moving readings on a signed storage plan.** Covers growing a
  volume or tagging a disk: the signed plan holds target, size or tags,
  limits and verdict; readings that move are shown, not compared; they
  are judged on fresh reads at the write, and worse or unread refuses.
  Does not cover deletion, or the names in the direction that can take a
  disk away, which stay signed. From `3394d3b1` Q1, Q2 and `509ff5e1`
  Q1, Q2.
- **D6. One more read through a door that already makes it.** Covers a
  fixed check reading one more thing, read-only, when its own door and
  identity already read that thing, and no reading can act or clear an
  alarm. Does not cover a new route, grant, reader or secret value. From
  `2c8ab3e7` Q2 and `e3305085` Q1 (use the existing scoped read verb).
- **D7. Two standing yeses David gave by name.** (a) A new runtime
  receipt kind, registered as a proof-observer row, published under the
  runtime's own workload identity, on a held car reviewed by a distinct
  non-author: `236d6dde` Q1. (b) Publishing an unheld operating rule:
  `e41d96c6` Q1. Neither covers review independence, account or
  credential allocation, or money, which `e41d96c6` Q1 holds for David's
  passkey, nor a trust bound, which never becomes a rule row (its D2).

## The limits every yes must keep (L)

Failing one refuses nothing. It sends the question to David.

- **L1. Least privilege.** The narrowest identity that does the act; no
  existing one is widened. `abf9eeae` Q1, `10a26c47` Q1.
- **L2. Destruction.** A destructive act has a declared verb, a rendered
  plan, David's passkey on it, one use, minutes, and a fresh judgement at
  the write. `17835005` q1 to q4, with D5 the only softening. Tidying is
  not destructive (below).
- **L3. Control planes.** No new root or destructive power on cp-1..3
  beyond `649827d1` Q1. Also `3627da44` Q1, `9949e9f3` Q1 (workers
  only), `e16e359b` Q2.
- **L4. Secrets.** No secret value in a packet, journal, transcript or
  branch-code container; what the estate can mint, the broker delivers;
  root material is placed by David alone. `835c0c9c`, `21062f95` Q2,
  `34218cf9` Q1.
- **L5. Own identity.** An agent signs and writes as itself, never as a
  person or another agent. `abf9eeae` Q1, `43dae74a` Q1 and Q4,
  `d1ea7d0c` Q2.
- **L6. Privilege.** A policy grant, scope or override changes only by a
  change-a-privilege packet, passkey-signed by someone not its filer,
  both directions. `71f1113a` Q1, Q2.
- **L7. (struck 2026-12-11, replaced by L10)** It read: nobody who
  filed, built or repaired a thing reviews, releases or approves it
  (`64ca9467` Q1, `71f1113a` Q1, `236d6dde` Q1). It contradicted
  `197882a9`, which every review door enforces, so sessions refused
  reviews the doors admitted (backlog `3a591bc0`).
- **L8. The outside.** Opening or closing a public road is David's own
  act and no agent's (`8b43be21` Q1). On the support protocol nothing is
  sent without his passkey on the words (`3a89774d`); it covers that
  protocol and the ones Agent B helps run, not every transport.
- **L9. Break-glass.** It restores only a person on the named list, or a
  service's denied policy read. `db093f72` Q1 to Q3.
- **L10. Independence.** A change's most recent editor (the agent of
  the run whose green last moved its head, else its `built_by`) does not
  review, release or approve it. Earlier editors, its filer and its
  original builder may. This is the one predicate every door judges
  (`crates/core/boss-jobs/src/eligibility.rs`), so a seat a door admits
  does not refuse the review on its own reading. `197882a9` (David,
  2026-12-01: "a change's reviewer may not be its most recent editor;
  earlier editors may"), confirmed by David in the cockpit on
  2026-12-11: "Only the latest editor is the new rule" (backlog
  `3a591bc0`).

### Tidying is not destructive (David, Q1)

David added to Q1: "clean up activities that say remove scratch files or
other shouldn't be considered destructive, but also our protocols should
add auto-tidying in general, so all of the activities should be approved
via protocol and policy anyway". So removing scratch files, and residue
like them that the work itself left (a scratch directory, a temporary
worktree, a build cache), is not a destructive act under L2 or E3, and a
question that is only about such tidying is not a risk question on that
account. Read narrowly, as this fold reads "or other": residue holding
the only copy of a record, a log or any evidence is not tidying, because
removing the only copy is the loss CLAUDE.md's "Quiet is not free"
names. Tidying is meant to be done by the protocols themselves, as a
step each protocol declares, so that every such act is approved by
protocol and by this policy rather than case by case. As of 2026-12-03
no protocol-wide auto-tidying exists; building it is its own item.

## What it deliberately does not cover (E): these stay David's

- **E1. Credentials and identities:** any new, changed or chosen
  credential, login, principal, holder, session lifetime or service
  account.
- **E2. Authority:** a new grant, route, writer, reader or root program;
  a wider App or role; which role an agent holds; what a harness
  permits; a loosened guard; who may take another's work.
- **E3. Destruction:** a new verb or scope, any deletion with no
  passkey, any unattended removal, anything on a control plane. Tidying
  is not destruction (above).
- **E4. Money:** every movement, posting, reopening, definition of
  available funds, and purchase. No clause moves money.
- **E5. Departures:** anything that amends, excepts or reads afresh
  something David decided.
- **E6. Roads in and out:** public exposure, sign-in, break-glass,
  recovery, lockout, and a removal that leaves no way to work while the
  API is dark.
- **E7. Signatures and holds:** who signs, at what assurance, for how
  long, replay of a signed act, a hold a person lifts, a limit on David
  himself.
- **E8. Delegation:** who may decide for David. Design `697e9443`
  (2026-11-30) answered it: the 2026-11-22 order ends, and `2399a2c7`'s
  per-class setting is the one record of what may be decided without
  him; a risk question with no published clause never goes to an agent.
  This policy supplies those clauses and changes nothing in that
  routing.
- **E9. Outbound and publication.**
- **E10. This policy**, which changes only by a design David answers.

## The five phrases are limits, not rules (Q2)

`2399a2c7` Q3 named five phrases: least privilege, no standing grant, a
person's passkey for destructive, irreversible or money-moving acts,
secrets stay in their store, an agent's account is its own. David
answered Q2 that they are **limits that send a question to him**, not
rules that decide: read as rules, three answer differently from him. The
exceptions he has already made stand exactly as he made them and are
precedent for nothing else. This amends the words of `2399a2c7` Q3, not
its routing.

| Phrase | Decisions of David's it conflicts with | Here |
|---|---|---|
| least privilege | `35a8b369` Q3 (agents stay platform-admin until he orders it); `e16e359b` Q1 (full-root pod); `ac03ddee` Q2 (every seat holding platform-admin may change routing rules) | L1; all three stand; E2 |
| no standing grant | `242e1a9e` Q1, `e41d96c6` Q1, `236d6dde` Q1, `35a8b369` Q3, `15cc9684` Q1 (a signed act replayed for 7 days), `ac03ddee` Q2 | kept only inside L2 for signed plans; D7 names two; the rest stand, E2 and E7 |
| passkey for destructive acts | `97add747` Q1, `0e0e2e8c` Q3, `66217dd8` Q2, `f4cf4915` Q1, `aef3c466` Q1 and Q3, `89ffbed5` Q8 | L2 sends new ones to David; all seven stand and widen nothing |
| passkey for money-moving | `e41d96c6` Q1 and `c7b723f5` Q2 agree as far as they go; no general rule | E4 |
| secrets stay in their store | `43dae74a` Q5 (one login renewed by hand meanwhile); `6f3ef63c` (a login in a private writable cache); `9949e9f3` Q2 (join config derived in memory) | L4; all three stand; E1 |
| own account | `d1ea7d0c` Q1 (an agent reads through David's browser while he is there) | L5; it stands; E5 |

Passkey on a privilege change (L6) also meets `308ccde1`, where a revoke
of an automation read tier takes no passkey; that is a different table
and it stands.

## The evidence it rests on

The design tested every risk question David answered from
2026-11-22T18:35Z to 2026-11-30T19:16Z: 81 on 56 designs. D1 to D7
decide 13, none differently from his answer, and only six of those are
evidence (the other seven are in the text a clause was taken from, or
were answered before it). 68 go to David by an E line. Clauses drafted
and cut because they answered otherwise than he did, or would have said
yes to too much, are listed on the design with the question each failed
on; the table there is the measurement, and this file does not copy it.
The test can hardly find a clause that permits too much, because David
changed only one of the 81 proposals; Q3's run beside him is what
measures that.
