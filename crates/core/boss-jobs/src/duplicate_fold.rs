//! A RETURNED DUPLICATE IS EVIDENCE ON THE PACKET IT MATCHES (design
//! 187ab077 D4 duty 2, backlog 631e65d8).
//!
//! A station's admission protocol asks whether an open packet already
//! says what the arriving one says. Its duty recorded the answer on the
//! arriving packet's frame and acted on none, so the packet that stays
//! never learned of the other. A protocol that declares [`DECLARES`] has
//! the duty name its match in [`DUPLICATE_OF`], and the frame's return
//! writes who was folded onto that match, in the transaction that records
//! the pop.
//!
//! THE PINNED ROW DECIDES. A frame whose protocol declares nothing is
//! judged and returned as before, whatever its steps hold.
//!
//! THE LIST IS BOUNDED AND SAYS SO. The match holds the [`KEPT`] newest
//! and the total, so a packet everything repeats stays writable. Nothing
//! is lost past the bound: the duplicate's own completed duty and its
//! frame's events name the match.
//!
//! Everything here is pure; the status door and the frame's return do
//! the I/O.

use boss_core::job::{Job, JobId, JobStatus, Step, StepStatus};
use serde_json::{Map, Value, json};

use crate::registry::WorkflowSpec;
use crate::station_frames::StationFrame;

/// The admission protocol's `metadata` key that opts it in: `true`.
pub(crate) const DECLARES: &str = "fold_duplicates";

/// The default protocol's second duty, by its step's title.
pub(crate) const DUTY: &str = "find-duplicate";

/// The full id of the open packet a duplicate matches, on the duty.
pub(crate) const DUPLICATE_OF: &str = "duplicate_of";

/// The packets folded into this one, on its metadata: `{total, newest}`.
/// Its one writer is a frame's return.
pub const FOLDED_KEY: &str = "folded_duplicates";

/// What the metadata door answers a patch that carries [`FOLDED_KEY`].
pub const PATCH_REFUSAL: &str = "`folded_duplicates` is a reserved list: it is written only \
     when a station returns a packet as a duplicate of this one, in the same write as that \
     return. A metadata patch could rewrite or erase it";

/// What the create door answers a packet filed with [`FOLDED_KEY`]. A
/// value no return wrote would refuse every return onto the packet, and
/// neither metadata door could take it off again.
pub const CREATE_REFUSAL: &str = "a packet is admitted with no `folded_duplicates`: it is \
     written only when a station returns a packet as a duplicate of this one";

/// How many folded packets a match lists.
const KEPT: usize = 50;

/// How much of a folded packet's title its entry quotes. The packet the
/// entry names holds the whole of it.
const TITLE_CHARS: usize = 200;

/// Whether `spec` folds duplicates, or why its declaration cannot be read.
pub(crate) fn declared(spec: &WorkflowSpec) -> Result<bool, String> {
    let Some(value) = spec.metadata.get(DECLARES) else {
        return Ok(false);
    };
    if value != &Value::Bool(true) {
        return Err(format!(
            "metadata.{DECLARES} is `true` or absent, not {value}"
        ));
    }
    if !spec
        .steps
        .iter()
        .any(|step| step.title == DUTY && step.terminal.is_none())
    {
        return Err(format!(
            "metadata.{DECLARES} needs a nonterminal `{DUTY}` step to name the match"
        ));
    }
    Ok(true)
}

/// The packet the finished duty says its own is a duplicate of; `None`
/// when it found none.
pub(crate) fn matched(step: &Step) -> Result<Option<JobId>, String> {
    if step.status != StepStatus::Completed {
        return Err(format!("`{DUTY}` is completed with its finding, not left"));
    }
    let named = step.metadata.get(DUPLICATE_OF);
    if step.metadata["disposition"] != "duplicate" {
        return match named {
            None => Ok(None),
            Some(_) => Err(format!("`{DUPLICATE_OF}` is for disposition `duplicate`")),
        };
    }
    named
        .and_then(Value::as_str)
        .and_then(|id| id.parse().ok())
        .map(JobId::from_uuid)
        .filter(|id| *id != step.job_id)
        .map(Some)
        .ok_or_else(|| {
            format!("a duplicate names the other packet it matches in `{DUPLICATE_OF}`, by full id")
        })
}

/// Whether `job` may be recorded a duplicate of `original`, as each
/// stands when the duty is completed.
pub(crate) fn takes(original: Option<&Job>, job: &Job) -> Result<(), String> {
    match original {
        Some(original)
            if original.status == JobStatus::Open && original.partition == job.partition =>
        {
            // Only the admission instants establish which packet came first.
            match (original.opened_at, job.opened_at) {
                (Some(original_at), Some(job_at)) if original_at > job_at => Err(format!(
                    "`{DUPLICATE_OF}` names a packet admitted later. The older packet stays, \
                     so record this packet `unique` without `{DUPLICATE_OF}` \
                     and name {newer} in `evidence`",
                    newer = original.id,
                )),
                _ => Ok(()),
            }
        }
        _ => Err(format!(
            "`{DUPLICATE_OF}` must name an open packet of this packet's partition"
        )),
    }
}

/// The packet these steps, all of one packet, last found it to be a
/// duplicate of. An earlier visit's finding is superseded by a later one.
pub(crate) fn last_match(steps: &[Step]) -> Option<JobId> {
    steps
        .iter()
        .filter(|step| {
            step.spec_slug.as_deref() == Some(DUTY) && step.status == StepStatus::Completed
        })
        .max_by_key(|step| (step.completed_at, step.sort_order))
        .and_then(|step| matched(step).ok().flatten())
}

/// Why a packet may not name `original` when `original` was found, itself
/// or through others, to be a duplicate of that packet: with every one of
/// them returned, none would keep the work.
pub(crate) fn circular(original: JobId) -> String {
    format!(
        "`{DUPLICATE_OF}` names {original}, which was already found a duplicate of this one, \
         directly or through others: one of them stays, so record this packet `unique` \
         without `{DUPLICATE_OF}`"
    )
}

/// The metadata patch that records `job`, returned through `frame`, on
/// the packet its duty `step` matched. A stored value this module did not
/// write is refused, never written over.
pub(crate) fn folded_onto(
    original: &Value,
    job: &Job,
    frame: &StationFrame,
    step: &Step,
) -> Result<Map<String, Value>, String> {
    let (total, mut newest) = match original.get(FOLDED_KEY) {
        None | Some(Value::Null) => (0, Vec::new()),
        Some(held) => held["total"]
            .as_u64()
            .zip(held["newest"].as_array().cloned())
            .ok_or_else(|| format!("metadata.{FOLDED_KEY} holds {held}, which no return wrote"))?,
    };
    newest.push(json!({
        "job_id": job.id,
        "title": job.title.chars().take(TITLE_CHARS).collect::<String>(),
        "station": frame.admitted.station,
        "frame_id": frame.id,
        "step_id": step.id,
        "decided_by": step.completed_by,
        "decided_at": step.completed_at,
    }));
    let dropped = newest.len().saturating_sub(KEPT);
    newest.drain(..dropped);
    let mut patch = Map::new();
    patch.insert(
        FOLDED_KEY.into(),
        json!({ "total": total.saturating_add(1), "newest": newest }),
    );
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::StepSpec;
    use crate::station_frames::FramePushed;
    use boss_core::job::{Priority, Subject};
    use std::collections::BTreeMap;

    fn packet() -> (Job, StationFrame, Step) {
        let day = chrono::DateTime::UNIX_EPOCH.date_naive();
        let subject = Subject::new("custom", "a-packet");
        let title = "é".repeat(300);
        let job = Job::new("item", subject, title, "emp-test", Priority::Standard, day);
        let mut step = Step::new(job.id, "task", "Look", 0);
        step.status = StepStatus::Completed;
        let admitted = FramePushed {
            job_id: job.id,
            station: "intake-id".into(),
            workflow_kind: "intake".into(),
            workflow_version: 1,
            step_ids: vec![step.id],
            packet: BTreeMap::new(),
        };
        let frame = StationFrame {
            id: uuid::Uuid::new_v4(),
            pushed_at: chrono::DateTime::UNIX_EPOCH,
            admitted,
            returned: None,
            last_return: None,
        };
        (job, frame, step)
    }

    #[test]
    fn a_match_lists_the_newest_folds_and_counts_them_all() {
        let mut held = json!({ "area": "jobs" });
        let mut last = Value::Null;
        for _ in 0..KEPT + 3 {
            let (job, frame, step) = packet();
            let patch = folded_onto(&held, &job, &frame, &step).unwrap();
            assert_eq!(patch.keys().collect::<Vec<_>>(), [FOLDED_KEY]);
            held[FOLDED_KEY] = patch[FOLDED_KEY].clone();
            last = json!(job.id);
        }
        let folded = &held[FOLDED_KEY];
        assert_eq!(folded["total"], KEPT + 3);
        let newest = folded["newest"].as_array().unwrap();
        assert_eq!(newest.len(), KEPT);
        assert_eq!(newest[KEPT - 1]["job_id"], last);
        assert_eq!(newest[0]["title"], "é".repeat(TITLE_CHARS));
        // The reserve past the packet budget is a quarter of the bound.
        assert!(folded.to_string().len() < crate::packet_budget::BOUND / 16);
    }

    #[test]
    fn a_duplicate_cannot_name_a_packet_admitted_later() {
        let (mut older, _, _) = packet();
        let (mut newer, _, _) = packet();
        older.status = JobStatus::Open;
        newer.status = JobStatus::Open;
        let earlier = chrono::DateTime::UNIX_EPOCH;
        older.opened_at = Some(earlier);
        newer.opened_at = Some(earlier + chrono::Duration::minutes(1));

        assert_eq!(takes(Some(&older), &newer), Ok(()));
        let error = takes(Some(&newer), &older).unwrap_err();
        assert!(error.contains("admitted later"), "{error}");

        // Day-level records and equal instants cannot distinguish which came first.
        newer.opened_at = older.opened_at;
        assert_eq!(takes(Some(&newer), &older), Ok(()));
        newer.opened_at = None;
        assert_eq!(takes(Some(&newer), &older), Ok(()));
        assert_eq!(takes(Some(&older), &newer), Ok(()));
    }

    #[test]
    fn the_latest_finding_says_what_a_packet_duplicates() {
        let (_, _, mut first) = packet();
        first.spec_slug = Some(DUTY.into());
        first.completed_at = Some(chrono::DateTime::UNIX_EPOCH);
        let named = JobId::new();
        first.metadata = json!({ "disposition": "duplicate", DUPLICATE_OF: named });
        assert_eq!(last_match(&[]), None);
        assert_eq!(last_match(std::slice::from_ref(&first)), Some(named));

        let mut later = first.clone();
        later.completed_at = first.completed_at.map(|at| at + chrono::Duration::hours(1));
        later.metadata = json!({ "disposition": "unique" });
        assert_eq!(last_match(&[later.clone(), first.clone()]), None);
        // A duty still open has found nothing yet.
        later.status = StepStatus::Ready;
        assert_eq!(last_match(&[later, first]), Some(named));
    }

    #[test]
    fn a_list_no_return_wrote_is_refused() {
        let (job, frame, step) = packet();
        for held in [json!([]), json!({"total": 1}), json!({"newest": []})] {
            let stored = json!({ FOLDED_KEY: held });
            assert!(folded_onto(&stored, &job, &frame, &step).is_err());
        }
    }

    #[test]
    fn only_true_beside_the_duty_opts_a_protocol_in() {
        let duty = StepSpec {
            title: DUTY.into(),
            kind: "task".into(),
            ..StepSpec::default()
        };
        let mut spec = WorkflowSpec::platform_seed("intake", "Intake", "t", vec![], vec![duty]);
        assert_eq!(declared(&spec), Ok(false));
        spec.metadata = json!({ DECLARES: true });
        assert_eq!(declared(&spec), Ok(true));
        for unread in [json!(false), json!("true"), Value::Null] {
            spec.metadata = json!({ DECLARES: unread });
            assert!(declared(&spec).is_err());
        }
        spec.metadata = json!({ DECLARES: true });
        spec.steps[0].title = "find-twin".into();
        assert!(declared(&spec).is_err());
    }
}
