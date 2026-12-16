//! `infra/platform/workflows/publish-to-github.toml` keeps its decided
//! shape. One pin file per kind file (see `platform_bundle.rs`), so a
//! new protocol touches no shared line.

use boss_jobs::registry::{WorkflowSpec, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;

fn bundled(kind: &str) -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == kind)
        .unwrap_or_else(|| panic!("{kind} ships in the platform bundle"))
}

/// `publish-to-github` v6 ships in the bundle shaped the way design
/// packet 7b59af2c decided (David, 2026-09-08); this names which decided
/// property broke if someone reshapes it.
///
/// (1) The `superseded` terminal is gated on marker PRESENCE. v5 wrote
///     `job.metadata.superseded_by != ""`, which is TRUE over an absent
///     marker (boss-expr: Absent is unequal to every literal), so every
///     fresh Job closed as superseded the instant it opened — the boot
///     guard retired v5 for exactly that on 2026-09-07. The idiom is
///     `> ""`: false for absent, false for empty, true only when set.
/// (2) `open-pr` is a MACHINE step: nobody is nominated for it
///     (`authority_role` None, the gate-run `record-verdict` precedent)
///     and it carries the `ops_verb` marker the dispatcher rule
///     `publish-github-pr-on-open-pr-ready` routes on — the forge
///     ops-runner runs the verb and completes the step with `pr_url`.
/// The rest is v5: measure → nothing-to-publish | review → approve →
/// open-pr → pr-opened | declined, plus superseded.
#[test]
fn publish_to_github_v6_keeps_its_decided_shape() {
    // The daily rule spawns it, so a fresh deployment must carry it.
    let wf = bundled("publish-to-github");

    let step = |title: &str| {
        wf.steps
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("publish-to-github has no `{title}` step"))
    };

    // (1) presence, not inequality.
    let superseded = step("superseded");
    assert_eq!(
        superseded.terminal.as_ref().map(|t| t.outcome.as_str()),
        Some("superseded")
    );
    for marker in ["superseded_by", "supersession_translation"] {
        assert!(
            superseded
                .ready_when
                .contains(&format!("job.metadata.{marker} > \"\"")),
            "superseded must test `job.metadata.{marker} > \"\"` (present and non-empty); got `{}`",
            superseded.ready_when
        );
        assert!(
            !superseded
                .ready_when
                .contains(&format!("job.metadata.{marker} != \"\"")),
            "the v5 footgun `!= \"\"` is back on `{marker}` — it reads true over an absent marker"
        );
    }

    // (2) a machine step: nobody nominated, the routing marker set.
    let open_pr = step("open-pr");
    assert_eq!(
        open_pr.authority_role, None,
        "open-pr is run by the forge ops-runner, not nominated to a person"
    );
    assert_eq!(
        open_pr
            .metadata_defaults
            .get("ops_verb")
            .and_then(|v| v.as_str()),
        Some("publish-github-pr"),
        "open-pr carries the ops_verb marker the dispatcher rule routes on"
    );
    assert!(
        open_pr
            .fields
            .iter()
            .any(|f| f.name == "pr_url" && f.required),
        "open-pr still requires pr_url at done — the machine records where the PR is"
    );

    // The terminal set is v5's, plus v11's `merged` (backlog 602fe95f),
    // v12's `merge-refused` (backlog 16a9c5ae) and v20's
    // `source-gate-failed` (backlog 44db84f6).
    let mut terminals: Vec<&str> = wf
        .steps
        .iter()
        .filter_map(|s| s.terminal.as_ref().map(|t| t.outcome.as_str()))
        .collect();
    terminals.sort_unstable();
    assert_eq!(
        terminals,
        vec![
            "declined",
            "merge-refused",
            "merged",
            "nothing-to-publish",
            "pr-opened",
            "source-gate-failed",
            "superseded"
        ]
    );
}

/// v7 (backlog 321f1409, David 2026-09-19) reads the mirror's checks
/// back before the packet closes. Measured: PR #238 was merged over 64
/// unread CodeQL alerts (18 critical) on 2026-09-12 and #239 stalled on
/// 109, because v6 closed on `pr-opened` the moment the PR opened and
/// the scan ran afterwards on a surface only David sees. This names
/// which decided property broke if someone reshapes it:
///
/// (1) `read-checks` is a MACHINE step in the open-pr shape: nobody
///     nominated, the `ops_verb` marker the rule
///     `read-publish-checks-on-read-checks-ready` routes on, ready on
///     open-pr done, and the three fields the verb writes and the
///     answer rule copies.
/// (2) `judge-checks` is the agent's, at the platform operator's queue,
///     ready only when the scan did not conclude `success` — guarded
///     by `read-checks.done` so the `!=` never reads over Absent — and
///     it requires a disposition per rule plus the verdict enum.
/// (3) The packet never closes over an unread or unjudged reading;
///     never on open-pr alone, which is the v6 defect. Since v11
///     (backlog 602fe95f) the clean-reading close is `merged`, after the
///     App's merge, and `pr-opened` is left the judged-real close — both
///     pinned in `publish_to_github_v11_the_app_merges_what_the_passkey_approved`.
#[test]
fn publish_to_github_v7_reads_the_checks_back_and_judges_them_before_closing() {
    let wf = bundled("publish-to-github");
    let step = |title: &str| {
        wf.steps
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("publish-to-github has no `{title}` step"))
    };

    // (1) the reading is a machine step.
    let read = step("read-checks");
    assert_eq!(read.ready_when, "steps.open-pr.done");
    assert_eq!(
        read.authority_role, None,
        "read-checks is the forge's, not a person's"
    );
    assert_eq!(
        read.metadata_defaults
            .get("ops_verb")
            .and_then(|v| v.as_str()),
        Some("read-publish-checks")
    );
    for name in ["conclusion", "alerts", "rules"] {
        assert!(
            read.fields.iter().any(|f| f.name == name && f.required),
            "read-checks requires `{name}` at done"
        );
    }

    // (2) the judgement is the agent's, and only when there is one.
    let judge = step("judge-checks");
    assert!(
        judge.ready_when.starts_with("steps.read-checks.done AND"),
        "judge-checks must be guarded by read-checks.done before any `!=`: {}",
        judge.ready_when
    );
    assert!(
        judge
            .ready_when
            .contains("steps.read-checks.metadata.conclusion != \"success\""),
        "judge-checks is for a scan that did not pass: {}",
        judge.ready_when
    );
    assert_eq!(
        judge.agent.as_ref().map(|a| a.profile.as_str()),
        Some("analyst"),
        "judge-checks declares the analyst block"
    );
    let dispositions = judge
        .fields
        .iter()
        .find(|f| f.name == "dispositions")
        .expect("judge-checks requires `dispositions`");
    assert!(dispositions.required);
    assert_eq!(dispositions.field_type, "array");
    assert_eq!(
        dispositions.item_keys,
        vec!["rule", "disposition", "reason"]
    );
    let verdict = judge
        .fields
        .iter()
        .find(|f| f.name == "verdict")
        .expect("judge-checks requires `verdict`");
    assert!(verdict.required);
    assert_eq!(verdict.field_type, "clean|noise|real");

    // (3) no terminal closes over an unread or unjudged scan: each one
    // past open-pr names the judgement, or the merge that follows the
    // reading — never open-pr alone.
    for title in ["pr-opened", "merged"] {
        let t = step(title);
        assert!(
            !t.ready_when.contains("steps.open-pr.done"),
            "v6's terminal — open-pr done closes the packet — is back on {title}: {}",
            t.ready_when
        );
        assert!(
            t.ready_when.contains("steps.judge-checks.done") || t.ready_when == "steps.merge.done",
            "{title} closes neither on a judgement nor on the merge: {}",
            t.ready_when
        );
    }
}

/// v11 (backlog 602fe95f, David 2026-09-30: "NOBODY pushes or merges
/// main by hand"). Measured anonymously that day: main's classic rule
/// required `rust` and `web`, which no workflow produces, so every merge
/// was an admin bypass through the UI, and a UI squash stamped a personal
/// address on the public main (#248). This names which decided property
/// broke if someone reshapes it:
///
/// (1) `merge` is a MACHINE step in the open-pr shape — nobody
///     nominated, the `ops_verb` marker the rule
///     `merge-publish-pr-on-merge-ready` routes on, and the commit main
///     reads at done.
/// (2) It is ready only after the reading: green, or judged with no
///     `real` in it — and every comparison is guarded by its step's
///     `.done`, so none reads over an absent field (the v5 footgun).
/// (3) `merged` closes on the merge alone; `pr-opened` closes only a
///     judged-real reading, whose PR stays open and unmerged.
/// (4) The approval is still ONE passkey — `approve` is unchanged and no
///     second sign-off sits in front of the merge (the passkey signed the
///     tree, and the merge lands exactly that tree).
#[test]
fn publish_to_github_v11_the_app_merges_what_the_passkey_approved() {
    let wf = bundled("publish-to-github");
    let step = |title: &str| {
        wf.steps
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("publish-to-github has no `{title}` step"))
    };

    // (1) a machine step.
    let merge = step("merge");
    assert_eq!(
        merge.authority_role, None,
        "merge is the forge's, not a person's"
    );
    assert!(
        merge.agent.is_none(),
        "merge is the forge verb's, not an agent's"
    );
    assert_eq!(
        merge
            .metadata_defaults
            .get("ops_verb")
            .and_then(|v| v.as_str()),
        Some("merge-publish-pr"),
        "merge carries the ops_verb marker its filing rule routes on"
    );
    assert!(
        merge
            .fields
            .iter()
            .any(|f| f.name == "merged_sha" && f.required),
        "merge requires merged_sha at done — the commit main reads"
    );

    // (2) after the reading, and never over an absent field.
    assert_eq!(
        merge.ready_when,
        "(steps.read-checks.done AND steps.read-checks.metadata.conclusion = \"success\") OR (steps.judge-checks.done AND steps.judge-checks.metadata.verdict != \"real\")"
    );

    // (3) the two closes past the reading.
    let merged = step("merged");
    assert_eq!(merged.ready_when, "steps.merge.done");
    assert_eq!(
        merged.terminal.as_ref().map(|t| t.outcome.as_str()),
        Some("merged")
    );
    let opened = step("pr-opened");
    assert_eq!(
        opened.ready_when,
        "steps.judge-checks.done AND steps.judge-checks.metadata.verdict = \"real\""
    );

    // (4) one signature: the only sign-off in the protocol is approve's.
    let signed: Vec<&str> = wf
        .steps
        .iter()
        .filter(|s| !s.sign_offs_required.is_empty())
        .map(|s| s.title.as_str())
        .collect();
    assert_eq!(
        signed,
        vec!["approve"],
        "a second sign-off sits in the flow"
    );
}

/// v8 (backlog d4bfe548, David 2026-09-24: "Sounds good"). Measured that
/// day on publish e0558b28: opened 00:00Z, the machine refreshed its
/// drift at 00:01Z, and its `measure` checklist — `platform-admin`, no
/// agent block — sat unworked until the operator did it after 03:50Z,
/// when David asked. No actor was ever dispatched to it, because nothing
/// on the step said an agent could run it. This names which decided
/// property broke if someone reshapes it:
///
/// (1) `measure` and `review` declare the analyst block — the same
///     setting as judge-checks — and say so the way every agent-workable
///     step does: `human_only = false` and a procedure.
/// (2) The procedure is a RE-MEASUREMENT with the protocol's own
///     instrument, not a transcription of the machine's `drift_refresh`
///     (a has_drift of "false" closes the packet, so it must be the
///     script's own answer), and the review READS each newly public file.
/// (3) `approve` stays David's sign-off: no agent block on it.
#[test]
fn publish_to_github_v8_hands_measure_and_review_to_an_agent_and_keeps_approve_davids() {
    let wf = bundled("publish-to-github");
    let step = |title: &str| {
        wf.steps
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("publish-to-github has no `{title}` step"))
    };

    for title in ["measure", "review"] {
        let s = step(title);
        let agent = s.agent.as_ref().unwrap_or_else(|| {
            panic!("`{title}` declares no agent block, so no agent is dispatched to it")
        });
        assert_eq!(agent.profile, "analyst", "{title}");
        assert_eq!(
            s.metadata_defaults.get("human_only"),
            Some(&serde_json::json!(false)),
            "`{title}` must declare itself agent-workable"
        );
        assert!(
            s.metadata_defaults
                .get("procedure")
                .and_then(|v| v.as_str())
                .is_some_and(|p| !p.trim().is_empty()),
            "`{title}` carries no procedure — the prompt an agent runs is the step's own"
        );
    }
    let procedure = |title: &str| {
        step(title).metadata_defaults["procedure"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        procedure("measure").contains("infra/prep-github-publish.sh --json"),
        "measure re-measures with the protocol's own instrument: {}",
        procedure("measure")
    );
    assert!(
        procedure("review").contains("newly_public_files"),
        "review reads each newly public file the measurement named: {}",
        procedure("review")
    );

    let approve = step("approve");
    assert!(
        approve.agent.is_none(),
        "approve is David's sign-off and must declare no agent block"
    );
    assert_eq!(approve.authority_role.as_deref(), Some("platform-admin"));
}

/// v9 (backlog c6cb678b, 2026-09-24). PR #243 closed `pr-opened` with
/// its Gate red: the reading had recorded the Gate in_progress and the
/// judge judged CodeQL's rules alone. The verb now completes
/// `read-checks` only on every check and reads `failure` for a failing
/// Gate over a clean scan — which the `!= "success"` guard already
/// routes to the judge. What this row must add is that the judge JUDGES
/// it: a disposition list covering only the scan's rules would close a
/// red Gate as noise by omission. So the procedure names the reading's
/// `failing` list and asks one disposition per failing check.
#[test]
fn publish_to_github_v9_judges_every_failing_check_not_only_the_scan() {
    let wf = bundled("publish-to-github");
    let judge = wf
        .steps
        .iter()
        .find(|s| s.title == "judge-checks")
        .expect("publish-to-github has a judge-checks step");
    let procedure = judge.metadata_defaults["procedure"]
        .as_str()
        .unwrap_or_default();
    assert!(
        procedure.contains("code_scanning.failing"),
        "the judge reads the failing checks off the reading: {procedure}"
    );
    assert!(
        procedure.contains("EVERY FAILING CHECK IS JUDGED"),
        "the judge disposes of each failing check, not only the scan's rules: {procedure}"
    );
    assert!(
        procedure.contains("unfinished"),
        "a check that outlasted the ceiling is judged too: {procedure}"
    );
}

/// v10 of this file's lineage, live as REGISTRY v6 (backlog 02b65d81, David 2026-09-27: "Approved the publish, but
/// did not get a passkey check"; clustered with 6ab3a61c and 0677a618).
/// Measured on publish 8d7a3507 (registry v5): `approve`, kind sign-off,
/// completed 13:46:58Z by emp-david with `sign_offs: []` and
/// `sign_offs_required: []` — a publish of 660 commits to the PUBLIC
/// mirror was a plain click, while an ops approval needs a passkey-signed
/// plan. This names which decided property broke if someone reshapes it:
///
/// (1) `approve` demands a PRESENCE stamp and names who supplies it —
///     both halves, as ops-request's approve does (backlog 148549c5: an
///     assurance with no required sign-off offered the ordinary complete
///     control instead).
/// (2) `approve` is `human_only = true` (6ab3a61c, David 2026-09-24): no
///     agent block can be added to it silently.
/// (3) The measurement NAMES the tree: `measure` requires `source_sha`
///     and `scanned_sha` at done (0677a618), and `approve` declares the
///     same two keys as filer-supplied fields, so they sit in the step's
///     metadata BEFORE the ceremony — which is what makes the passkey,
///     which binds `step_shape_hash(title, metadata)`, sign a named tree.
///     Filer-supplied and NOT required: the measuring agent writes them
///     (a non-person may write a filer field on a human-only step) and
///     admission does not demand them of the daily rule's spawn; the
///     verb that publishes refuses an approval that lacks them.
#[test]
fn publish_to_github_v10_approve_is_a_passkey_over_the_measured_tree() {
    use boss_core::job::{Assurance, FilledBy};

    let wf = bundled("publish-to-github");
    let step = |title: &str| {
        wf.steps
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("publish-to-github has no `{title}` step"))
    };

    // (1) both halves of the passkey requirement.
    let approve = step("approve");
    assert_eq!(
        approve.assurance_required,
        Some(Assurance::Presence),
        "approving a publish to the PUBLIC mirror demands a passkey (02b65d81)"
    );
    assert_eq!(
        approve.sign_offs_required,
        vec!["platform-admin".to_string()],
        "and names the role whose stamp satisfies it, or the surface offers a plain complete"
    );

    // (2) a person's step, declared.
    assert_eq!(
        approve.metadata_defaults.get("human_only"),
        Some(&serde_json::json!(true)),
        "approve is human_only (6ab3a61c): agents work every step before it"
    );
    assert!(approve.agent.is_none(), "approve declares no agent block");

    // (3) the measurement names the tree, and the approval carries it.
    let measure = step("measure");
    for name in ["source_sha", "scanned_sha"] {
        assert!(
            measure.fields.iter().any(|f| f.name == name && f.required),
            "measure must require `{name}` at done — the tree the scan vouched for (0677a618)"
        );
        let on_approve = approve
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| {
                panic!("approve declares no `{name}` field, so the passkey signs no tree")
            });
        assert_eq!(
            on_approve.filled_by,
            FilledBy::Filer,
            "`{name}` on approve is supplied by the measurement, not typed by the approver"
        );
        assert!(
            !on_approve.required,
            "`{name}` on approve must not be required: a filer field that is required is \
             demanded at ADMISSION, and the daily rule spawns the packet before any measurement"
        );
    }
    let measure_procedure = measure.metadata_defaults["procedure"]
        .as_str()
        .unwrap_or_default();
    assert!(
        measure_procedure.contains("approve step"),
        "measure's procedure must copy the two shas onto the approve step: {measure_procedure}"
    );
    let review_procedure = step("review").metadata_defaults["procedure"]
        .as_str()
        .unwrap_or_default();
    assert!(
        review_procedure.contains("git show <source_sha>:<path>"),
        "review reads the MEASURED tree, not whatever origin/main has become: {review_procedure}"
    );
}

/// v12 (backlog 16a9c5ae, review 01561b13 N2). A refused merge used to
/// leave the packet OPEN — `merged` needs merge.done — and the daily rule
/// spawns nothing while a publish packet is open, so one red required
/// check judged noise stopped the daily publish until a person acted.
/// Walked through the engine that runs the predicates (`reevaluate`):
///
/// (1) a `merge` step the answer rule annotated FAILED closes the packet
///     at `merge-refused` — the refusal (exit 2) and a failure before
///     the push (exit 1) alike, because in both nothing was merged;
/// (2) exit 3 is the verb's word for "main MOVED and the record did not
///     follow" — that packet stays OPEN, troubled, because closing it
///     refused would record a merge that happened as one that did not;
/// (3) an unannotated ready merge waits, and a completed one closes
///     `merged` and skips `merge-refused`.
#[test]
fn publish_to_github_v12_a_refused_merge_closes_the_packet_so_the_next_publish_runs() {
    use boss_core::job::{JobId, Step, StepId, StepStatus, Subject};
    use boss_jobs::registry::{materialize_steps, reevaluate};

    let wf = bundled("publish-to-github");
    let idx = |slug: &str| {
        wf.steps
            .iter()
            .position(|s| s.title == slug)
            .unwrap_or_else(|| panic!("publish-to-github has no `{slug}` step"))
    };
    // A publish whose reading came back green: `merge` is ready.
    let at_merge = || -> (Subject, serde_json::Value, Vec<Step>) {
        let subject = Subject::new("custom", "github-mirror");
        let job_metadata = serde_json::json!({});
        let mut steps = materialize_steps(&wf, &subject, JobId::new(), &job_metadata, StepId::new);
        let done: [(&str, serde_json::Value); 6] = [
            ("opened", serde_json::json!({})),
            ("measure", serde_json::json!({"has_drift": "true"})),
            ("review", serde_json::json!({})),
            ("approve", serde_json::json!({"decision": "approved"})),
            (
                "open-pr",
                serde_json::json!({"pr_url": "https://github.com/o/r/pull/1"}),
            ),
            (
                "read-checks",
                serde_json::json!({"conclusion": "success", "alerts": "0", "rules": "0"}),
            ),
        ];
        for (slug, md) in done {
            steps[idx(slug)].status = StepStatus::Completed;
            steps[idx(slug)].metadata = md;
        }
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        assert_eq!(steps[idx("merge")].status, StepStatus::Ready);
        (subject, job_metadata, steps)
    };
    let annotated = |exit: &str| {
        let (subject, job_metadata, mut steps) = at_merge();
        // What `jobs.complete_linked_step`'s annotate-and-alert writes
        // onto the still-open step (its keys, not a paraphrase of them).
        steps[idx("merge")].metadata = serde_json::json!({
            "ops_verb": "merge-publish-pr",
            "failed": "publish-github-pr: REFUSED — not every check main requires is green",
            "failed_exit": exit,
            "failed_source": "00000000-0000-4000-8000-000000000001",
            "alert": "00000000-0000-4000-8000-000000000002",
        });
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        steps
    };

    // (3) waiting: nothing has failed, nothing has merged.
    let (_, _, steps) = at_merge();
    assert_eq!(steps[idx("merge-refused")].status, StepStatus::Pending);
    assert_eq!(steps[idx("merged")].status, StepStatus::Pending);

    // (1) refused, or failed before the push: the packet closes.
    for exit in ["2", "1"] {
        let steps = annotated(exit);
        assert_eq!(
            steps[idx("merge-refused")].status,
            StepStatus::Ready,
            "a merge that failed with exit {exit} merged nothing, and must free the daily publish"
        );
        assert_eq!(steps[idx("merged")].status, StepStatus::Pending);
    }

    // (2) main moved: stays open and troubled, never `merge-refused`.
    let steps = annotated("3");
    assert_eq!(
        steps[idx("merge-refused")].status,
        StepStatus::Pending,
        "exit 3 says main IS the approved commit — closing it refused would be false"
    );
    // ...and so does every exit the verb did not CHOOSE as "nothing was
    // merged" (review af3f2996 B1): the runner's timeout (124), an OOM
    // kill (137), the verb's own "main not read yet" (4). A whitelist of
    // 1 and 2, never a blacklist of 3 — no evidence is not a pass.
    for exit in ["124", "137", "4", "0", ""] {
        let steps = annotated(exit);
        assert_eq!(
            steps[idx("merge-refused")].status,
            StepStatus::Pending,
            "exit {exit:?} is no evidence that nothing merged, so the packet must stay open"
        );
    }

    // (3) merged: the other terminal can no longer fire.
    let (subject, job_metadata, mut steps) = at_merge();
    steps[idx("merge")].status = StepStatus::Completed;
    steps[idx("merge")].metadata = serde_json::json!({"merged_sha": "a".repeat(40)});
    reevaluate(&wf, &mut steps, &subject, &job_metadata);
    assert_eq!(steps[idx("merged")].status, StepStatus::Ready);
    assert_eq!(steps[idx("merge-refused")].status, StepStatus::Skipped);

    let refused = &wf.steps[idx("merge-refused")];
    assert_eq!(refused.kind, "outcome");
    assert_eq!(
        refused.terminal.as_ref().map(|t| t.outcome.as_str()),
        Some("merge-refused")
    );
}

/// v14 (backlog adddf958, found 2026-09-25 on f4dd3df3 by analyst run
/// 701ccb98). The measure step's field list lives twice: in the row, and
/// in the `record` map of the dispatcher rule
/// publish-measure-lands-the-drift-reading, which completes the step by
/// copying `drift_refresh` into it. The rule and the procedure both
/// wrote `newly_public_files` while the row declared no such field, so
/// `boss step complete` refused it by name. CLAUDE.md §9a: a fact that
/// lives twice gets an equality test, so every key the rule records must
/// be a declared measure field.
///
/// And `newly_public` names ONE count: the rule copies it from
/// `drift_refresh.newly_public_sensitive` (the review list's length),
/// while `drift_refresh.newly_public` is the total of every added file
/// (271 against 5 that day). The procedure must say which, so a reader
/// comparing the two meets a named difference, not a disagreement.
#[test]
fn publish_to_github_v14_measure_declares_every_field_the_rule_records() {
    let wf = bundled("publish-to-github");
    let measure = wf
        .steps
        .iter()
        .find(|s| s.title == "measure")
        .expect("publish-to-github has a `measure` step");

    let rule_file = boss_testing::repo_root()
        .join("infra/dispatcher/rules/publish-measure-lands-the-drift-reading.toml");
    let rule: toml::Value = toml::from_str(
        &std::fs::read_to_string(&rule_file).expect("the measure-landing rule is authored"),
    )
    .expect("the rule file parses");
    let action = &rule["rule"][0]["do"][0];
    assert_eq!(
        action["handler"].as_str(),
        Some("jobs.complete_step_from_record")
    );
    assert_eq!(action["args"]["step"].as_str(), Some("\"measure\""));
    // `record` is an expression string: a JSON string literal whose
    // content is the JSON map of step field -> drift_refresh pointer.
    let literal = action["args"]["record"]
        .as_str()
        .expect("record is an expression string");
    let inner: String =
        serde_json::from_str(literal).expect("record is a quoted JSON string literal");
    let record: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&inner).expect("record holds a JSON object");
    assert!(!record.is_empty(), "the rule records at least one field");

    for field in record.keys() {
        assert!(
            measure.fields.iter().any(|f| &f.name == field),
            "the rule records `{field}` onto measure, but the row does not declare it, \
             so a completion carrying it is refused by name (adddf958)"
        );
    }
    let files = measure
        .fields
        .iter()
        .find(|f| f.name == "newly_public_files")
        .expect("measure declares newly_public_files");
    assert!(
        !files.required,
        "newly_public_files changes what a completion MAY record, not what it must carry"
    );

    assert_eq!(
        record.get("newly_public"),
        Some(&serde_json::json!("/drift_refresh/newly_public_sensitive")),
        "the rule copies the SENSITIVE count into newly_public"
    );
    let procedure = measure.metadata_defaults["procedure"]
        .as_str()
        .unwrap_or_default();
    assert!(
        procedure.contains("newly_public_sensitive"),
        "measure's procedure must name which count newly_public is: {procedure}"
    );
}

/// v15 (design 62f27539 C1, backlog 44caee88). Packet d91c2b7b's
/// `review` went ready on 2026-11-09 00:03:55Z, was assigned to
/// agent-claude one second later, and sat there for seven days with
/// nothing aging it into a signal: the row declared no bound, and the
/// watch on agent-held real work (`agent-held-real-work-is-watched-
/// hourly`, `jobs.agent_step_overdue`) did not name the workflow. So both
/// analyst steps declare a `duration_hours`, and the watch names both.
///
/// The bound lives ONCE, on this row: the watch reads it off the
/// version each packet is pinned to and names the steps with
/// `watch.publish-to-github` (backlog 82007279). Until rule version 4 it
/// restated each hour as `hours.publish-to-github.<slug>` and this test
/// held the two copies equal; CLAUDE.md §9a, collapsed, so the equality
/// half is gone with the copy. What stays is the row's own constraint:
/// the bound must be under a day, because the daily rule
/// `a-stale-unsigned-publish-is-superseded-daily` supersedes an unsigned
/// packet once the tree moves, and a bound of a day or more would let
/// each packet close before its alarm could fire — silence by design.
#[test]
fn publish_to_github_v15_measure_and_review_are_bounded_and_the_watch_names_them() {
    let wf = bundled("publish-to-github");
    let rule_file = boss_testing::repo_root()
        .join("infra/dispatcher/rules/agent-held-real-work-is-watched-hourly.toml");
    let rule: toml::Value = toml::from_str(
        &std::fs::read_to_string(&rule_file).expect("the agent-held watch is authored"),
    )
    .expect("the rule file parses");
    let action = &rule["rule"][0]["do"][0];
    assert_eq!(action["handler"].as_str(), Some("jobs.agent_step_overdue"));
    let watched: Vec<String> = action["args"]["watch.publish-to-github"]
        .as_str()
        .expect("the agent-held watch names publish-to-github's steps")
        .trim_matches('"')
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    for slug in ["measure", "review"] {
        assert!(
            watched.iter().any(|w| w == slug),
            "`watch.publish-to-github` must name `{slug}`: {watched:?}"
        );
        let step = wf
            .steps
            .iter()
            .find(|s| s.title == slug)
            .unwrap_or_else(|| panic!("publish-to-github has a `{slug}` step"));
        assert!(
            step.agent.is_some(),
            "`{slug}` is an analyst's step — the watch reads agent-held steps only"
        );
        let declared = step
            .duration_hours
            .unwrap_or_else(|| panic!("`{slug}` declares no duration_hours, so nothing ages it"));
        assert!(
            declared > 0.0 && declared < 24.0,
            "`{slug}`'s bound ({declared}h) must be under a day, or the daily supersession \
             closes every packet before its alarm fires"
        );
    }
}

/// v20 (backlog 44db84f6; design 9370a31d Q1, decided 2026-11-26).
/// Publish packet fbe2e977 measured source 1d371be5 at 04:16Z on
/// 2026-11-19; our own full main gate on that same sha, 3a625365, closed
/// FAILED at 04:52Z in a named gateway route test, and the approve step
/// went ready and was signed at 14:43Z with nothing on it saying so. The
/// publication edge has refused such a tree since car 3286fee3; this is
/// the half BEFORE the passkey, driven through the bundled row itself:
///
/// (1) a measurement whose `source_gate_check` is `known_failure` never
///     makes `review` or `approve` ready — even a review completed
///     anyway leaves approve pending — and the packet closes on its own
///     terminal, `source-gate-failed`, so the next daily packet measures
///     a newer source;
/// (2) a measurement that recorded no check cannot reach approve
///     either, though measure requires the field at done: approve's own
///     guard is `=`, so no evidence is not a pass;
/// (3) `no_known_failure` (green, pending, a controlled absence, an
///     infrastructure refusal) reaches approve as before;
/// (4) approve declares the observation it shows, `source_gate`, as a
///     filer object beside the two shas, and its human text says a
///     missing gate is said, never drawn as passed.
#[test]
fn publish_to_github_v20_a_red_source_gate_never_reaches_a_ready_approve() {
    use boss_core::job::{FilledBy, JobId, Step, StepId, StepStatus, Subject};
    use boss_jobs::registry::{materialize_steps, reevaluate};

    let wf = bundled("publish-to-github");
    let idx = |slug: &str| {
        wf.steps
            .iter()
            .position(|s| s.title == slug)
            .unwrap_or_else(|| panic!("publish-to-github has no `{slug}` step"))
    };
    // Measured with drift; then review completed whether or not it was
    // ever ready — the worst case for the guard on approve itself.
    let measured = |check: Option<&str>| -> (Vec<Step>, StepStatus) {
        let subject = Subject::new("custom", "github-mirror");
        let job_metadata = serde_json::json!({});
        let mut steps = materialize_steps(&wf, &subject, JobId::new(), &job_metadata, StepId::new);
        let mut measure = serde_json::json!({"has_drift": "true"});
        if let Some(check) = check {
            measure["source_gate_check"] = serde_json::json!(check);
        }
        for (slug, md) in [("opened", serde_json::json!({})), ("measure", measure)] {
            steps[idx(slug)].status = StepStatus::Completed;
            steps[idx(slug)].metadata = md;
        }
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        let review = steps[idx("review")].status;
        steps[idx("review")].status = StepStatus::Completed;
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        (steps, review)
    };

    // (1) the incident's shape.
    let (red, review) = measured(Some("known_failure"));
    assert_ne!(
        review,
        StepStatus::Ready,
        "a tree its own full main gate failed is not sent to review"
    );
    assert_ne!(
        red[idx("approve")].status,
        StepStatus::Ready,
        "a known-red source reached a ready approve step"
    );
    assert_eq!(red[idx("source-gate-failed")].status, StepStatus::Ready);
    let terminal = &wf.steps[idx("source-gate-failed")];
    assert_eq!(terminal.kind, "outcome");
    assert_eq!(
        terminal.terminal.as_ref().map(|t| t.outcome.as_str()),
        Some("source-gate-failed")
    );

    // (2) no check recorded is no pass.
    let (unread, _) = measured(None);
    assert_ne!(
        unread[idx("approve")].status,
        StepStatus::Ready,
        "a measurement with no source-gate check reached a ready approve step"
    );
    assert_ne!(unread[idx("source-gate-failed")].status, StepStatus::Ready);

    // (3) no known failure goes on, and the red terminal cannot fire.
    let (clear, review) = measured(Some("no_known_failure"));
    assert_eq!(review, StepStatus::Ready);
    assert_eq!(clear[idx("approve")].status, StepStatus::Ready);
    assert_ne!(clear[idx("source-gate-failed")].status, StepStatus::Ready);

    // Whoever measures records the check, and only a verdict completes it.
    let measure = wf.steps[idx("measure")]
        .fields
        .iter()
        .find(|f| f.name == "source_gate_check")
        .expect("measure declares source_gate_check");
    assert!(
        measure.required,
        "a measurement completes only with the check, whoever measures"
    );
    assert_eq!(
        measure.field_type, "known_failure|no_known_failure",
        "`unavailable` is no measurement: an unread verdict completes nothing"
    );

    // (4) the observation the sign-off surface draws, on the signed step.
    let approve = &wf.steps[idx("approve")];
    let gate = approve
        .fields
        .iter()
        .find(|f| f.name == "source_gate")
        .expect("approve declares source_gate");
    assert_eq!(gate.field_type, "object");
    assert_eq!(gate.filled_by, FilledBy::Filer);
    assert!(
        !gate.required,
        "a required filer field is demanded at admission, before any measurement"
    );
    let shown = approve.metadata_defaults.to_string();
    assert!(
        shown.contains("full main gate") && shown.contains("never a pass"),
        "approve's human text must name the source's full main gate and say an absence \
         is not a pass: {shown}"
    );
}

/// v21 (backlog 44db84f6; design 9370a31d Q1 and decision 7). The
/// measurement reads main's gate minutes after main moved, when it has
/// normally only started: packet b27e9627 recorded `pending` and nothing
/// wrote it again, so a red twenty minutes later would have stood behind
/// an approval being asked. The dispatcher now refreshes approve's own
/// `source_gate` while it is undecided; this drives what the row does
/// with a red it finds there:
///
/// (1) an undecided approve whose refreshed observation is `failed`
///     closes the packet on `source-gate-failed`, whether approve is
///     still waiting for the review or already offered;
/// (2) every other state, and no observation at all, leaves it asked;
/// (3) a decided approve is past this terminal: the approval stands as
///     signed and the publication edge is what refuses;
/// (4) a packet with no drift still closes `nothing-to-publish` alone.
#[test]
fn publish_to_github_v21_a_red_found_after_the_measurement_withdraws_the_approval() {
    use boss_core::job::{JobId, StepId, StepStatus, Subject};
    use boss_jobs::registry::{materialize_steps, reevaluate};

    let wf = bundled("publish-to-github");
    let idx = |slug: &str| {
        wf.steps
            .iter()
            .position(|s| s.title == slug)
            .unwrap_or_else(|| panic!("publish-to-github has no `{slug}` step"))
    };
    let subject = Subject::new("custom", "github-mirror");
    let job_metadata = serde_json::json!({});
    // A packet measured beside an unfinished gate, reviewed when asked.
    let measured = |has_drift: &str, reviewed: bool| {
        let mut steps = materialize_steps(&wf, &subject, JobId::new(), &job_metadata, StepId::new);
        steps[idx("opened")].status = StepStatus::Completed;
        steps[idx("measure")].status = StepStatus::Completed;
        steps[idx("measure")].metadata =
            serde_json::json!({"has_drift": has_drift, "source_gate_check": "no_known_failure"});
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        if reviewed {
            steps[idx("review")].status = StepStatus::Completed;
            reevaluate(&wf, &mut steps, &subject, &job_metadata);
        }
        steps
    };

    for reviewed in [false, true] {
        // (1) the refresh finds the red.
        let mut steps = measured("true", reviewed);
        assert_eq!(
            steps[idx("source-gate-failed")].status,
            StepStatus::Pending,
            "the terminal still waits while approve is undecided"
        );
        steps[idx("approve")].metadata["source_gate"] = serde_json::json!({"state": "failed"});
        reevaluate(&wf, &mut steps, &subject, &job_metadata);
        assert_eq!(
            steps[idx("source-gate-failed")].status,
            StepStatus::Ready,
            "a red recorded after the measurement must withdraw the approval"
        );

        // (2) nothing short of a red does.
        for state in [
            "green",
            "pending",
            "missing",
            "infrastructure_refused",
            "unreadable",
        ] {
            let mut steps = measured("true", reviewed);
            steps[idx("approve")].metadata["source_gate"] = serde_json::json!({"state": state});
            reevaluate(&wf, &mut steps, &subject, &job_metadata);
            assert_eq!(
                steps[idx("source-gate-failed")].status,
                StepStatus::Pending,
                "{state}"
            );
            let approve = if reviewed {
                StepStatus::Ready
            } else {
                StepStatus::Pending
            };
            assert_eq!(steps[idx("approve")].status, approve, "{state}");
        }
    }

    // (3) decided: the terminal is out of reach, whatever the step holds.
    let mut steps = measured("true", true);
    steps[idx("approve")].status = StepStatus::Completed;
    steps[idx("approve")].metadata =
        serde_json::json!({"decision": "approved", "source_gate": {"state": "failed"}});
    reevaluate(&wf, &mut steps, &subject, &job_metadata);
    assert_eq!(steps[idx("source-gate-failed")].status, StepStatus::Skipped);

    // (4) no drift, over a red gate: one terminal, not two.
    let mut steps = measured("false", false);
    steps[idx("approve")].metadata["source_gate"] = serde_json::json!({"state": "failed"});
    reevaluate(&wf, &mut steps, &subject, &job_metadata);
    assert_eq!(steps[idx("nothing-to-publish")].status, StepStatus::Ready);
    assert_ne!(steps[idx("source-gate-failed")].status, StepStatus::Ready);
}
