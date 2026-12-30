//! The steps agents execute today declare HOW (design c87fb59b car 1,
//! backlog 028891cf), and the declaration reaches the packet.
//!
//! Measured 2026-09-18 on the system of record before the bundle was
//! edited: over 155 backlog-items read, `build` was completed 74 times
//! by the car-merged rule on a builder's behalf and 6 times by
//! agent-claude, `draft-design` 4 times by agent-claude; the one live
//! protocol-retro had collect / analyze / gaps / report all completed
//! by agent-claude and `review` by David. Those steps — and their twins
//! on user-feedback and department-retro, which are the same steps by
//! decision — carry the block; every other step in the bundle carries
//! none. The set is pinned here so a step that starts or stops
//! declaring is a deliberate edit to this file, not drift.
//!
//! THE ROSTER CARRIES THE SETTINGS, NOT JUST THE NAMES (backlog
//! 4a1b307c, 2026-09-19). Until page-audit this file held the profile
//! and a second test held the claim that the profile FIXED the rest —
//! a builder $5/high, an analyst $2/medium, "two settings, not two
//! spellings". That was true while effort was a label. Car e720dd00
//! made the declared effort select the definition the step actually
//! runs under, and page-audit is the first kind to spend that: four
//! steps of one march at three different efforts, argued step by step
//! in `infra/platform/workflows/page-audit.toml`. A test asserting
//! profile ⇒ effort would forbid exactly the control e720dd00 built,
//! so the pairing pin is gone and the roster below holds the whole
//! tuple instead — ONE home for every block's numbers, rather than a
//! rule here and an exception per kind. The profile now says only
//! which rules document the run is briefed with
//! (`infra/platform/documents/<profile>-rules.md`).

use boss_core::job::{JobId, StepId, Subject};
use boss_jobs::agent_spec::KEYS;
use boss_jobs::registry::{WorkflowSpec, materialize_steps, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use std::collections::BTreeSet;

fn bundle() -> Vec<WorkflowSpec> {
    load_workflows(platform_bundle_path()).expect("the platform bundle parses")
}

/// Every block in the bundle, whole, one line each:
/// `kind/step profile $budget effort`. A line rather than a tuple so
/// the roster below reads as a table and a drifted row names itself in
/// the diff. The model is checked separately — every block names the
/// one priced model, so repeating it per row would be noise.
fn declared(bundle: &[WorkflowSpec]) -> BTreeSet<String> {
    bundle
        .iter()
        .flat_map(|w| {
            w.steps.iter().filter_map(|s| {
                s.agent.as_ref().map(|a| {
                    format!(
                        "{}/{} {} ${:.2} {}",
                        w.kind,
                        s.title,
                        a.profile,
                        a.budget_usd,
                        a.effort.as_str()
                    )
                })
            })
        })
        .collect()
}

#[test]
fn the_steps_agents_execute_today_declare_their_agent_block() {
    let want: BTreeSet<String> = [
        "backlog-item/build builder $5.00 high",
        "backlog-item/draft-design analyst $2.00 medium",
        // The front of the item (backlog cf6be734, 2026-09-25): 95
        // items waited at `triage` while `boss dispatch` refused it by
        // name, and `measure` the same. A route and a re-measurement
        // are reads and a verdict, no car — the analyst setting.
        "backlog-item/triage analyst $2.00 medium",
        "backlog-item/measure analyst $2.00 medium",
        // The back of the item (backlog d9588961, 2026-11-12): about 27
        // delivered items stood at `prove-delivery` named to
        // agent-claude while `boss dispatch` refused the step by name
        // and orient printed it UNDISPATCHABLE, each able to raise the
        // idle-actor alarm again. A live read-back and two fields, no
        // car — the analyst setting `triage` and `measure` carry.
        "backlog-item/prove-delivery analyst $2.00 medium",
        // A required reading and the repair after an adverse one (design
        // 236e5c94, backlog c1203e84): a read of the live system, and a
        // build, at the settings `prove-delivery` and `build` carry.
        "backlog-item/observe analyst $2.00 medium",
        "backlog-item/rebuild builder $5.00 high",
        "user-feedback/build builder $5.00 high",
        "user-feedback/draft-design analyst $2.00 medium",
        "user-feedback/triage analyst $2.00 medium",
        "protocol-retro/collect analyst $2.00 medium",
        "protocol-retro/analyze analyst $2.00 medium",
        "protocol-retro/gaps analyst $2.00 medium",
        "protocol-retro/report analyst $2.00 medium",
        "department-retro/collect analyst $2.00 medium",
        "department-retro/analyze analyst $2.00 medium",
        "department-retro/gaps analyst $2.00 medium",
        "department-retro/report analyst $2.00 medium",
        // v7's judge step (backlog 321f1409, 2026-09-19): a disposition
        // per code-scanning rule off the reading on the packet — the
        // analyst setting, the same as the retros' work steps.
        "publish-to-github/judge-checks analyst $2.00 medium",
        // v8's work steps (backlog d4bfe548, David 2026-09-24): the
        // daily packet sat at `measure` from 00:00Z until the operator
        // worked it after 03:50Z, because no step before the sign-off
        // declared an agent. The same analyst setting as judge-checks;
        // `approve` stays David's and declares none.
        "publish-to-github/measure analyst $2.00 medium",
        "publish-to-github/review analyst $2.00 medium",
        // The page march (backlog 4a1b307c, 2026-09-19). Three efforts
        // across four steps of ONE kind, each argued in the TOML beside
        // the step: `measure` subtracts a department's needs from a
        // component tree it walked, `file` transcribes the numbered
        // list `measure` already produced into packets, `test` writes
        // the mocked spec AND the only thing the founder reads, and
        // `revise` applies edits David has already decided.
        "page-audit/measure analyst $3.00 high",
        "page-audit/file analyst $1.00 low",
        "page-audit/test builder $5.00 high",
        "page-audit/revise builder $3.00 medium",
        // The fold (2026-09-23): a car writing the settled paragraphs
        // into docs/architecture-decisions.md, so the builder setting.
        // Without it `boss dispatch` refused every answered design by
        // name and 34 waited at `fold` with no way to hand them out.
        "design-doc/fold builder $5.00 high",
        // The documentation flatten (backlog ede02a78, 2026-09-27): the
        // ad hoc run c98e5183 waited at `survey` because `boss dispatch`
        // refused it by name — doc-flatten declared no block on any
        // step. `survey` and `verify` read the corpus and record a
        // finding, no car: the analyst setting. `fold` writes settled
        // decisions into docs/architecture-decisions.md, the same car
        // as design-doc's fold, so the same setting; `curate` retires
        // what the fold superseded — deletions and one-line pointers,
        // a smaller car at medium. `review` stays a person's sign-off.
        "doc-flatten/survey analyst $2.00 medium",
        "doc-flatten/fold builder $5.00 high",
        "doc-flatten/curate builder $3.00 medium",
        "doc-flatten/verify analyst $2.00 medium",
        // The machine-filed conflict repair (design b35456ac, decision
        // 3): a scoped resolve-and-regate car, not a design — the same
        // setting as doc-flatten's `curate`.
        "rerail-a-car/rerail builder $3.00 medium",
        // The adversarial review of a held car (backlog bc9ef34f,
        // 2026-09-30): `boss dispatch` refused the step by name, so
        // every review was a bare agent-run filed and closed by hand
        // (23 of them read TROUBLED on 2026-09-29). A read and a
        // verdict on a trust-boundary car, no car of its own: the
        // reviewer setting, at the effort trust-boundary work runs at.
        "ship-a-change/review reviewer $3.00 high",
        // The independent review of a tenant merge (backlog 84e7c3e4,
        // design 9de0cd1c — David answered Q1 2026-10-04): ops-request's
        // `review` step, ready only where the verb declares
        // `requires_review` (merge-tenant-main). A read and a verdict
        // over the exact plan a passkey will sign, no car: its own
        // profile because `boss review` resolves only ship-a-change
        // cars, at the effort trust-boundary work runs at.
        "ops-request/review tenant-reviewer $5.00 high",
        // The review a car no rule held owes AFTER it lands (backlog
        // bd331d38, option A, David 2026-10-09): the same reviewer
        // setting, at medium — the cars that need a high-effort read
        // before boarding are exactly the ones still held for one.
        "ship-a-change/landed-review reviewer $3.00 medium",
        // A nonauthor's qualification of a landed car (design 4943a537,
        // David 2026-11-30): the landed review's own setting, so no new
        // rules document and no new bill, and the claim door's author
        // refusal comes with the profile.
        "car-qualification/qualify reviewer $3.00 medium",
        // The dev pod roll (backlog e505b3dc, 2026-10-29): the
        // conductor's steps — asks, reads and records, no car — at the
        // analyst setting, medium where it judges (the ask, the act, the
        // review) and low where it copies a reading. The factory's
        // steps declare none: they run on a model no block may name.
        "roll-the-dev-pod/quiesce analyst $2.00 medium",
        "roll-the-dev-pod/quiet-conductor analyst $1.00 low",
        "roll-the-dev-pod/roll analyst $2.00 medium",
        "roll-the-dev-pod/rolled analyst $1.00 low",
        "roll-the-dev-pod/conductor-up analyst $1.00 low",
        "roll-the-dev-pod/resumed-conductor analyst $1.00 low",
        "roll-the-dev-pod/review analyst $2.00 medium",
        // The weekly capacity review (design 27c94d85, backlog
        // f75cebe0): every step an agent works reads the record and
        // records a finding, no car, so the analyst setting; high,
        // because each one argues a hardware need from measurements
        // and the scan prices a whole market. `decide` and `purchase`
        // are David's and declare none.
        "capacity-review/measure analyst $2.00 high",
        "capacity-review/use-first analyst $2.00 high",
        "capacity-review/scan analyst $3.00 high",
        "capacity-review/propose analyst $2.00 high",
        "capacity-review/place-and-bring-up analyst $2.00 high",
        "capacity-review/prove analyst $2.00 high",
        // The weekly agent CLI version review (backlog be33c405): reads
        // one pin, one release and the installed versions, and files an
        // item when the pin is behind, no car, so the analyst setting at
        // the lowest budget; medium, because "behind" is a judgement on
        // what the pod and the image each run.
        "agent-cli-version-review/compare analyst $1.00 medium",
        // Marshalling (00fa31bf, design ac03ddee): the admission station's
        // protocol sorts an admitted item into a car, data or a refusal;
        // each step is an analyst's judgement over the items admitted.
        // The default admission duties it extends (631e65d8): a read of
        // one row or field, or a word recorded, is $1.00 low; the two
        // that compare the item with every open one keep the setting.
        // What a station whose row names no protocol admits with
        // (backlog 631e65d8): marshal-a-car's own duties, for any packet.
        "default-station-admission/belongs-here analyst $1.00 low",
        "default-station-admission/find-duplicate analyst $2.00 medium",
        "default-station-admission/check-priority-and-tags analyst $1.00 low",
        "default-station-admission/consider-bundle analyst $2.00 medium",
        "default-station-admission/record-return analyst $1.00 low",
        "marshal-a-car/belongs-here analyst $1.00 low",
        "marshal-a-car/find-duplicate analyst $2.00 medium",
        "marshal-a-car/check-priority-and-tags analyst $1.00 low",
        "marshal-a-car/consider-bundle analyst $2.00 medium",
        "marshal-a-car/record-return analyst $1.00 low",
        "marshal-a-car/sort analyst $2.00 medium",
        "marshal-a-car/assemble analyst $2.00 medium",
        "marshal-a-car/form analyst $2.00 medium",
        "marshal-a-car/route-data analyst $2.00 medium",
        "marshal-a-car/refuse analyst $2.00 medium",
        // Testing's copy of the same duties (631e65d8): a car or a train
        // is compared with the open ones on its branch, so all five are
        // reads of a few rows.
        "test-a-change/belongs-here analyst $1.00 low",
        "test-a-change/find-duplicate analyst $1.00 low",
        "test-a-change/check-priority-and-tags analyst $1.00 low",
        "test-a-change/consider-bundle analyst $1.00 low",
        "test-a-change/record-return analyst $1.00 low",
        // The other stations a change goes round (4d416279): the same
        // duties, and the repair of a red, which is a builder's.
        "make-a-change/belongs-here analyst $1.00 low",
        "make-a-change/find-duplicate analyst $1.00 low",
        "make-a-change/check-priority-and-tags analyst $1.00 low",
        "make-a-change/consider-bundle analyst $1.00 low",
        "make-a-change/record-return analyst $1.00 low",
        "develop-a-change/belongs-here analyst $1.00 low",
        "develop-a-change/find-duplicate analyst $1.00 low",
        "develop-a-change/check-priority-and-tags analyst $1.00 low",
        "develop-a-change/consider-bundle analyst $1.00 low",
        "develop-a-change/record-return analyst $1.00 low",
        "load-a-change/belongs-here analyst $1.00 low",
        "load-a-change/find-duplicate analyst $1.00 low",
        "load-a-change/check-priority-and-tags analyst $1.00 low",
        "load-a-change/consider-bundle analyst $1.00 low",
        "load-a-change/record-return analyst $1.00 low",
        "develop-a-change/repair builder $5.00 high",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(declared(&bundle()), want);
}

/// What the profile still fixes, now that it no longer fixes the
/// effort: the rules document the run is briefed with, and so the
/// names a claim door knows (three since `reviewer`, bc9ef34f; four
/// since `tenant-reviewer`, 84e7c3e4). Plus the one priced model on every block
/// — a step naming a model `agent_rate_card` cannot price would run
/// unpriced — and a budget inside the cap a builder's car carries, so
/// a typo'd `50` is a red test rather than an hour of the agent's
/// budget reserved against one page.
#[test]
fn every_block_names_a_known_profile_a_priced_model_and_a_bounded_budget() {
    for w in bundle() {
        for s in &w.steps {
            let Some(a) = &s.agent else { continue };
            let at = format!("{}/{}", w.kind, s.title);
            assert_eq!(a.model, "opus-5-5", "{at}");
            assert!(
                matches!(
                    a.profile.as_str(),
                    "builder" | "analyst" | "reviewer" | "tenant-reviewer"
                ),
                "{at}: unexpected profile {}",
                a.profile
            );
            assert!(
                a.budget_usd > 0.0 && a.budget_usd <= 5.0,
                "{at}: budget {} is outside (0, 5]",
                a.budget_usd
            );
        }
    }
}

/// The declaration reaches the PACKET: a job admitted under each kind
/// carries the four projected keys on exactly the steps that declare,
/// and none of them on the steps that do not — which is what a station
/// predicate and the claim door will read.
#[test]
fn every_declared_block_projects_onto_the_materialised_step() {
    let bundle = bundle();
    let declared = declared(&bundle);
    let mut seen = 0;
    for w in &bundle {
        // A row that names no subject kind takes a packet about anything.
        let kind = w.subject_kinds.first().map_or("custom", String::as_str);
        let subject = Subject::new(kind, "probe");
        let job_metadata = serde_json::json!({});
        let steps = materialize_steps(w, &subject, JobId::new(), &job_metadata, StepId::new);
        for (spec, step) in w.steps.iter().zip(&steps) {
            let declares = declared
                .iter()
                .any(|line| line.starts_with(&format!("{}/{} ", w.kind, spec.title)));
            match (&spec.agent, declares) {
                (Some(a), true) => {
                    seen += 1;
                    assert_eq!(step.metadata["agent_profile"], a.profile, "{}", spec.title);
                    assert_eq!(step.metadata["agent_model"], a.model, "{}", spec.title);
                    assert_eq!(
                        step.metadata["agent_budget_usd"], a.budget_usd,
                        "{}",
                        spec.title
                    );
                    assert_eq!(
                        step.metadata["agent_effort"],
                        a.effort.as_str(),
                        "{}",
                        spec.title
                    );
                }
                (None, false) => {
                    for key in KEYS {
                        assert!(
                            step.metadata.get(key).is_none(),
                            "{}/{} declares no block but carries `{key}`",
                            w.kind,
                            spec.title
                        );
                    }
                }
                _ => unreachable!("declared() is derived from the same specs"),
            }
        }
    }
    assert_eq!(
        seen,
        declared.len(),
        "every declared block was checked on a packet"
    );
}
