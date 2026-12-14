//! Layer 4: a `user-feedback` packet whose premise dies AT THE BUILD can
//! still be withdrawn — the same door backlog-item's `build` has carried
//! since 6c114a23.
//!
//! The defect (backlog 5b9e1a34, measured 2026-11-17 on feedback
//! d170b1c9 and again 2026-12-02 on six packets). David asked for a
//! reshaped top panel on the /it map; the design was approved and the
//! build opened. Before anyone built it the surface itself was retired
//! (R3 of 23a4b4d7, train #1638), and the board it had been folded into
//! (abf34cd0) closed stale. The builder correctly refused to build — and
//! then had nowhere to put that answer. The row's `build` declared no
//! disposition, and `duplicate` and `declined` read triage, investigate
//! and the review only, so once the build opened the one terminal left
//! was `closed`, whose outcome is `completed`: it records the work as
//! done. Six approved /it feedback packets (84cba7e2, 9fa458cf,
//! d170b1c9, a21723cf, 5e7939c1, d0d46f02) stood at `build` that way,
//! every one about a surface that no longer exists.
//!
//! THE FIX IS ROW DATA, the shape backlog-item already proved: an
//! OPTIONAL `disposition` on `build` (stale|duplicate|decline) with an
//! `evidence` string beside it, a `stale` terminal reading it, a build
//! arm on `duplicate` and `declined`, and `closed`'s build disjunct
//! stated as the NEGATIVE of the three, so a build that built still
//! closes as completed and two terminals never go Ready off one write.
//!
//! These drive the REAL readiness engine against the REAL platform
//! bundle, for the reason `backlog_item_design_routes_onward` gives: a
//! fixture copy of the spec would keep passing while the shipped row
//! stayed broken.

use boss_core::job::{Job, Priority, Step, StepId, StepStatus, Subject};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, platform_bundle_path, reevaluate};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::step_registry::StepRegistry;
use serde_json::json;

const DESIGN: &str = "3dfdb8c4-0000-4000-8000-000000000000";

fn feedback() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "user-feedback")
        .expect("user-feedback ships in the platform bundle")
}

fn step_mut<'a>(steps: &'a mut [Step], slug: &str) -> &'a mut Step {
    steps
        .iter_mut()
        .find(|s| s.spec_slug.as_deref() == Some(slug))
        .unwrap_or_else(|| panic!("no step `{slug}`"))
}

fn status(steps: &[Step], slug: &str) -> StepStatus {
    steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some(slug))
        .unwrap_or_else(|| panic!("no step `{slug}` on the packet"))
        .status
}

fn open(steps: &[Step], slug: &str) -> bool {
    matches!(status(steps, slug), StepStatus::Ready | StepStatus::Active)
}

/// Complete `slug` with `keys` laid over its metadata — judged by the
/// step's declared field contract first, as the completion door does.
fn complete(
    spec: &WorkflowSpec,
    job: &Job,
    steps: &mut [Step],
    slug: &str,
    keys: serde_json::Value,
) -> Result<(), String> {
    assert!(
        open(steps, slug),
        "step `{slug}` is `{:?}`, not actionable",
        status(steps, slug)
    );
    let step = step_mut(steps, slug);
    for (k, v) in keys.as_object().cloned().unwrap_or_default() {
        step.metadata[k] = v;
    }
    StepRegistry::validate_authored_fields(&step.fields, &step.metadata)
        .map_err(|e| format!("{slug}: {e:?}"))?;
    step.status = StepStatus::Completed;
    reevaluate(spec, steps, &job.subject, &job.metadata);
    Ok(())
}

/// A feedback packet on /it, submitted and standing at triage.
fn submitted(spec: &WorkflowSpec) -> (Job, Vec<Step>) {
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "/it"),
        "Feedback on /it",
        "emp-david",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 11, 17).unwrap(),
    );
    job.status = boss_core::job::JobStatus::Open;
    job.metadata = json!({
        "message": "Make the top panel the alarm panel, with a control panel on the right.",
        "route": "/it",
        "submitted_by": "emp-david",
    });
    let mut steps = materialize_steps(spec, &job.subject, job.id, &job.metadata, StepId::new);
    step_mut(&mut steps, "submitted").status = StepStatus::Completed;
    reevaluate(spec, &mut steps, &job.subject, &job.metadata);
    (job, steps)
}

/// The two ways a build opens that a refutation can meet: triage chose
/// `build`, or — the shape all six waiting packets stand in — a design
/// was drafted and the founder approved it.
#[derive(Clone, Copy, Debug)]
enum Route {
    Triage,
    ApprovedDesign,
}

fn at_build(spec: &WorkflowSpec, route: Route) -> (Job, Vec<Step>) {
    let (job, mut steps) = submitted(spec);
    match route {
        Route::Triage => {
            complete(
                spec,
                &job,
                &mut steps,
                "triage",
                json!({ "disposition": "build" }),
            )
            .expect("triage routes to build");
        }
        Route::ApprovedDesign => {
            complete(
                spec,
                &job,
                &mut steps,
                "triage",
                json!({ "disposition": "design" }),
            )
            .expect("triage routes to design");
            complete(
                spec,
                &job,
                &mut steps,
                "draft-design",
                json!({ "design_id": DESIGN }),
            )
            .expect("the draft files its design");
            complete(
                spec,
                &job,
                &mut steps,
                "design-review",
                json!({ "verdict": "approved", "answer": "Build the two-column board." }),
            )
            .expect("the founder approves");
        }
    }
    assert!(open(&steps, "build"), "{route:?}: the build must be open");
    (job, steps)
}

const ROUTES: [Route; 2] = [Route::Triage, Route::ApprovedDesign];

/// THE DEFECT ITSELF. Standing at an open build, the withdrawal
/// terminals must be PENDING, not Skipped — a skipped step never comes
/// back, and on the six packets `duplicate` and `declined` were both
/// skipped the moment the build opened, leaving `closed` alone.
#[test]
fn an_open_build_keeps_its_withdrawal_terminals_alive() {
    let spec = feedback();
    for route in ROUTES {
        let (_, steps) = at_build(&spec, route);
        for slug in ["stale", "duplicate", "declined"] {
            assert_eq!(
                status(&steps, slug),
                StepStatus::Pending,
                "{route:?}: `{slug}` must stay reachable from the build"
            );
        }
    }
}

/// A builder that refutes the premise completes `build` with a
/// disposition and the evidence for it, and the packet lands on the
/// terminal that disposition names, carrying that outcome — a count
/// that reads terminals sees a withdrawal, never a completion.
#[test]
fn a_refuting_build_reaches_the_terminal_its_disposition_names() {
    let spec = feedback();
    for route in ROUTES {
        for (disposition, terminal, outcome, kind) in [
            ("stale", "stale", "stale", "withdrawn"),
            ("duplicate", "duplicate", "duplicate", "withdrawn"),
            ("decline", "declined", "declined", "aborted"),
        ] {
            let (job, mut steps) = at_build(&spec, route);
            complete(
                &spec,
                &job,
                &mut steps,
                "build",
                json!({
                    "disposition": disposition,
                    "evidence": "The surface this feedback reshapes was retired in train #1638.",
                }),
            )
            .unwrap_or_else(|e| panic!("{route:?} {disposition}: {e}"));

            assert!(
                open(&steps, terminal),
                "{route:?}: `disposition = {disposition}` must open `{terminal}` — it is `{:?}`",
                status(&steps, terminal)
            );
            assert!(
                !open(&steps, "closed"),
                "{route:?} {disposition}: `closed` must not race `{terminal}` — one \
                 refutation, one terminal"
            );
            let declared = spec
                .steps
                .iter()
                .find(|s| s.title == terminal)
                .expect("the terminal is on the row");
            assert_eq!(
                declared.terminal.as_ref().map(|t| t.outcome.as_str()),
                Some(outcome),
                "`{terminal}` must close with the `{outcome}` outcome"
            );
            assert_eq!(declared.metadata_defaults["outcome_kind"], kind);
        }
    }
}

/// THE REGRESSION THIS MUST NOT CAUSE. A build that built — the
/// `complete-feedback-branch-on-car-merged` rule completes it with no
/// disposition — still closes the packet as `completed`: boss-expr
/// reads the missing key as Absent, false against every literal, so the
/// negative disjunct holds and every withdrawal is skipped.
#[test]
fn a_build_that_built_still_closes_as_completed() {
    let spec = feedback();
    for route in ROUTES {
        let (job, mut steps) = at_build(&spec, route);
        complete(&spec, &job, &mut steps, "build", json!({})).expect("a plain build completes");
        assert!(
            open(&steps, "closed"),
            "{route:?}: an ordinary build closes the packet — `closed` is `{:?}`",
            status(&steps, "closed")
        );
        for slug in ["stale", "duplicate", "declined"] {
            assert_eq!(
                status(&steps, slug),
                StepStatus::Skipped,
                "{route:?}: a build that built withdraws nothing — `{slug}`"
            );
        }
    }
}

/// The disposition is ENUM-CHECKED at completion, so a value outside the
/// set is refused rather than skipping every successor and wedging the
/// packet open. It omits the routes a builder does not take: a builder
/// refutes a packet, it does not re-route one, and `delivered` (which
/// backlog-item proves through a live read-back) has no such step here.
#[test]
fn a_disposition_outside_the_set_is_refused() {
    let spec = feedback();
    for value in ["build", "design", "delivered", "resolved"] {
        let (job, mut steps) = at_build(&spec, Route::ApprovedDesign);
        let refused = complete(
            &spec,
            &job,
            &mut steps,
            "build",
            json!({ "disposition": value }),
        );
        assert!(
            refused.is_err(),
            "`disposition = {value}` must be refused on `build`, not accepted"
        );
    }
}
