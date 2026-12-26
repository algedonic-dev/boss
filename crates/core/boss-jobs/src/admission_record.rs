//! A STATION'S ADMISSION DUTY ANSWERED FROM THE PACKET'S OWN RECORD
//! (backlog 4d416279, slice (b1); precedent: the intake's reason, design
//! 79a93644 and [`crate::station_returns::INTAKE_RETURN`]).
//!
//! Every station's admission protocol opens with the default's five duties
//! (187ab077 D1), each a judge's run. A change that goes from gates to
//! development to the dock would buy the same answers at every station. A
//! duty whose row declares [`ON_RECORD`] is answered instead with what a
//! judge recorded for that duty on an earlier frame of the same packet.
//!
//! THE ROW SAYS WHAT MAY BE CARRIED, never this code: whose answer serves
//! (`judged_at`), which words pass (`passes`), and what of the packet the
//! answer depends on (`while_same`). A row that declares nothing is judged
//! at every visit, as before.
//!
//! THE EVIDENCE IS THE FRAME HISTORY. The answer is read from a completed
//! step of a frame the log records, and a completed step takes no write.
//! What the packet was when it was judged is read from the same frame's
//! push event, which only the admission writes. Nothing is read from the
//! packet's metadata that says a duty was judged.
//!
//! WHATEVER IS NOT SHOWN STAYS OPEN FOR A JUDGE: no earlier answer, one
//! that did not pass, one a machine gave, one corrected since, or a packet
//! that changed. Only the newest answer counts, so a later refusal is
//! never passed over for an older pass.

use std::collections::BTreeMap;

use boss_core::actor::{ActorId, ExecutorKind};
use boss_core::job::{Job, Step, StepStatus, canonical_json_bytes};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::registry::{StepSpec, WorkflowSpec};
use crate::station_frames::StationFrame;

/// The key on a duty's row, in its `metadata_defaults`, that lets the
/// record answer it: `{judged_at, passes, while_same}`. On the step so
/// answered the same key holds the origin:
/// `{station, frame_id, step_id, decided_by, decided_at}`.
pub const ON_RECORD: &str = "answered_on_record";

/// The field every duty of the default admission protocol decides in.
const DISPOSITION: &str = "disposition";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OnRecord {
    judged_at: JudgedAt,
    /// The words that let a packet on. Any other is for a judge.
    passes: Vec<String>,
    /// JSON pointers into the packet, such as `/title` and
    /// `/metadata/branch`. The answer stands while each reads as it did
    /// when the judging frame was admitted.
    while_same: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum JudgedAt {
    /// The question is the same wherever it is asked.
    AnyStation,
    /// The question is about the station: only its own answer serves.
    ThisStation,
}

/// What `row` declares, and why a malformed declaration is refused when the
/// protocol is published ([`crate::workflow_lint`]).
pub(crate) fn declared(row: &StepSpec) -> Result<Option<OnRecord>, String> {
    let Some(value) = row.metadata_defaults.get(ON_RECORD) else {
        return Ok(None);
    };
    let read: OnRecord = serde_json::from_value(value.clone())
        .map_err(|why| format!("invalid {ON_RECORD}: {why}"))?;
    let words: Vec<&str> = row
        .fields
        .iter()
        .find(|field| field.name == DISPOSITION && field.required)
        .map(|field| field.field_type.split('|').collect())
        .ok_or_else(|| format!("{ON_RECORD} needs a required `{DISPOSITION}` field to read"))?;
    if read.passes.is_empty() || !read.passes.iter().all(|w| words.contains(&w.as_str())) {
        return Err(format!(
            "{ON_RECORD}.passes must name words of `{DISPOSITION}` ({})",
            words.join("|")
        ));
    }
    if read.while_same.is_empty() || !read.while_same.iter().all(|p| p.starts_with('/')) {
        return Err(format!(
            "{ON_RECORD}.while_same must name what of the packet the answer depends on, \
             each a JSON pointer such as `/title` or `/metadata/branch`"
        ));
    }
    Ok(Some(read))
}

/// A malformed row that reached a frame all the same declares nothing: its
/// duty is judged.
fn read(row: &StepSpec) -> Option<OnRecord> {
    declared(row).ok().flatten()
}

/// Whether any duty of `spec` may be answered from the record.
pub(crate) fn declares(spec: &WorkflowSpec) -> bool {
    spec.steps.iter().any(|row| read(row).is_some())
}

/// What the frame's push event keeps of the packet: a digest of each value
/// the protocol's duties say their answers depend on, taken when the
/// station admitted it. Earlier than the judgement, so a packet edited
/// while it was being judged reads as changed. Digests, because a value may
/// be a whole description and the event is kept for good.
pub(crate) fn as_admitted(spec: &WorkflowSpec, job: &Job) -> BTreeMap<String, String> {
    let packet = json!(job);
    spec.steps
        .iter()
        .filter_map(read)
        .flat_map(|declared| declared.while_same)
        .filter_map(|pointer| Some((digest(&packet, &pointer)?, pointer)))
        .map(|(digest, pointer)| (pointer, digest))
        .collect()
}

/// `None` when the pointer names no place in a packet, which then matches
/// nothing. A metadata key the packet does not hold is a fact about it, and
/// one that appears later is a change.
fn digest(packet: &Value, pointer: &str) -> Option<String> {
    let (parent, _) = pointer.rsplit_once('/')?;
    let value = match packet.pointer(pointer) {
        Some(value) => value,
        None if parent.is_empty() || !packet.pointer(parent)?.is_object() => return None,
        None => &Value::Null,
    };
    Some(hex::encode(Sha256::digest(canonical_json_bytes(value))))
}

fn said(step: &Step) -> Option<&str> {
    step.metadata.get(DISPOSITION).and_then(Value::as_str)
}

/// The jobs service itself: no judge, and never the caller whose write
/// happened to open the duty.
pub(crate) fn machine() -> ActorId {
    ActorId::automation("jobs")
}

/// An answer this module wrote. It is no judgement, so the search passes
/// over it to the one it was copied from.
fn is_copy(step: &Step) -> bool {
    step.completed_by.as_ref() == Some(&machine())
        && step
            .metadata
            .pointer(&format!("/{ON_RECORD}/step_id"))
            .is_some()
}

fn rows<'a>(frame: &'a StationFrame, steps: &'a [Step]) -> impl Iterator<Item = &'a Step> {
    frame
        .admitted
        .step_ids
        .iter()
        .filter_map(|id| steps.iter().find(|step| step.id == *id))
}

/// PURE: the first open duty of `frame` the record answers, as its index in
/// `steps` and the metadata it is completed with. `None` when none is, which
/// is what a second call reads.
///
/// `frames` is the packet's whole frame history in admission order, of
/// which only what comes before `frame` can answer it, and `spec` the
/// version `frame` is pinned to.
pub(crate) fn answer(
    job: &Job,
    frames: &[StationFrame],
    frame: &StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Option<(usize, Map<String, Value>)> {
    let packet = json!(job);
    let before = &frames[..frames.iter().position(|other| other.id == frame.id)?];
    frame
        .admitted
        .step_ids
        .iter()
        .zip(&spec.steps)
        .find_map(|(id, row)| {
            let declared = read(row)?;
            let at = steps.iter().position(|step| step.id == *id)?;
            let duty = &steps[at];
            // A step someone has begun or holds, or whose completion takes
            // a person, a sign-off or a passkey, is theirs.
            if duty.status != StepStatus::Ready
                || said(duty).is_some()
                || crate::stranded::marked(&duty.metadata, "hold").is_some()
                || crate::human_only::declared(&duty.metadata)
                || !duty.sign_offs_required.is_empty()
                || duty.assurance_required.is_some()
            {
                return None;
            }
            let (judged_in, judged) = before
                .iter()
                .rev()
                .filter(|earlier| {
                    declared.judged_at == JudgedAt::AnyStation
                        || earlier.admitted.station == frame.admitted.station
                })
                .find_map(|earlier| {
                    rows(earlier, steps)
                        .find(|step| {
                            step.spec_slug == duty.spec_slug
                                && step.status == StepStatus::Completed
                                && !is_copy(step)
                        })
                        .map(|step| (earlier, step))
                })?;
            let judge = judged.completed_by.as_ref()?;
            let stands = judge.executor_kind() != ExecutorKind::Automaton
                && judged.kind == duty.kind
                && judged.fields == duty.fields
                && said(judged).is_some_and(|word| declared.passes.iter().any(|p| p == word))
                && crate::corrections::for_step(&job.metadata, &judged.id.to_string()).is_empty()
                && declared.while_same.iter().all(|pointer| {
                    let now = digest(&packet, pointer);
                    now.is_some() && now.as_ref() == judged_in.admitted.packet.get(pointer)
                })
                && agrees_so_far(frame, judged_in, steps);
            if !stands {
                return None;
            }
            let mut answer: Map<String, Value> = duty
                .fields
                .iter()
                .filter_map(|field| {
                    Some((
                        field.name.clone(),
                        judged.metadata.get(&field.name)?.clone(),
                    ))
                })
                .collect();
            crate::step_registry::StepRegistry::validate_authored_fields(
                &duty.fields,
                &Value::Object(answer.clone()),
            )
            .ok()?;
            answer.insert(
                ON_RECORD.into(),
                json!({
                    "station": judged_in.admitted.station,
                    "frame_id": judged_in.id,
                    "step_id": judged.id,
                    "decided_by": judge,
                    "decided_at": judged.completed_at,
                }),
            );
            Some((at, answer))
        })
}

/// Every duty `frame` has answered so far reads as it did on the frame the
/// answer comes from. The last duty records what the ones before it came
/// to, so an `admit` is not carried over a duty that now stops the packet.
fn agrees_so_far(frame: &StationFrame, judged_in: &StationFrame, steps: &[Step]) -> bool {
    rows(frame, steps)
        .filter(|step| step.status == StepStatus::Completed && said(step).is_some())
        .all(|step| {
            rows(judged_in, steps)
                .any(|then| then.spec_slug == step.spec_slug && said(then) == said(step))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Priority, StepField, Subject};
    use chrono::DateTime;
    use uuid::Uuid;

    use crate::station_frames::FramePushed;

    /// A packet judged at station `a` and now at station `b`, whose first
    /// duty is judged and whose second is open.
    struct Case {
        job: Job,
        frames: Vec<StationFrame>,
        spec: WorkflowSpec,
        steps: Vec<Step>,
    }

    const JUDGED: usize = 1;
    const OPEN: usize = 3;

    fn duty(title: &str, words: &str, judged_at: &str, passes: &str) -> StepSpec {
        StepSpec {
            title: title.into(),
            kind: "task".into(),
            ready_when: "true".into(),
            fields: vec![
                StepField {
                    required: true,
                    ..StepField::new(DISPOSITION, words)
                },
                StepField {
                    required: true,
                    ..StepField::new("evidence", "string")
                },
            ],
            metadata_defaults: json!({ON_RECORD: {
                "judged_at": judged_at,
                "passes": [passes],
                "while_same": ["/title", "/metadata/branch"],
            }}),
            ..Default::default()
        }
    }

    impl Case {
        fn new() -> Self {
            let mut job = Job::new(
                "ship-a-change",
                Subject::new("custom", "a-change"),
                "A change",
                "owner",
                Priority::Standard,
                DateTime::UNIX_EPOCH.date_naive(),
            );
            job.metadata = json!({"branch": "feat/a"});
            let spec = WorkflowSpec::platform_seed(
                "admit",
                "Admit",
                "test",
                vec!["custom".into()],
                vec![
                    duty("belongs-here", "here|not-here", "this-station", "here"),
                    duty(
                        "find-duplicate",
                        "unique|duplicate",
                        "any-station",
                        "unique",
                    ),
                ],
            );
            let mut case = Self {
                job,
                frames: Vec::new(),
                spec,
                steps: Vec::new(),
            };
            case.admit("a");
            case.judge(0, "here");
            case.judge(JUDGED, "unique");
            case.admit("b");
            case.judge(2, "here");
            case
        }

        fn admit(&mut self, station: &str) {
            let ids = self
                .spec
                .steps
                .iter()
                .map(|row| {
                    let order = i32::try_from(self.steps.len()).unwrap();
                    let mut step = Step::new(self.job.id, &row.kind, &row.title, order);
                    step.spec_slug = Some(row.title.clone());
                    step.fields = row.fields.clone();
                    step.metadata = row.metadata_defaults.clone();
                    step.status = StepStatus::Ready;
                    self.steps.push(step);
                    self.steps[self.steps.len() - 1].id
                })
                .collect();
            self.frames.push(StationFrame {
                id: Uuid::new_v4(),
                pushed_at: DateTime::UNIX_EPOCH,
                admitted: FramePushed {
                    job_id: self.job.id,
                    station: station.into(),
                    workflow_kind: self.spec.kind.clone(),
                    workflow_version: 1,
                    step_ids: ids,
                    packet: as_admitted(&self.spec, &self.job),
                },
                returned: None,
                last_return: None,
            });
        }

        fn judge(&mut self, at: usize, word: &str) {
            let step = &mut self.steps[at];
            step.status = StepStatus::Completed;
            step.completed_by = Some("agent-claude".parse().unwrap());
            step.completed_at = Some(DateTime::UNIX_EPOCH);
            step.metadata[DISPOSITION] = json!(word);
            step.metadata["evidence"] = json!(format!("step {at} read it"));
        }

        fn answer(&self) -> Option<(usize, Map<String, Value>)> {
            let frame = self.frames.last().unwrap();
            answer(&self.job, &self.frames, frame, &self.spec, &self.steps)
        }

        /// Complete the open duty the way the jobs service does.
        fn carry(&mut self) {
            let (at, answer) = self.answer().expect("the record answers it");
            let step = &mut self.steps[at];
            step.metadata.as_object_mut().unwrap().extend(answer);
            step.status = StepStatus::Completed;
            step.completed_by = Some(machine());
        }
    }

    #[test]
    fn an_open_duty_is_answered_with_what_a_judge_recorded_and_names_it() {
        let case = Case::new();
        let (at, answer) = case.answer().expect("the record answers it");
        assert_eq!(at, OPEN);
        assert_eq!(
            Value::Object(answer),
            json!({
                "disposition": "unique",
                "evidence": "step 1 read it",
                "answered_on_record": {
                    "station": "a",
                    "frame_id": case.frames[0].id,
                    "step_id": case.steps[JUDGED].id,
                    "decided_by": "agent-claude",
                    "decided_at": "1970-01-01T00:00:00Z",
                },
            })
        );
    }

    /// SILENCE IS NEVER A PASS: each of these leaves the duty for a judge.
    #[test]
    fn whatever_the_record_does_not_show_stays_open() {
        type Break = fn(&mut Case);
        let breaks: &[(&str, Break)] = &[
            ("no duty declares a copy", |c| {
                c.spec.steps[1].metadata_defaults = json!({});
            }),
            ("nobody judged it", |c| {
                c.steps[JUDGED].status = StepStatus::Skipped;
            }),
            ("the judge is not recorded", |c| {
                c.steps[JUDGED].completed_by = None;
            }),
            ("a machine answered it", |c| {
                c.steps[JUDGED].completed_by = Some(ActorId::automation("rule:a-rule"));
            }),
            ("the answer did not pass", |c| c.judge(JUDGED, "duplicate")),
            ("it records no answer", |c| {
                c.steps[JUDGED].metadata = json!({"evidence": "words alone"});
            }),
            ("it records no evidence", |c| {
                c.steps[JUDGED].metadata = json!({"disposition": "unique"});
            }),
            ("it was corrected since", |c| {
                let step = c.steps[JUDGED].id;
                c.job.metadata["corrections"] = json!([{"step": step, "field": "evidence"}]);
            }),
            ("the question has other fields", |c| {
                c.steps[JUDGED].fields.truncate(1);
            }),
            ("the step is of another kind", |c| {
                c.steps[JUDGED].kind = "sign-off".into();
            }),
            ("the scope moved", |c| {
                c.job.metadata["branch"] = json!("feat/another");
            }),
            ("the title moved", |c| c.job.title = "Another change".into()),
            ("the judging frame kept no reading", |c| {
                c.frames[0].admitted.packet.clear();
            }),
            ("the pointer names no place", |c| {
                let row = &mut c.spec.steps[1].metadata_defaults[ON_RECORD];
                row["while_same"] = json!(["/titel"]);
                c.frames[0].admitted.packet = as_admitted(&c.spec, &c.job);
            }),
            ("an earlier duty now says otherwise", |c| {
                c.judge(2, "not-here");
            }),
            ("only the station itself can say", |c| {
                c.spec.steps[1].metadata_defaults[ON_RECORD]["judged_at"] = json!("this-station");
            }),
            ("a judge has it", |c| {
                c.steps[OPEN].status = StepStatus::Active
            }),
            ("a judge wrote on it", |c| {
                c.steps[OPEN].metadata[DISPOSITION] = json!("duplicate");
            }),
            ("it is held", |c| {
                c.steps[OPEN].metadata["hold"] = json!("wait")
            }),
            ("it is a person's", |c| {
                c.steps[OPEN].metadata["human_only"] = json!(true);
            }),
            ("it takes a sign-off", |c| {
                c.steps[OPEN].sign_offs_required = vec!["ceo".into()];
            }),
            ("it takes a passkey", |c| {
                c.steps[OPEN].assurance_required = Some(boss_core::job::Assurance::Presence);
            }),
        ];
        let answered: Vec<_> = breaks
            .iter()
            .filter(|(_, break_it)| {
                let mut case = Case::new();
                assert!(case.answer().is_some(), "the control is answered");
                break_it(&mut case);
                case.answer().is_some()
            })
            .map(|(why, _)| why)
            .collect();
        assert_eq!(answered, Vec::<&&str>::new());
    }

    /// A key of the packet that says a duty was judged is read by nothing.
    #[test]
    fn the_packets_own_words_are_not_a_judgement() {
        let mut case = Case::new();
        case.frames.remove(0);
        case.steps.drain(..2);
        case.job.metadata["answered_on_record"] = json!({"find-duplicate": "unique"});
        case.job.metadata["find-duplicate"] = json!({"disposition": "unique", "evidence": "x"});
        assert_eq!(case.answer(), None);
    }

    /// A copy is passed over for the judgement it was made from, and a
    /// newer judgement is never passed over for an older one.
    #[test]
    fn the_newest_judgement_answers_and_a_copy_is_none() {
        let mut case = Case::new();
        case.carry();
        case.admit("c");
        case.judge(4, "here");
        let origin = |case: &Case| {
            let (_, answer) = case.answer()?;
            Some(answer[ON_RECORD]["step_id"].clone())
        };
        assert_eq!(origin(&case), Some(json!(case.steps[JUDGED].id)));
        // The jobs service's word with no origin beside it is no copy and
        // no judgement either.
        let mut bare = case.steps[OPEN].clone();
        bare.metadata[ON_RECORD] = json!({"station": "a"});
        std::mem::swap(&mut case.steps[OPEN], &mut bare);
        assert_eq!(origin(&case), None);
        std::mem::swap(&mut case.steps[OPEN], &mut bare);

        case.judge(OPEN, "duplicate");
        assert_eq!(origin(&case), None, "the newer answer stopped it");
        case.judge(OPEN, "unique");
        assert_eq!(origin(&case), Some(json!(case.steps[OPEN].id)));
    }

    /// AN ANSWER COMES FROM BEFORE, NEVER FROM WITHIN. A frame admitted
    /// later is a child of this one or follows it, and its judge was asked
    /// about a packet this duty had not let on yet.
    #[test]
    fn a_later_admitted_frame_does_not_answer_an_earlier_frame() {
        let mut case = Case::new();
        case.steps[JUDGED].status = StepStatus::Ready;
        case.steps[JUDGED].completed_by = None;
        case.steps[JUDGED].metadata = case.spec.steps[1].metadata_defaults.clone();
        case.judge(OPEN, "unique");
        let parent = &case.frames[0];
        assert_eq!(
            answer(&case.job, &case.frames, parent, &case.spec, &case.steps),
            None
        );
        // The same judgement does answer a frame admitted after it.
        case.admit("c");
        case.judge(4, "here");
        let (at, answer) = case.answer().expect("the record answers it");
        assert_eq!(at, 5);
        assert_eq!(answer[ON_RECORD]["step_id"], json!(case.steps[OPEN].id));
    }

    /// The push keeps a fixed-length digest of each value named, whatever
    /// its size, and nothing for a protocol that names none.
    #[test]
    fn a_frame_keeps_a_digest_of_what_its_duties_depend_on() {
        let case = Case::new();
        let mut job = case.job.clone();
        let kept = as_admitted(&case.spec, &job);
        assert_eq!(
            kept.keys().collect::<Vec<_>>(),
            ["/metadata/branch", "/title"]
        );
        job.title = "x".repeat(100_000);
        job.metadata = json!({});
        let later = as_admitted(&case.spec, &job);
        assert!(later.values().all(|digest| digest.len() == 64));
        assert!(
            later
                .iter()
                .all(|(pointer, digest)| kept[pointer] != *digest)
        );

        let mut silent = case.spec.clone();
        for row in &mut silent.steps {
            row.metadata_defaults = json!({});
        }
        assert!(as_admitted(&silent, &job).is_empty());
        let mut pushed = case.frames[0].admitted.clone();
        pushed.packet.clear();
        assert!(
            json!(pushed).get("packet").is_none(),
            "an undeclared frame's event is as it was"
        );
    }

    /// A declaration that could never answer, or would answer on nothing,
    /// is refused where the protocol is published.
    #[test]
    fn a_malformed_declaration_is_refused_at_publication() {
        let good = json!({
            "judged_at": "any-station", "passes": ["unique"], "while_same": ["/title"],
        });
        let lint = |declaration: &Value| {
            let mut spec = Case::new().spec;
            spec.steps[1].metadata_defaults = json!({ON_RECORD: declaration});
            crate::workflow_lint::validate_workflow(
                &spec,
                &crate::step_registry::StepRegistry::v1(),
            )
            .into_iter()
            .filter(|error| error.reason.contains(ON_RECORD))
            .count()
        };
        assert_eq!(lint(&good), 0);
        for (key, value) in [
            ("judged_at", json!("somewhere")),
            ("passes", json!([])),
            ("passes", json!(["uniqe"])),
            ("while_same", json!([])),
            ("while_same", json!(["title"])),
            ("also", json!(true)),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert_eq!(lint(&bad), 1, "{bad}");
        }
    }
}
