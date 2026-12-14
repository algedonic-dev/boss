//! Atomic packet translation (design 429cf74a, backlog f375ae85): a
//! source packet ends on its declared terminal and a successor is
//! admitted in its place, as ONE decision over the rows an adapter holds
//! under its write fence.
//!
//! [`TranslationBasis`] is what the caller observed. [`decide`] judges a
//! [`Translation`] against the rows as they stand and answers the whole
//! write or none of it — the pure half both adapters share, as
//! `guarded_admission` is for delayed admission. It supplies no lock or
//! write authority: an adapter must call it inside the transaction that
//! also admits the successor and writes what it answers, fenced against
//! the step door and the close door. The in-memory and Pg adapters
//! implement the port (`JobsRepository::translate_packet_at`); the HTTP
//! door and the supersession handler do not yet, so nothing live calls it.
//!
//! THE FENCE IS THE SKIP. The translation completes the declared
//! terminal and skips every other open step of the source in the same
//! write that admits the successor, so the sign-off it found unsigned is
//! frozen in that commit. An approval judged on the row as observed then
//! fails its version compare, and one judged on the row as written moves
//! a frozen column (`port::terminal_write_moves_frozen`); either way the
//! step door refuses it. An approval that committed first fails the
//! basis, and nothing — no successor, no source write — commits.
use std::collections::BTreeMap;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Step, StepId, StepStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::conditional_metadata::{Expected, expectations_match, validate_expectations};
use crate::port::StepVersion;

pub mod command;
pub mod declaration;

pub(crate) const OCCUPIED_SUCCESSOR_STEP: &str =
    "translation successor step id is already occupied";
pub(crate) const PREPARATION_EXPIRED: &str = "packet translation preparation deadline expired";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslationBasis {
    pub source: JobId,
    pub workflow_kind: String,
    pub workflow_version: i32,
    pub steps: Vec<StepExpectation>,
    pub metadata: BTreeMap<String, Expected>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepExpectation {
    pub id: StepId,
    pub status: StepStatus,
    // Missing is not an expectation of nobody, just as for completion.
    #[serde(deserialize_with = "crate::conditional_completion::present_holder")]
    pub assignee_id: Option<String>,
    /// The scoped token from the versioned read; mandatory for translation.
    pub version: String,
}

impl TranslationBasis {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.source.inner().as_uuid().is_nil()
            || self.workflow_kind.trim().is_empty()
            || self.workflow_version < 1
        {
            return Err("translation requires a source and pinned workflow identity");
        }
        if self.steps.is_empty()
            || self.steps.iter().enumerate().any(|(index, expected)| {
                expected.id.inner().as_uuid().is_nil()
                    || expected.version.trim().is_empty()
                    || expected
                        .assignee_id
                        .as_deref()
                        .is_some_and(|id| id.trim().is_empty())
                    || matches!(expected.status, StepStatus::Completed | StepStatus::Skipped)
                    || self.steps[..index]
                        .iter()
                        .any(|other| other.id == expected.id)
            })
        {
            return Err("translation requires unique nonterminal source step expectations");
        }
        validate_expectations(&self.metadata)
    }

    pub fn matches(&self, job: &Job, steps: &[(Step, StepVersion)]) -> bool {
        self.validate().is_ok()
            && job.id == self.source
            && job.kind == self.workflow_kind
            && job.workflow_version == self.workflow_version
            && job.status == JobStatus::Open
            && job.metadata.is_object()
            && self.steps.iter().all(|expected| {
                let mut found = steps.iter().filter(|(step, _)| step.id == expected.id);
                found.next().is_some_and(|(step, version)| {
                    step.job_id == self.source
                        && step.status == expected.status
                        && step.assignee_id == expected.assignee_id
                        && version.scoped_token(&step.job_id, &step.id) == expected.version
                }) && found.next().is_none()
            })
            && expectations_match(&self.metadata, &job.metadata)
    }
}

/// The source's declared terminal: the step the translation completes
/// and the outcome its close records. The caller resolves both from the
/// source's PINNED protocol row, never today's active one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terminal {
    pub step: StepId,
    pub outcome: String,
}

/// One translation: end the source on `terminal`, merge `edges` into its
/// metadata, and admit `successor` with its steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Translation {
    pub basis: TranslationBasis,
    pub terminal: Terminal,
    /// The source-side record of the translation (for publish:
    /// `superseded_by`, `supersession_translation`). Each key must be
    /// guarded ABSENT in the basis, so a second translation of the same
    /// source is refused rather than overwriting the first.
    pub edges: Map<String, Value>,
    pub successor: Job,
    pub successor_steps: Vec<Step>,
}

/// Keys only a close writes (`job_outcome`, `stamp_close_instant`) or
/// only the server owns (`metadata_immutability`); never an edge.
const RESERVED_EDGES: [&str; 4] = [
    crate::job_outcome::OUTCOME_KEY,
    "closed_at",
    crate::metadata_immutability::KEY,
    crate::metadata_immutability::GUARDED_KEY,
];

impl Translation {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.basis.validate()?;
        if self.terminal.outcome.trim().is_empty()
            || !self
                .basis
                .steps
                .iter()
                .any(|expected| expected.id == self.terminal.step)
        {
            return Err("translation requires an observed terminal step and its outcome");
        }
        if self.edges.is_empty()
            || self.edges.iter().any(|(key, value)| {
                value.is_null()
                    || RESERVED_EDGES.contains(&key.as_str())
                    || self
                        .basis
                        .metadata
                        .get(key)
                        .is_none_or(|expected| expected.present)
            })
        {
            return Err(
                "translation edges must be non-null, unreserved and guarded absent on the source",
            );
        }
        let mut ids = std::collections::HashSet::new();
        if self.successor.id == self.basis.source
            || self.successor.status != JobStatus::Open
            || self
                .successor_steps
                .iter()
                .any(|step| step.job_id != self.successor.id || !ids.insert(step.id))
        {
            return Err("translation requires a distinct open successor that owns its steps");
        }
        Ok(())
    }
}

/// One call of [`crate::port::JobsRepository::translate_packet_at`]:
/// the translation and the successor's admission events, built by the
/// caller as plain admission builds them (one STEP_CREATED per step,
/// index-aligned).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub translation: Translation,
    pub successor_job_events: Vec<boss_core::event::Event>,
    pub successor_step_events: Vec<boss_core::event::Event>,
}

/// What a translation call did. Only `Translated` wrote anything.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Translated { source: Box<Job>, successor: JobId },
    Replayed,
    Refused(Refusal),
}

/// A returned error's durable-write guarantee, determined by the adapter's
/// transaction phase, never by parsing the storage error (f375ae85).
/// No returned value after cancellation or interruption is still UNKNOWN;
/// it is not evidence of `NotWritten`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This call dispatched no COMMIT. Preparation may have issued writes
    /// inside an uncommitted transaction. This per-call guarantee does not
    /// settle an earlier CommitUnknown for the same logical request; that
    /// command still requires reconciliation with its original identity.
    #[error("packet translation did not commit: {0}")]
    NotWritten(#[source] crate::port::JobsError),
    /// COMMIT was dispatched and failed to return success. Even an error
    /// that looks definite is reconciled with the original logical request
    /// and a fresh preparation deadline; it must not invite a new identity.
    #[error("packet translation COMMIT outcome unknown; reconcile the original request: {0}")]
    CommitUnknown(#[source] crate::port::JobsError),
}

/// Why nothing was written.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    Invalid(&'static str),
    SourceMissing,
    /// The source no longer stands as observed: a guarded step completed
    /// (an approval landed), was reassigned or written, or the source
    /// closed or changed protocol or metadata.
    Changed,
    /// An open source step the basis does not name: the translation
    /// would freeze state nobody observed. This is how a basis that
    /// leaves out the sign-off is refused without core knowing which
    /// step signs.
    Unobserved(StepId),
    /// Another packet holds the successor's id, or the same id under a
    /// different request.
    SuccessorTaken(JobId),
}

/// The source rows the translation writes.
#[derive(Debug, Clone, PartialEq)]
pub struct Writes {
    pub old_status: JobStatus,
    /// Closed, with the edges, the outcome and the close instant.
    pub source: Job,
    /// Every source step that moves, in the order read: the terminal
    /// completed, every other open step skipped.
    pub steps: Vec<Step>,
}

impl Writes {
    /// The metadata keys this close merged — the edges, the outcome and
    /// the close instant — as `close_job_at` names its owned fields.
    pub fn merged(&self, t: &Translation) -> Map<String, Value> {
        t.edges
            .keys()
            .map(String::as_str)
            .chain([crate::job_outcome::OUTCOME_KEY, "closed_at"])
            .filter_map(|key| {
                self.source
                    .metadata
                    .get(key)
                    .map(|value| (key.to_string(), value.clone()))
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Admit the successor and write these, in the transaction that
    /// judged them.
    Translate(Box<Writes>),
    /// This translation already committed; write nothing.
    Replayed,
    Refused(Refusal),
}

fn is_open(status: StepStatus) -> bool {
    !matches!(status, StepStatus::Completed | StepStatus::Skipped)
}

/// The same request: what admission compares of a packet it already
/// holds under the id.
fn same_successor(standing: &Job, wanted: &Job) -> bool {
    standing.id == wanted.id
        && standing.kind == wanted.kind
        && standing.workflow_version == wanted.workflow_version
        && standing.subject == wanted.subject
        && standing.title == wanted.title
}

/// PURE: judge `t` against the source row, ALL of its steps with their
/// versions, and the packet standing under the successor's id, as an
/// adapter read them under its fence. `actor` and `now` stamp the
/// terminal's completion and the close.
pub fn decide(
    t: &Translation,
    source: Option<&Job>,
    steps: &[(Step, StepVersion)],
    standing: Option<&Job>,
    actor: &ActorId,
    now: DateTime<Utc>,
) -> Decision {
    if let Err(why) = t.validate() {
        return Decision::Refused(Refusal::Invalid(why));
    }
    let Some(source) = source.filter(|job| job.id == t.basis.source) else {
        return Decision::Refused(Refusal::SourceMissing);
    };
    // A replay is recognised by the witness the first commit left: the
    // source closed on this outcome carrying exactly these edges, its
    // terminal completed, and this successor under its id.
    let replayed = source.status == JobStatus::Closed
        && source.metadata.get(crate::job_outcome::OUTCOME_KEY)
            == Some(&Value::String(t.terminal.outcome.clone()))
        && t.edges
            .iter()
            .all(|(key, value)| source.metadata.get(key) == Some(value))
        && steps.iter().any(|(step, _)| {
            step.id == t.terminal.step
                && step.job_id == source.id
                && step.status == StepStatus::Completed
        })
        && standing.is_some_and(|job| same_successor(job, &t.successor));
    if replayed {
        return Decision::Replayed;
    }
    // Never adopted: a packet already under the id is not this
    // translation's successor unless the replay witness above says so.
    if let Some(job) = standing {
        return Decision::Refused(Refusal::SuccessorTaken(job.id));
    }
    // The approval race (f375ae85): judged on the rows as they stand
    // under the fence, not on the listing the caller read.
    if !t.basis.matches(source, steps) {
        return Decision::Refused(Refusal::Changed);
    }
    if let Some((step, _)) = steps
        .iter()
        .find(|(step, _)| is_open(step.status) && !t.basis.steps.iter().any(|e| e.id == step.id))
    {
        return Decision::Refused(Refusal::Unobserved(step.id));
    }
    // Both adapters preserve the recorded admission instants: rebuild's
    // historical fallback must not introduce live/replay drift on a new
    // translation. Keep this after the replay witness, which writes nothing.
    // Raw admission/rebuild repair remains separate (7d1f0662).
    if source.opened_at.is_none() {
        return Decision::Refused(Refusal::Invalid(
            "translation source has no recorded opened_at instant",
        ));
    }
    if t.successor.opened_at.is_none() {
        return Decision::Refused(Refusal::Invalid(
            "translation successor has no recorded opened_at instant",
        ));
    }
    // Recovery prevents a NEW close. The durable replay witness and
    // existing no-write refusals above retain their recorded meaning.
    if crate::recovery_hold::admit_completion(&source.metadata, now).is_err() {
        return Decision::Refused(Refusal::Invalid(
            "the source recovery window has not elapsed or cannot be established",
        ));
    }
    let written: Vec<Step> = steps
        .iter()
        .filter(|(step, _)| is_open(step.status))
        .map(|(step, _)| {
            let mut next = step.clone();
            if step.id == t.terminal.step {
                next.status = StepStatus::Completed;
                next.completed_on = Some(now.date_naive());
                next.completed_at = Some(now);
                next.completed_by = Some(actor.clone());
            } else {
                next.status = StepStatus::Skipped;
            }
            next
        })
        .collect();
    let mut metadata = source.metadata.as_object().cloned().unwrap_or_default();
    metadata.extend(t.edges.clone());
    metadata.insert(
        crate::job_outcome::OUTCOME_KEY.into(),
        Value::String(t.terminal.outcome.clone()),
    );
    metadata.insert("closed_at".into(), Value::String(now.to_rfc3339()));
    Decision::Translate(Box::new(Writes {
        old_status: source.status,
        source: Job {
            status: JobStatus::Closed,
            closed_on: Some(now.date_naive()),
            metadata: Value::Object(metadata),
            ..source.clone()
        },
        steps: written,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Priority, Subject};
    use serde_json::json;

    fn fixture() -> (TranslationBasis, Job, Vec<(Step, StepVersion)>) {
        let mut job = Job::new(
            "fixture",
            Subject::new("custom", "fixture"),
            "Source",
            "agent-test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
        );
        job.status = JobStatus::Open;
        let mut step = Step::new(job.id, "sign-off", "Authority", 0);
        step.status = StepStatus::Ready;
        let version = StepVersion::new(1);
        let basis = TranslationBasis {
            source: job.id,
            workflow_kind: job.kind.clone(),
            workflow_version: job.workflow_version,
            steps: vec![StepExpectation {
                id: step.id,
                status: step.status,
                assignee_id: step.assignee_id.clone(),
                version: version.scoped_token(&step.job_id, &step.id),
            }],
            metadata: BTreeMap::from([(
                "successor".into(),
                Expected {
                    present: false,
                    value: json!(null),
                },
            )]),
        };
        (basis, job, vec![(step, version)])
    }

    #[test]
    fn a_source_step_metadata_write_invalidates_its_observed_version() {
        let (basis, job, mut steps) = fixture();
        steps[0].0.metadata = json!({"source_sha": "new-head"});
        steps[0].1 = StepVersion::new(2);
        assert!(!basis.matches(&job, &steps));
    }

    #[test]
    fn omitted_or_blank_step_guards_are_not_wildcards() {
        let (basis, _, _) = fixture();
        let wire = serde_json::to_value(&basis.steps[0]).unwrap();
        for field in ["assignee_id", "version"] {
            let mut missing = wire.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<StepExpectation>(missing).is_err(),
                "{field}"
            );
        }
        for holder in [None, Some("   ")] {
            let mut invalid = basis.clone();
            if let Some(holder) = holder {
                invalid.steps[0].assignee_id = Some(holder.into());
            } else {
                invalid.steps[0].version.clear();
            }
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn conditional_writes_and_translation_share_metadata_expectations() {
        let (mut basis, mut job, steps) = fixture();
        for expected in [
            Expected {
                present: false,
                value: json!(null),
            },
            Expected {
                present: true,
                value: json!(null),
            },
            Expected {
                present: true,
                value: json!({"nested": [1, 2]}),
            },
        ] {
            basis.metadata.insert("successor".into(), expected);
            let command = crate::conditional_metadata::Command {
                contract_version: 1,
                idempotency_key: uuid::Uuid::new_v4(),
                expected: basis.metadata.clone(),
                patch: serde_json::Map::from_iter([("successor".into(), json!("next"))]),
                immutable_keys: vec![],
                expected_step: None,
                guarded_keys: vec![],
            };
            assert!(command.validate().is_ok());
            for metadata in [
                json!({}),
                json!({"successor": null}),
                json!({"successor": {"nested": [1, 2]}}),
                json!({"successor": "other"}),
            ] {
                job.metadata = metadata;
                assert_eq!(basis.matches(&job, &steps), command.matches(&job));
            }
        }
    }

    #[test]
    fn reassignment_after_snapshot_refuses_the_old_basis() {
        let (basis, job, mut steps) = fixture();
        steps[0].0.assignee_id = Some("another-executor".into());
        assert!(!basis.matches(&job, &steps));
    }

    #[test]
    fn the_step_expectation_carries_an_explicit_holder_and_version() {
        let (basis, _, _) = fixture();
        let wire = json!({"id": basis.steps[0].id, "status": "ready",
                          "assignee_id": null, "version": "observed-row-token"});
        let expected: StepExpectation = serde_json::from_value(wire.clone())
            .expect("translation guards carry the holder and row version");
        assert_eq!(serde_json::to_value(expected).unwrap(), wire);
    }

    #[test]
    fn a_nonobject_source_metadata_never_matches_an_absence_guard() {
        let (basis, mut job, steps) = fixture();
        for metadata in [json!(null), json!([]), json!("unreadable"), json!(17)] {
            job.metadata = metadata;
            assert!(!basis.matches(&job, &steps));
        }
    }

    #[test]
    fn approval_after_snapshot_refuses_the_old_basis() {
        let (basis, job, mut steps) = fixture();
        assert!(basis.matches(&job, &steps));
        steps[0].0.status = StepStatus::Completed;
        assert!(!basis.matches(&job, &steps));
    }

    #[test]
    fn missing_foreign_and_duplicate_step_evidence_refuses() {
        let (basis, job, steps) = fixture();
        assert!(!basis.matches(&job, &[]));
        let mut foreign = steps.clone();
        foreign[0].0.job_id = JobId::new();
        assert!(!basis.matches(&job, &foreign));
        assert!(!basis.matches(&job, &[steps[0].clone(), steps[0].clone()]));
    }

    #[test]
    fn source_identity_protocol_and_status_are_part_of_the_basis() {
        let (basis, job, steps) = fixture();
        let mut changed = job.clone();
        changed.id = JobId::new();
        assert!(!basis.matches(&changed, &steps));
        changed = job.clone();
        changed.workflow_version += 1;
        assert!(!basis.matches(&changed, &steps));
        changed = job.clone();
        changed.kind.push_str("-other");
        assert!(!basis.matches(&changed, &steps));
        changed = job.clone();
        changed.status = JobStatus::Closed;
        assert!(!basis.matches(&changed, &steps));
    }

    #[test]
    fn absence_is_distinct_from_explicit_null() {
        let (mut basis, mut job, steps) = fixture();
        job.metadata = json!({"successor": null});
        assert!(!basis.matches(&job, &steps));
        basis.metadata.get_mut("successor").unwrap().present = true;
        assert!(basis.matches(&job, &steps));
        job.metadata = json!({"successor": "different"});
        assert!(!basis.matches(&job, &steps));
    }

    #[test]
    fn invalid_or_terminal_expectations_never_match() {
        let (basis, job, steps) = fixture();
        let mut invalid = basis.clone();
        invalid.steps.clear();
        assert!(invalid.validate().is_err());
        assert!(!invalid.matches(&job, &steps));
        invalid = basis.clone();
        invalid.steps.push(invalid.steps[0].clone());
        assert!(invalid.validate().is_err());
        for status in [StepStatus::Completed, StepStatus::Skipped] {
            invalid = basis.clone();
            invalid.steps[0].status = status;
            assert!(invalid.validate().is_err());
        }
        invalid = basis.clone();
        invalid.workflow_version = 0;
        assert!(invalid.validate().is_err());
        invalid = basis.clone();
        invalid.workflow_kind.clear();
        assert!(invalid.validate().is_err());
        invalid = basis;
        invalid.metadata.get_mut("successor").unwrap().value = json!(1);
        assert!(invalid.validate().is_err());
    }

    /// The decision over a publish-shaped source, in the two commit
    /// orders design 429cf74a names and the refusals around them.
    mod decide {
        use super::super::*;
        use boss_core::job::{Priority, Subject};
        use serde_json::json;

        struct World {
            translation: Translation,
            source: Job,
            steps: Vec<(Step, StepVersion)>,
        }

        fn slug(steps: &[(Step, StepVersion)], slug: &str) -> usize {
            steps
                .iter()
                .position(|(s, _)| s.spec_slug.as_deref() == Some(slug))
                .unwrap()
        }

        fn now() -> DateTime<Utc> {
            "2026-11-20T00:10:00Z".parse().unwrap()
        }

        fn dispatcher() -> ActorId {
            "automation:rule:a-stale-unsigned-publish-is-superseded-daily"
                .parse()
                .unwrap()
        }

        /// d91c2b7b's shape on 2026-11-16: measured, review held by an
        /// agent, `approve` unsigned, both terminals waiting. The basis
        /// is what the handler's listing observed: every open step.
        fn world() -> World {
            let mut source = Job::new(
                "publish-to-github",
                Subject::new("custom", "github-mirror"),
                "Publish to the public GitHub mirror",
                "rule:publish-to-github-daily",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            );
            source.status = JobStatus::Open;
            source.opened_at = Some(now());
            source.metadata = json!({"target": "origin/main",
                "drift_refresh": {"source_sha": "2766f12b"}});
            let shape = [
                ("measure", StepStatus::Completed, None),
                ("review", StepStatus::Ready, Some("agent-claude")),
                ("approve", StepStatus::Pending, None),
                ("superseded", StepStatus::Pending, None),
                ("pr-opened", StepStatus::Pending, None),
            ];
            let steps: Vec<(Step, StepVersion)> = shape
                .into_iter()
                .enumerate()
                .map(|(i, (name, status, holder))| {
                    let mut step = Step::new(source.id, "task", name, i as i32);
                    step.spec_slug = Some(name.into());
                    step.status = status;
                    step.assignee_id = holder.map(str::to_string);
                    (step, StepVersion::new(10 + i as i64))
                })
                .collect();
            let observed = steps
                .iter()
                .filter(|(s, _)| is_open(s.status))
                .map(|(s, v)| StepExpectation {
                    id: s.id,
                    status: s.status,
                    assignee_id: s.assignee_id.clone(),
                    version: v.scoped_token(&s.job_id, &s.id),
                })
                .collect();
            let absent = Expected {
                present: false,
                value: Value::Null,
            };
            let mut successor = source.clone();
            successor.id = JobId::new();
            successor.metadata = json!({"supersedes": source.id.to_string()});
            let successor_steps = vec![Step::new(successor.id, "task", "measure", 0)];
            let translation = Translation {
                basis: TranslationBasis {
                    source: source.id,
                    workflow_kind: source.kind.clone(),
                    workflow_version: source.workflow_version,
                    steps: observed,
                    metadata: BTreeMap::from([
                        ("superseded_by".into(), absent.clone()),
                        ("supersession_translation".into(), absent),
                    ]),
                },
                terminal: Terminal {
                    step: steps[slug(&steps, "superseded")].0.id,
                    outcome: "superseded".into(),
                },
                edges: Map::from_iter([
                    ("superseded_by".into(), json!(successor.id.to_string())),
                    (
                        "supersession_translation".into(),
                        json!("its approve sign-off was not completed"),
                    ),
                ]),
                successor,
                successor_steps,
            };
            World {
                translation,
                source,
                steps,
            }
        }

        fn decide_in(w: &World, standing: Option<&Job>) -> Decision {
            decide(
                &w.translation,
                Some(&w.source),
                &w.steps,
                standing,
                &dispatcher(),
                now(),
            )
        }

        #[test]
        fn a_translation_cannot_close_an_unexpired_or_unknown_recovery_hold() {
            for metadata in [
                json!({"recovered_at":now().to_rfc3339(),"held_days":7}),
                json!({"held_days":7}),
            ] {
                let mut w = world();
                w.source
                    .metadata
                    .as_object_mut()
                    .unwrap()
                    .extend(metadata.as_object().unwrap().clone());
                assert!(
                    matches!(decide_in(&w, None), Decision::Refused(_)),
                    "a translation is still a close"
                );
            }
            let mut w = world();
            w.source.metadata.as_object_mut().unwrap().extend(
                json!({"recovered_at":(now()-chrono::Duration::days(7)).to_rfc3339(),"held_days":7})
                    .as_object().unwrap().clone());
            assert!(
                matches!(decide_in(&w, None), Decision::Translate(_)),
                "exact expiry permits translation"
            );
        }

        /// The reviewer's interleaving (run b01f38e1): the listing saw
        /// `approve` unsigned, David signed before the write. Nothing is
        /// written — no successor, no edge, no close.
        #[test]
        fn an_approval_committed_after_the_observation_refuses_the_whole_translation() {
            let mut w = world();
            let approve = slug(&w.steps, "approve");
            w.steps[approve].0.status = StepStatus::Completed;
            w.steps[approve].0.completed_by = Some(ActorId::human("emp-david"));
            w.steps[approve].1 = StepVersion::new(99);
            assert_eq!(decide_in(&w, None), Decision::Refused(Refusal::Changed));
            // Even if only the row moved, with the status the same.
            let mut w = world();
            w.steps[approve].1 = StepVersion::new(99);
            assert_eq!(decide_in(&w, None), Decision::Refused(Refusal::Changed));
        }

        /// The other order: the translation wins. The source closes on
        /// its terminal with the edges, every other open step skipped —
        /// `approve` included — so an approval arriving afterwards moves
        /// a frozen column and the step door refuses it.
        #[test]
        fn a_translation_that_commits_first_freezes_the_unsigned_approval() {
            let w = world();
            let Decision::Translate(writes) = decide_in(&w, None) else {
                panic!("{:?}", decide_in(&w, None));
            };
            assert_eq!(writes.old_status, JobStatus::Open);
            assert_eq!(writes.source.status, JobStatus::Closed);
            assert_eq!(writes.source.closed_on, Some(now().date_naive()));
            let md = &writes.source.metadata;
            assert_eq!(md["outcome"], "superseded");
            assert_eq!(md["closed_at"], now().to_rfc3339());
            assert_eq!(md["target"], "origin/main", "other keys are kept");
            for (key, value) in &w.translation.edges {
                assert_eq!(&md[key], value, "{key}");
            }
            let status = |name: &str| {
                writes
                    .steps
                    .iter()
                    .find(|s| s.spec_slug.as_deref() == Some(name))
                    .map(|s| s.status)
            };
            assert_eq!(status("superseded"), Some(StepStatus::Completed));
            assert_eq!(status("approve"), Some(StepStatus::Skipped));
            assert_eq!(status("review"), Some(StepStatus::Skipped));
            assert_eq!(status("pr-opened"), Some(StepStatus::Skipped));
            assert_eq!(status("measure"), None, "a completed step is not rewritten");
            let terminal = writes
                .steps
                .iter()
                .find(|s| s.id == w.translation.terminal.step)
                .unwrap();
            assert_eq!(terminal.completed_by, Some(dispatcher()));
            assert_eq!(terminal.completed_at, Some(now()));

            let skipped = writes
                .steps
                .iter()
                .find(|s| s.spec_slug.as_deref() == Some("approve"))
                .unwrap();
            let mut signed = skipped.clone();
            signed.status = StepStatus::Completed;
            signed.completed_by = Some(ActorId::human("emp-david"));
            assert!(crate::port::terminal_write_moves_frozen(skipped, &signed));
        }

        /// A basis that leaves the sign-off out cannot translate: core
        /// does not know which step signs, so every open step must have
        /// been observed (review of car 26642066).
        #[test]
        fn a_basis_without_the_sign_off_is_refused() {
            let mut w = world();
            let approve = w.steps[slug(&w.steps, "approve")].0.id;
            w.translation.basis.steps.retain(|e| e.id != approve);
            assert_eq!(
                decide_in(&w, None),
                Decision::Refused(Refusal::Unobserved(approve))
            );
        }

        #[test]
        fn the_committed_translation_replays_as_written_and_a_changed_one_refuses() {
            let w = world();
            let Decision::Translate(writes) = decide_in(&w, None) else {
                panic!("translates");
            };
            let mut after = w.steps.clone();
            for (step, version) in &mut after {
                if let Some(written) = writes.steps.iter().find(|s| s.id == step.id) {
                    *step = written.clone();
                    *version = StepVersion::new(50);
                }
            }
            let replay = |t: &Translation| {
                decide(
                    t,
                    Some(&writes.source),
                    &after,
                    Some(&w.translation.successor),
                    &dispatcher(),
                    now(),
                )
            };
            assert_eq!(replay(&w.translation), Decision::Replayed);
            let mut changed = w.translation.clone();
            changed
                .edges
                .insert("supersession_translation".into(), json!("other words"));
            assert_eq!(
                replay(&changed),
                Decision::Refused(Refusal::SuccessorTaken(w.translation.successor.id))
            );
            // Without the successor standing it is not the witness.
            assert_eq!(
                decide(
                    &w.translation,
                    Some(&writes.source),
                    &after,
                    None,
                    &dispatcher(),
                    now()
                ),
                Decision::Refused(Refusal::Changed)
            );
        }

        #[test]
        fn legacy_recovery_markers_preserve_recorded_translation_answers() {
            let w = world();
            let Decision::Translate(writes) = decide_in(&w, None) else {
                panic!("translates");
            };
            let mut after = w.steps.clone();
            for (step, version) in &mut after {
                if let Some(written) = writes.steps.iter().find(|s| s.id == step.id) {
                    *step = written.clone();
                    *version = StepVersion::new(50);
                }
            }
            for markers in [
                json!({"recovered_at": now().to_rfc3339(), "held_days": 7}),
                json!({"held_days": 7}),
            ] {
                let mut source = writes.source.clone();
                source
                    .metadata
                    .as_object_mut()
                    .unwrap()
                    .extend(markers.as_object().unwrap().clone());
                let answer = |translation: &Translation, standing: Option<&Job>| {
                    decide(
                        translation,
                        Some(&source),
                        &after,
                        standing,
                        &dispatcher(),
                        now(),
                    )
                };
                assert_eq!(
                    answer(&w.translation, Some(&w.translation.successor)),
                    Decision::Replayed
                );
                let mut changed = w.translation.clone();
                changed
                    .edges
                    .insert("supersession_translation".into(), json!("other words"));
                assert_eq!(
                    answer(&changed, Some(&w.translation.successor)),
                    Decision::Refused(Refusal::SuccessorTaken(w.translation.successor.id))
                );
                assert_eq!(
                    answer(&w.translation, None),
                    Decision::Refused(Refusal::Changed)
                );
            }
        }

        /// A packet already under the successor's id is never adopted:
        /// an unrelated packet, or the same id with another request.
        #[test]
        fn a_successor_id_already_taken_refuses() {
            let w = world();
            let mut other = w.translation.successor.clone();
            other.kind = "backlog-item".into();
            assert_eq!(
                decide_in(&w, Some(&other)),
                Decision::Refused(Refusal::SuccessorTaken(other.id))
            );
            assert_eq!(
                decide_in(&w, Some(&w.translation.successor)),
                Decision::Refused(Refusal::SuccessorTaken(w.translation.successor.id)),
                "an open source with the successor standing is not a replay"
            );
        }

        #[test]
        fn a_missing_or_other_source_refuses() {
            let w = world();
            let run = |source: Option<&Job>| {
                decide(&w.translation, source, &w.steps, None, &dispatcher(), now())
            };
            assert_eq!(run(None), Decision::Refused(Refusal::SourceMissing));
            let mut other = w.source.clone();
            other.id = JobId::new();
            assert_eq!(run(Some(&other)), Decision::Refused(Refusal::SourceMissing));
            let mut closed = w.source.clone();
            closed.status = JobStatus::Closed;
            assert_eq!(run(Some(&closed)), Decision::Refused(Refusal::Changed));
        }

        #[test]
        fn an_invalid_translation_is_refused_before_any_row_is_read() {
            let refused = |edit: &dyn Fn(&mut Translation)| {
                let mut w = world();
                edit(&mut w.translation);
                assert!(w.translation.validate().is_err());
                matches!(
                    decide(&w.translation, None, &[], None, &dispatcher(), now()),
                    Decision::Refused(Refusal::Invalid(_))
                )
            };
            assert!(world().translation.validate().is_ok());
            assert!(refused(&|t| t.edges.clear()));
            assert!(refused(&|t| {
                t.edges.insert("superseded_by".into(), Value::Null);
            }));
            assert!(refused(&|t| {
                t.edges.insert("outcome".into(), json!("superseded"));
            }));
            assert!(refused(&|t| {
                t.edges.insert("unguarded".into(), json!("x"));
            }));
            assert!(refused(&|t| {
                t.basis.metadata.get_mut("superseded_by").unwrap().present = true;
                t.basis.metadata.get_mut("superseded_by").unwrap().value = json!("x");
            }));
            assert!(refused(&|t| t.terminal.outcome = " ".into()));
            assert!(refused(&|t| t.terminal.step = StepId::new()));
            assert!(refused(&|t| t.successor.id = t.basis.source));
            assert!(refused(&|t| t.successor.status = JobStatus::Draft));
            assert!(refused(&|t| t.successor_steps[0].job_id = JobId::new()));
            assert!(refused(&|t| {
                let again = t.successor_steps[0].clone();
                t.successor_steps.push(again);
            }));
        }
    }
}
