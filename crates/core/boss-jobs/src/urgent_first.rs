//! URGENT FIRST, JUDGED WHERE THE PULL OFFERS WORK (design 9115467d,
//! backlog 68d70af5).
//!
//! `boss dispatch` refuses a STANDARD step while its caller holds ready
//! urgent work it could start instead (backlog 90bff1f3, the CLI's
//! `urgent_first` door). A station pull judged that door only AFTER its
//! native claim, so every refusal wrote a claim and a release, and the
//! next pull was offered the same standard head again: measured all
//! night on 2026-12-10/11 on 68d70af5, 6e6ab9ac and 096a4354, one alarm
//! triage per pull. The door could not move ahead of the claim from what
//! the pull holds (run 830048f0), and David chose option 4 on 9115467d
//! Q1: the station selector judges by the same urgent-first predicate,
//! so a seat holding startable urgent work is never offered standard
//! work.
//!
//! This module is that predicate's first shared half, PURE: the rank a
//! dispatch is judged at ([`rank`]), whether a rank guards first dispatch
//! ([`guarded`]), and which urgent steps only the door can judge
//! ([`defers_to_the_door`]). The CLI's door reads its rank and guard
//! through the first two, so the door that refuses and the pull that
//! offers cannot rank one packet two ways (CLAUDE.md 9a). The selector's
//! use of them is `station_claim::urgent_work_held`; the door stays as
//! the backstop for every fact the selector cannot read (the exits' row,
//! a decided review, the held-pile bound, a landed car).
//!
//! And it is the WIRE ANSWER of a pull left nothing by that judgement
//! ([`WithheldPull`]): `claim-next` writes it and `boss dispatch --next`
//! reads it through the one definition here.

use boss_core::job::{JobId, Priority, StepId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// PURE: the rank a dispatch of a packet is judged at (review e22dd1c6
/// F1). A packet's own priority — except a car, which is the better of
/// its own and its item's: every car is filed `standard`, so the review
/// a trust-boundary hold on an URGENT item waits for would read as
/// standard work. `item` is `None` for a packet that is not a car, or a
/// car whose item the reader does not hold; the caller decides what an
/// unread item means.
pub fn rank(own: Priority, item: Option<Priority>) -> Priority {
    match item {
        Some(item) if item.number() > own.number() => item,
        _ => own,
    }
}

/// Whether `priority` sits in a band that guards first dispatch — the
/// bands urgent-first drains before any other. An unreadable band is an
/// error, never a guess: a reader that treated it as unguarded would
/// select standard work on a rank it could not read.
pub fn guarded(priority: Priority) -> Result<bool, String> {
    boss_core::priority::band_of(priority)
        .map(|band| band.first_dispatch_guard)
        .map_err(|error| format!("priority {priority}: {error}"))
}

/// PURE: whether a ready urgent step carries a mark only the door can
/// judge, so the selector neither counts it nor passes it over. The
/// door's exits (backlog 3eb1d84d) yield past a `human_only` step, a step
/// waiting on a person, and a build a red gate returned — but only when
/// the live dispatcher rule row opens that exit, and the selector reads
/// no rule row. Counted here, such a step would hold every standard step
/// back from a seat the door would admit, and pull after pull the seat
/// would take nothing at all; so the selector leaves it to the door,
/// which judges it after the claim exactly as it did before this module.
pub fn defers_to_the_door(metadata: &Value) -> bool {
    let marked = |key: &str| {
        metadata
            .get(key)
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
    };
    crate::human_only::declared(metadata)
        || marked(crate::block::WAITING_ON)
        || marked(crate::station_queue::RETURNED_FOR_RED)
}

/// What urgent-first took out of one selection: how many candidates below
/// the urgent band, and the ready urgent step the puller holds that did
/// it — the first the population read reaches, never a list, so neither
/// the answer nor the receipt that carries it grows with the queue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Withheld {
    pub withheld: usize,
    pub job_id: JobId,
    pub step_id: StepId,
    /// What `boss dispatch --step` takes: the step's slug, or its id.
    pub step: String,
}

/// The `refused` value a [`WithheldPull`] answer carries on the wire.
pub const REFUSED: &str = "urgent-first";

/// A station whose every candidate was withheld for urgent work. NOT AN
/// EMPTY STATION (review 4467fdcf F1, backlog 68d70af5): answered 204, a
/// pull naming one station read an empty queue, and nothing on any record
/// named the urgent step that held its work back. An unnamed pull takes
/// this as ask-the-next-station; a named one reports it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WithheldPull {
    pub station: String,
    #[serde(flatten)]
    pub work: Withheld,
}

impl std::fmt::Display for WithheldPull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Withheld {
            withheld,
            job_id,
            step,
            ..
        } = &self.work;
        write!(
            f,
            "URGENT FIRST — {} is not an empty station: {withheld} step(s) below the urgent band \
             are held back there, because urgent work assigned to you is ready, `{step}` on \
             {job_id} (design 9115467d). Nothing was claimed and no run was filed. Start it:\n    \
             boss dispatch {job_id} --step {step}",
            self.station
        )
    }
}

impl std::error::Error for WithheldPull {}

impl WithheldPull {
    /// The answer to `request_id`. `detail` is the prose, so a reader that
    /// predates this shape and prints the body still names the work.
    pub fn answer(&self, request_id: uuid::Uuid) -> Value {
        serde_json::json!({
            "refused": REFUSED,
            "request_id": request_id,
            "station": self.station,
            "withheld": self.work.withheld,
            "job_id": self.work.job_id,
            "step_id": self.work.step_id,
            "step": self.work.step,
            "detail": self.to_string(),
        })
    }

    /// PURE: the answer `body` gives to this `request_id` at this
    /// `station`, or `None` when it is any other refusal.
    pub fn read(body: &str, request_id: uuid::Uuid, station: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(body).ok()?;
        (value["refused"] == REFUSED
            && value["request_id"] == request_id.to_string()
            && value["station"] == station)
            .then(|| serde_json::from_value(value).ok())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One definition writes the answer and reads it, and only for the
    /// request and station it answers.
    #[test]
    fn a_withheld_answer_reads_back_for_its_own_request_and_station_only() {
        let request = uuid::Uuid::new_v4();
        let pull = WithheldPull {
            station: "build".into(),
            work: Withheld {
                withheld: 3,
                job_id: JobId::new(),
                step_id: StepId::new(),
                step: "triage".into(),
            },
        };
        let body = pull.answer(request).to_string();
        assert_eq!(
            WithheldPull::read(&body, request, "build"),
            Some(pull.clone())
        );
        assert_eq!(WithheldPull::read(&body, request, "gates"), None);
        assert_eq!(
            WithheldPull::read(&body, uuid::Uuid::new_v4(), "build"),
            None
        );
        for other in [
            "station selection refused: urgent-first",
            "{}",
            "",
            &json!({"refused": REFUSED, "request_id": request, "station": "build"}).to_string(),
        ] {
            assert_eq!(WithheldPull::read(other, request, "build"), None, "{other}");
        }
        let detail = pull.answer(request)["detail"].to_string();
        assert!(detail.contains(&format!("boss dispatch {} --step triage", pull.work.job_id)));
    }

    #[test]
    fn a_car_ranks_at_the_better_of_its_own_and_its_items_priority() {
        assert_eq!(
            rank(Priority::Standard, Some(Priority::Urgent)),
            Priority::Urgent
        );
        assert_eq!(
            rank(Priority::Urgent, Some(Priority::Standard)),
            Priority::Urgent
        );
        assert_eq!(rank(Priority::Standard, None), Priority::Standard);
    }

    #[test]
    fn urgent_guards_first_dispatch_and_standard_does_not() {
        assert_eq!(guarded(Priority::Urgent), Ok(true));
        assert_eq!(guarded(Priority::Standard), Ok(false));
    }

    #[test]
    fn the_exit_marks_defer_to_the_door_and_their_absence_does_not() {
        assert!(defers_to_the_door(&json!({"human_only": true})));
        assert!(defers_to_the_door(&json!({"waiting_on": {"on": "person"}})));
        assert!(defers_to_the_door(
            &json!({"returned_for_red": {"gate": "x"}})
        ));
        for unmarked in [
            json!({}),
            json!({"human_only": false}),
            json!({"waiting_on": ""}),
            json!({"waiting_on": null, "returned_for_red": null}),
        ] {
            assert!(!defers_to_the_door(&unmarked), "{unmarked}");
        }
    }
}
