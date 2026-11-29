# infra/platform/automations/ — every automation that writes, and its role

One file per `automation:*` id that writes to the system of record,
carrying the role that automation signs as today. The automation half of
the agents registry (`automation_actors`; backlog ddf0773e, design
abf9eeae car 1, decided 2026-10-01).

**Why it exists.** Every machine caller asserts `platform-admin` in its
own `x-boss-user`, and every service believes it: the role is a string
spelled in ~57 files, which nothing can audit or narrow. The design moves
the role onto the record — a service resolves the caller's role from a
registry rather than the header (car 2, report mode first). People have
employee rows and agents `agents` rows; until this directory the
automations had no row anywhere. **These rows change no one's access:**
each carries the role its caller already asserts, and nothing decides on
one until car 2's resolver.

**Published by `boss-platform-workflow-seed`**, the same binary and the
same start as the stations, step plugins, cadence and delivery policy —
this directory is found as the sibling of `--seed-path`. INSERT-IF-ABSENT,
and one field placed: a row the deployment already holds is KEPT as it is
(the instance is the truth, design e187198f), and the seed's report line
names every declared field the live row differs on. So narrowing a role
in a running instance survives every boot; changing one here changes only
a fresh database. The exception is `station`, which is not authority but
the tree's own data: a held row standing anywhere other than its file's
`station` is PLACED there on the next start, with one `automation.placed`
fact (backlog 096a4354; the rows that predate the column held none).
Moving an automation to another station is an edit to its file here.

## Readers, and three rows narrower than they sign (2026-10-07)

The first 24 rows came from a week of the audit log, which lists who
WROTE. The resolver's own tally (`GET /api/jobs/actor-role-reports`) then
named five automation ids with no row, every one of them only reading —
the two host converges and the units observer asking the estate registry
for their node's roles, the recorded probe's reader, and the disk sweep's
train read — and a tree scan found eleven more that had not called in
the window. All sixteen are
rows now. A reader holds `audit-readonly`, the role `sor_reader_header`
already signs it with. The daily ML batch adds the existing anonymous-default
`guest` role (ca356c79), recording its own previously unnamed caller without
granting privileged authority. Its unit assertion does not authenticate a
principal or establish prediction provenance; the native clean watch remains
a separate proof.

Three rows hold LESS than their script asserts: `disk-floor-sweep`,
`prune-registry-versions` and `machine-token-deposit` send
`platform-admin` in their header and make one read each. Their rows hold
`audit-readonly`, each file says why, and nothing decides on a row until
the resolver enforces — until then the tally shows `would_deny` for any
request the narrower role would have refused. One writer,
`cluster-watchdog`, holds `platform-admin` because no narrower role is
granted a write today; that is the role it signs, not a default. Two more
did until 2026-10-10 — `install-smoke` and `observe-codebase`, whose
scripts ran only as copies installed by hand on no host, and were deleted
with their rows (backlog 44b2087e). A deployment that already holds those
rows keeps them (insert-if-absent); nothing signs as either.

**The roster is held to the tree** by
`every_script_sender_signs_as_a_registered_automation` (boss-testing): a
script under `infra/` that signs as an `automation:` id no row answers
for fails there, naming the id and the line. It does not see an id signed
from Rust or from a manifest's env, and it lists the one shape it cannot
hold — an ops verb that signs its estate read as `automation:<its own
name>` — as a debt.

**A rule needs no row.** `rule:<name>` on the wire is
`automation:rule:<name>` on the record, and the dispatcher's row answers
for the family through `signs_for`. The resolver reads that field since
2026-10-07; before, it compared ids for equality and reported every
firing rule as unregistered.

## A row

```toml
[[automation]]
id = "automation:gate-runner"     # the id it signs as; the file is named after it
role = "platform-admin"           # the role it signs as today — a Class code under (employee, role)
description = '...'               # what it is and where it runs
signs_for = "automation:rule:"    # optional: the prefix of ids it signs one per firing
```

**A family is one row.** The dispatcher signs every write a rule fires as
`automation:rule:<name>`, and the ops runner each pass as
`automation:ops-runner:<host>:<moment>-<pid>`. A row per member would copy
the `dispatcher_rules` registry (tenant rules included) into this one and
drift from it the day a rule is authored, so the signer's row declares the
prefix in `signs_for` and answers for every member.

**A member has a shape, and that is not enough to trust it** (review
ed9181b4, 2026-10-07). Since 2026-10-10 both readers hold a family to
`boss_core::role_of_record::is_family_member`: the prefix must be
`automation:<slug>:` and the tail `:`-separated `[A-Za-z0-9-]` segments,
so `rule: `, `rule:../../x` or a name carrying U+202E is unregistered
rather than the dispatcher at `platform-admin`. But a well-formed member
is still a name the CALLER typed, and the estate machine token lets its
holder assert any `x-boss-user`. **Before the resolver enforces (car 4,
row H), a row — exact or family — must be trusted only for a caller whose
identity a credential bound**, as the probe reader's slot already is: the
authenticated service identity equals the resolver's
`RoleRecord.actor_id`. Without that, an agent narrowed to its own role
regains `platform-admin` by signing as `rule:x`.

## A recorded read tier (2026-10-18)

A role is not an access tier. `access_tier = "auditor"` on a row is the
one tier a row may RECORD (backlog f21804d8, design 600c07d7, decided
2026-10-17): the existing read-only machinery tier, which the operator
doors' reads admit and their writes refuse. There is no `operator`
value, the column's CHECK and the loader both refuse any other word, and
no row in this directory carries one — the column is a mechanism, and
recording a tier is an owner's act with its own review.

Its one reader is `boss_jobs::agents::automations::recorded_reader`
(and `resolve_recorded_reader` / `reresolve_recorded_reader` over the
registry port). It answers only an EXACT `automation:<slug>` row that
records a tier — never a family member through `signs_for`, never an id
a caller asserts in a header, never a tier inferred from `role` — and it
makes a caller of the row's own role, so every policy grant a read asks
is still asked of that role. Re-resolving refuses a row whose role or
tier changed, or which is gone, since the first answer.

The seed treats the field like the others: inserted with a fresh row
(and carried on its `automation.declared` fact), never stamped over a
held row and never revoked by a bundle that omits it — the report line
names `access_tier` when they differ.

**A held row's tier changes through one audited door** (backlog
fdc9901d, design 308ccde1): `boss automations tier <id> auditor|none
--why <text>`, over `POST /api/automations/{id}/tier`. It writes
`access_tier` and no other column, in one transaction with its fact, and
reads the row back; the pin
`only_the_seed_and_the_tier_door_write_an_automation_tier` names any
other writer. REVOKE (`none`) runs on the door alone and states
`automation.tier.revoked`. RECORD (`auditor`) grants read authority, so
it is a passkey act — approved on the website with the owner's passkey
over a plan naming the row and its old and new tier. The approval is a
`record-an-automation-tier` packet
(`infra/platform/workflows/record-an-automation-tier.toml`): its
`approve` step carries `automation_id`, `old_tier` and `new_tier`, and
the owner's presence stamp signs exactly those words. The record names
it, `boss automations tier <id> auditor --why <text> --approval
<packet>`, and the door judges it from the record in the write's own
transaction (`boss_jobs::agents::tier_approval`): approve completed
`approved`, a presence stamp with its nonce by an approver the publish
verb names, over the step's current shape and not voided, the plan equal
to the request and the row. It then spends the approval
(`automation_tier_approvals`, keyed by the packet) beside the write and
its `automation.tier.recorded` fact, so one approval records one tier
once; a record naming no approval, an unsigned or altered one, or a
spent one writes nothing and states nothing (as of 2026-11-28, backlog
fdc9901d). Granting a tier to a live row stays the owner's own act on
the website; no agent signs it.

## Adding one

When a new automation starts writing, `boss automations unregistered`
names it with its count (it reads the live audit log over a window and
this registry through `GET /api/agents/automations`). Add a file here
named after its id, with the role its `x-boss-user` asserts and the
measurement in a comment, as every row below carries.

Each of the first 24 files' header comments records the week it was
measured (2026-09-24T14:00Z to 2026-10-01T14:00Z, 575,034 audit-log
facts, read through `/api/events/export` in 28 six-hour windows, none at
the export's 50,000-row cap) and where it spells its role. The sixteen
added on 2026-10-07 record the tally read they came from, or that the
tree spelled them and no read had seen them yet.
