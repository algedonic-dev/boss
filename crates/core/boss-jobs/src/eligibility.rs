//! Who may hold a step, judged from the record (backlog 74515a2c, design
//! efb0e44d car 1).
//!
//! ONE PREDICATE FOR EVERY DOOR. Before this module the rule "a car's
//! review is not taken by its builder" lived in four copies that disagreed
//! on who the builder is (the design's table): the claim door and the
//! station pull read `built_by` alone, the release door `built_by` else the
//! run, the nominator both. This car moves the claim door and the station
//! pull onto [`review_refusal`]; car 3 moved the return reactor
//! (`jobs.return_stranded_review`, the lapse) onto [`latest_editor_of`];
//! backlog 72756166 (2026-12-09) moved `boss review`'s verdict door, the
//! release door, the conductor's re-judge at boarding and the nominator
//! onto [`latest_editor_of`] (`car_release::builder_actor`, read with the
//! run by `car_release::read_builder_actor`), after car 465dff41's
//! earlier editor was admitted at the claim and refused at the verdict.
//!
//! THE RULE IS THE LATEST EDITOR'S (David's decision 197882a9, 2026-12-01:
//! "a change's reviewer may not be its most recent editor; earlier editors
//! may"). `agent_run` on a car names the run of its last green, so after a
//! repair it names the repairer, while `built_by` keeps the original
//! builder. Reading `built_by` alone refused the original builder and
//! admitted the repairer, the reverse of the rule; and a car the auto-park
//! filed with no `built_by` refused nobody. The latest editor is the agent
//! of the run `agent_run` names, else `built_by` (design D2: the recorded,
//! signed actor, never a git author line).
//!
//! A CAR WITH NO EDITOR FAILS CLOSED (design D2): when the run was read and
//! neither it nor `built_by` names anyone, no seat may claim the car's
//! review, and the refusal says the car records no editor. A caller that
//! did not read the run ([`RunFact::NotRead`]) keeps the reading it had
//! before this car, `built_by` alone, and never fails closed: the door,
//! which always reads, is the judge.

use boss_core::job::{Job, Step};
use serde_json::Value;

/// The car metadata key naming the run of the car's last green.
pub const AGENT_RUN: &str = "agent_run";

/// The step profile whose holder must be independent of the car.
pub(crate) const REVIEWER: &str = "reviewer";

/// The declaration copied from the packet's pinned workflow.
pub(crate) const WORKFLOW_KEY: &str = "eligibility";

/// The step title a car's release step carries (design efb0e44d D4): the
/// one step `not-the-reviewer` may be declared on.
pub(crate) const RELEASE_STEP: &str = "release";

/// Whether a CHANGES repair is barred from the actor known by `names`: one
/// of its `reviewers` is the seat that asked for it (efe5454e). The claim
/// door asks this of the holder and the station pull of the puller, so a
/// pull never offers a repair the door would refuse (review 96385ebe).
pub fn asked_for_this_repair<'a>(
    reviewers: &[String],
    names: impl IntoIterator<Item = &'a str>,
) -> bool {
    names.into_iter().any(|name| {
        reviewers
            .iter()
            .any(|reviewer| name.eq_ignore_ascii_case(reviewer))
    })
}

/// Record predicates that the workflow can declare and the doors enforce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Predicate {
    NotLatestEditor,
    /// The holder is not the agent of the run that recorded the car's
    /// review verdict (design efb0e44d D2): a release is a second pair of
    /// eyes, so the seat that reviewed does not also release. Judged by
    /// [`reviewer_refusal`] at the claim and nomination doors.
    NotTheReviewer,
}

/// Does `step` declare `predicate` on its own row?
pub fn declares(step: &Step, predicate: Predicate) -> bool {
    step.metadata
        .get(WORKFLOW_KEY)
        .and_then(Value::as_array)
        .is_some_and(|predicates| {
            predicates.iter().any(|declared| {
                <Predicate as serde::Deserialize>::deserialize(declared)
                    .is_ok_and(|declared| declared == predicate)
            })
        })
}

/// A reviewer who recorded a RELEASE verdict at the car's held head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reviewer {
    pub run: String,
    pub actor: String,
}

/// Why a step declaring `not-the-reviewer` is not offered to a holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewerRefusal<'a> {
    /// The holder is the agent of the run that recorded the review.
    IsTheReviewer { actor: &'a str, run: &'a str },
    /// The car records no reviewer whose agent could be read, so no
    /// holder can be shown independent of it (fail closed, as D2's
    /// latest editor does).
    NoReviewerRecorded,
}

/// PURE: the `not-the-reviewer` predicate for `step`, held by the actor
/// `is` names in every spelling. An empty set leaves independence
/// unproven. Returns `None` when offered.
pub(crate) fn reviewer_refusal<'a>(
    step: &Step,
    reviewers: &'a [Reviewer],
    is: impl Fn(&str) -> bool,
) -> Option<ReviewerRefusal<'a>> {
    if !declares(step, Predicate::NotTheReviewer) {
        return None;
    }
    if reviewers.is_empty() {
        return Some(ReviewerRefusal::NoReviewerRecorded);
    }
    reviewers
        .iter()
        .find(|reviewer| is(&reviewer.actor))
        .map(|reviewer| ReviewerRefusal::IsTheReviewer {
            actor: &reviewer.actor,
            run: &reviewer.run,
        })
}

/// What a reader knows of the run a car's [`AGENT_RUN`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFact<'a> {
    /// The run was not read. Only `built_by` is judged, and a car with
    /// none is not refused (the reading before design efb0e44d car 1).
    NotRead,
    /// The run was read: its `metadata.agent`, or `None` when the car
    /// names no run, the run is not in the record, or it names no agent.
    Read(Option<&'a str>),
}

/// Which fact named the latest editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorSource {
    /// The agent of the run the car's `agent_run` names.
    AgentRun,
    /// The car's `built_by`.
    BuiltBy,
}

impl EditorSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentRun => "agent_run",
            Self::BuiltBy => "built_by",
        }
    }
}

/// The actor that last moved a car's head, and where that was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatestEditor<'a> {
    pub actor: &'a str,
    pub source: EditorSource,
}

/// Why a step is not offered to a holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotOffered<'a> {
    /// The holder is the car's latest editor.
    IsLatestEditor(LatestEditor<'a>),
    /// The car records no editor at all, so no holder is independent of it.
    NoEditorRecorded,
}

fn text<'a>(metadata: &'a Value, key: &str) -> Option<&'a str> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The run the car's last green recorded, as written on the car.
pub fn car_run(job: &Job) -> Option<&str> {
    text(&job.metadata, AGENT_RUN)
}

/// PURE: the car's latest editor: the run's agent when the run was read
/// and names one, else `built_by`. `None` when neither names anyone.
pub fn latest_editor<'a>(job: &'a Job, run: RunFact<'a>) -> Option<LatestEditor<'a>> {
    latest_editor_of(&job.metadata, run)
}

/// PURE: [`latest_editor`] over a car's metadata as a reactor holds it
/// on the wire, so the dispatcher's lapse reads the one rule the doors
/// judge by (design efb0e44d car 3, D6).
pub fn latest_editor_of<'a>(metadata: &'a Value, run: RunFact<'a>) -> Option<LatestEditor<'a>> {
    if let RunFact::Read(Some(agent)) = run {
        let agent = agent.trim();
        if !agent.is_empty() {
            return Some(LatestEditor {
                actor: agent,
                source: EditorSource::AgentRun,
            });
        }
    }
    text(metadata, crate::car::BUILT_BY).map(|actor| LatestEditor {
        actor,
        source: EditorSource::BuiltBy,
    })
}

/// Does `step` ask for independence from its car's latest editor?
/// Existing pinned rows still ask through the `reviewer` agent profile.
pub fn is_review(step: &Step) -> bool {
    declares(step, Predicate::NotLatestEditor)
        || step
            .metadata
            .get(crate::agent_spec::PROFILE_KEY)
            .and_then(Value::as_str)
            == Some(REVIEWER)
}

/// Is `step`, of a packet of kind `workflow`, a review of a car: held, or
/// landed? One reading for the assignments page, which says whether the
/// viewer may take it, and the door a stranded one goes back through.
pub fn is_car_review(workflow: &str, step: &Step) -> bool {
    workflow == crate::regions::CAR_KIND && is_review(step)
}

/// PURE: the `not-latest-editor` predicate for `step` on `job`, held by the
/// actor `is` names in every spelling. `None` when the step is offered.
pub fn review_refusal<'a>(
    job: &'a Job,
    step: &Step,
    run: RunFact<'a>,
    is: impl Fn(&str) -> bool,
) -> Option<NotOffered<'a>> {
    if !is_review(step) {
        return None;
    }
    match latest_editor(job, run) {
        Some(editor) if is(editor.actor) => Some(NotOffered::IsLatestEditor(editor)),
        Some(_) => None,
        None if matches!(run, RunFact::Read(_)) && job.kind == crate::regions::CAR_KIND => {
            Some(NotOffered::NoEditorRecorded)
        }
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{JobId, Priority, StepStatus, Subject};

    fn car(metadata: Value) -> Job {
        let mut job = Job::new(
            crate::regions::CAR_KIND,
            Subject::new("custom", "bosspipeline"),
            "A car",
            "emp-david",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
        );
        job.metadata = metadata;
        job
    }

    fn step(profile: &str) -> Step {
        let mut step = Step::new(JobId::new(), "task", "review", 1);
        step.status = StepStatus::Ready;
        step.metadata = serde_json::json!({ crate::agent_spec::PROFILE_KEY: profile });
        step
    }

    /// The brief's case: built by A, repaired by B. B is refused; A and C
    /// are offered.
    #[test]
    fn a_repaired_car_refuses_its_repairer_and_offers_its_builder() {
        let job = car(serde_json::json!({"built_by": "a", "agent_run": "run-b"}));
        let review = step("reviewer");
        let run = RunFact::Read(Some("b"));
        assert_eq!(
            review_refusal(&job, &review, run, |id| id == "b"),
            Some(NotOffered::IsLatestEditor(LatestEditor {
                actor: "b",
                source: EditorSource::AgentRun,
            }))
        );
        assert_eq!(review_refusal(&job, &review, run, |id| id == "a"), None);
        assert_eq!(review_refusal(&job, &review, run, |id| id == "c"), None);
    }

    /// No editor recorded and the run read: every holder is refused.
    #[test]
    fn a_car_with_no_editor_fails_closed_once_its_run_was_read() {
        let job = car(serde_json::json!({}));
        let review = step("reviewer");
        for holder in ["a", "b", "c"] {
            assert_eq!(
                review_refusal(&job, &review, RunFact::Read(None), |id| id == holder),
                Some(NotOffered::NoEditorRecorded)
            );
        }
    }

    /// A reader without the run keeps `built_by` alone and never fails
    /// closed (the door, which reads, judges).
    #[test]
    fn a_reader_that_did_not_read_the_run_keeps_built_by_alone() {
        let review = step("reviewer");
        let repaired = car(serde_json::json!({"built_by": "a", "agent_run": "run-b"}));
        assert!(review_refusal(&repaired, &review, RunFact::NotRead, |id| id == "a").is_some());
        assert_eq!(
            review_refusal(&repaired, &review, RunFact::NotRead, |id| id == "b"),
            None
        );
        let bare = car(serde_json::json!({}));
        assert_eq!(
            review_refusal(&bare, &review, RunFact::NotRead, |id| id == "a"),
            None
        );
    }

    /// The wire reading is the typed one: a reactor holding the car as
    /// JSON names the same latest editor the door does (design efb0e44d
    /// car 3, D6).
    #[test]
    fn the_wire_reading_names_the_same_latest_editor() {
        let md = serde_json::json!({"built_by": "a", "agent_run": "run-b"});
        let job = car(md.clone());
        for run in [
            RunFact::Read(Some("b")),
            RunFact::Read(None),
            RunFact::NotRead,
        ] {
            assert_eq!(
                latest_editor_of(&md, run),
                latest_editor(&job, run),
                "{run:?}"
            );
        }
        assert_eq!(
            latest_editor_of(&serde_json::json!({}), RunFact::Read(None)),
            None
        );
    }

    fn release() -> Step {
        let mut step = Step::new(JobId::new(), "task", RELEASE_STEP, 2);
        step.status = StepStatus::Ready;
        step.metadata =
            serde_json::json!({ WORKFLOW_KEY: ["not-latest-editor", "not-the-reviewer"] });
        step
    }

    /// `not-the-reviewer` refuses the reviewer run's agent, offers anyone
    /// else, and fails closed when no reviewer's agent was read.
    #[test]
    fn a_release_refuses_the_reviewer_and_fails_closed_without_one() {
        let rel = release();
        let read = [Reviewer {
            run: "run-r".into(),
            actor: "r".into(),
        }];
        assert_eq!(
            reviewer_refusal(&rel, &read, |id| id == "r"),
            Some(ReviewerRefusal::IsTheReviewer {
                actor: "r",
                run: "run-r"
            })
        );
        assert_eq!(reviewer_refusal(&rel, &read, |id| id == "c"), None);
        assert_eq!(
            reviewer_refusal(&rel, &[], |_| false),
            Some(ReviewerRefusal::NoReviewerRecorded)
        );
        // A step that does not declare it is not judged by it.
        assert_eq!(reviewer_refusal(&step("reviewer"), &[], |_| true), None);
        assert!(
            is_review(&rel),
            "the release also excludes the latest editor"
        );
    }

    /// The rule is the review profile's alone, and failing closed is a
    /// car's alone.
    #[test]
    fn only_a_cars_review_is_judged_and_only_a_car_fails_closed() {
        let job = car(serde_json::json!({"built_by": "a"}));
        assert_eq!(
            review_refusal(&job, &step("builder"), RunFact::Read(None), |id| id == "a"),
            None
        );
        let mut other = car(serde_json::json!({}));
        other.kind = "design-doc".into();
        assert_eq!(
            review_refusal(&other, &step("reviewer"), RunFact::Read(None), |_| true),
            None
        );
    }
}
