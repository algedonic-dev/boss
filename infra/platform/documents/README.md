# Platform document bundle — what an agent profile is told, as DATA

One file per profile: `<profile>-rules.md` holds the rules document a
run under that profile is briefed with, and its front-matter names the
profile. **Adding a profile's rules is dropping a file in.** Nothing is
appended anywhere; two cars adding profiles touch no shared line.

`boss brief <packet>` prints the document for the profile the packet's
step declares (its projected `agent_profile`, `builder` when it
declares none) after the packet and the invariants; `boss dispatch`
prints the same as the last part of the prompt it hands over. The
reader is `boss_cli::documents`, which reads THIS directory in the
checkout the verb is standing in — the same tree the invariants are
derived from, so a builder in a worktree reads the rules of the tree
it builds and an edit here reaches the next dispatch with no seed and
no deploy.

A SPAN ANOTHER SECTION STATES. A rule that a section of the same START
already states is written `{{unless:<SECTION>}}…{{end}}`: a START that
prints that section prints a pointer in the span's place, and every
other START prints the span (backlog f99ef3bb). The sections are
`documents::STATING`, and an unknown one is refused. A rule that binds
only some files is NOT such a span: nothing at dispatch knows which
files a car will touch.

THE BYTES A RULE SPENDS. A bounded START holds its rules, invariants,
packet, run section and originals in 131,072 bytes, so a new rule is
paid for by every dispatch of its profile. `infra/gate.sh --lint` prints
each profile's size, headroom and sections whenever one of these
documents, an invariant source or boss-cli changes. The same check by
itself, with no jobs API, claim or run behind it:

    wt-cargo test -p boss-cli --all-features --bin boss -- bounded_start_headroom_before_the_gate

It measures one fixed, large fixture packet; a live dispatch still
checks its own START. Over the bound is a missing structure, not a
higher bound or a trimmed rule (backlog f99ef3bb, design cc50af09).

TWO PROFILES, TWO DOCUMENTS. `builder-rules.md` is about shipping a
car — the base, the gate, the push. `analyst-rules.md` (backlog
8d32cc88, 2026-09-19) is about the profile that ships none: eleven
steps in the Workflow bundle declared `analyst` and every dispatch
carried the one-line note naming the file that would have served it,
with the page march about to add two more at 47 packets of volume. An
analyst's output is metadata on a step and packets filed, so its rules
are about EVIDENCE and REFUSAL — measuring now rather than quoting the
brief, an empty read as a wrong read until a control says otherwise, a
gap list that matches the ids filed — not about cargo.

A THIRD, SELECTED BY THE PACKET. `tenant-builder-rules.md` (design
fd8b5143, backlog 6a34e9bc) serves a packet whose deliverable is in a
tenant repository (`metadata.tenant_repo`): `boss dispatch` briefs such
a packet in the `tenant` lane when its step's block names a car-lane
profile, rather than refusing it. It builds a branch of the tenant repo
the instance declares, checks it with `boss tenant check`, and ends
`delivered` on that check's copied output; landing on tenant main is
`merge-tenant-main` on David's approval, never a push of the builder's.

A FOURTH, FOR THE REVIEW OF A HELD CAR. `reviewer-rules.md` (backlog
bc9ef34f, 2026-09-30) serves ship-a-change's `review` step: an
adversarial read of one trust-boundary car, which ships nothing and so
runs in the `step` lane with no worktree. It ends on `boss review`
inside its own run — the record `boss release <car> --review <run>`
releases on — and it closes its own run on that verdict rather than
on the car's `review` step, which the conductor completes when the
car boards. Its rules are not the analyst's because the analyst's
first rule is "the step is the deliverable": on this step the
deliverable is the verdict, and completing the step is the train's.

A FIFTH, FOR THE REVIEW OF A TENANT MERGE. `tenant-reviewer-rules.md`
(backlog 84e7c3e4, design 9de0cd1c) serves ops-request's `review` step,
ready only on a request whose verb declares `requires_review` — today
`merge-tenant-main`. The BOSS `reviewer` cannot serve it: `boss review`
resolves a ship-a-change car through the BOSS forge, and a tenant
branch is neither. Its deliverable is the step itself — a verdict over
the exact plan the host runner rendered there, the source run named —
so it runs in the `step` lane, and the runner puts those bytes in front
of David's passkey only once its run has landed.

WHICH PROFILES NEED A DOCUMENT IS NOT A LIST HERE (CLAUDE.md 9a): the
tests in `boss_cli::documents` read the profiles off the platform
Workflow bundle's `agent` blocks and require a document for each, so a
step that starts declaring a third profile fails until one exists
rather than dispatching an agent with no rules. Each document is
pinned on its own content besides — the builder's on the gate's checks
and the doors a red gate taught it, the analyst's on its doors (each
checked against the CLI's own verb roster) and on NOT carrying the
builder's.

WHY A DIRECTORY AND NOT A REGISTRY ROW (design c87fb59b car 2, backlog
39d0b528, measured 2026-09-18). Three bundles under `infra/platform/`
seed a registry — workflows, stations, step-plugins — each through its
own insert-if-missing seed binary, and the fourth home a rules document
could take, the company manual in `boss-content`, is HR-authored tenant
content behind an HTTP surface a CLI verb with only `BOSS_JOBS_URL`
cannot reach. A registry row would buy live editing at the cost of a
seed, a door and a version column for one Markdown file that changes
when the pipeline changes — which is to say, with a car. The rules
were a scratchpad file until this directory existed
(`/tmp/.../builders/RULES.md`): unversioned, untested and one pod
restart from gone.
