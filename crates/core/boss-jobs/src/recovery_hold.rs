//! The recorded recovery window is data, not the word RECOVERED in prose.
//!
//! A held alarm may be healthy again while its relapse window still runs
//! (85940e9c). These keys and this time calculation are shared by its
//! machine and by readers refusing an early manual completion. This is
//! not itself a database write fence: adapters call the judgement under
//! their authoritative job lock before recording a completion.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

pub const RECOVERED_AT: &str = "recovered_at";
pub const HELD_DAYS: &str = "held_days";
pub const HOLD_ENDED: &str = "hold_ended";
pub(crate) const RESUME_RECOVERY_WIRE: &str = "resume_recovery";

/// An explicit request uses a route old servers cannot mistake for an
/// ordinary named claim, even when they ignore unknown query keys.
pub const RESUME_RECOVERY_CLAIM_SUFFIX: &str = "claim/resume-recovery";

/// Shared by the client guard and authoritative completion judgment.
/// Choosing real work is distinct from deciding that a window elapsed.
pub fn real_work_disposition(value: Option<&Value>) -> bool {
    matches!(
        value.and_then(Value::as_str),
        Some("build" | "design" | "verify")
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    NotHeld,
    Waiting { until: DateTime<Utc> },
    Elapsed,
    Unknown(&'static str),
}

/// Approved recovery work-taking choice (design 11c82c25). Station pulls
/// and their claim revalidation judge `Ordinary` (car b44c0e94). The
/// named HTTP door passes a typed choice to the qualified claim
/// transaction. Omitting intent is an ordinary claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimIntent {
    Ordinary,
    ResumeRecovery,
}

/// Read the supported command's intent field, before any write. Absence
/// keeps ordinary semantics; a malformed value never requests resumption.
/// Keep refusal text bounded instead of echoing an arbitrary wire value.
pub fn claim_intent(value: Option<&Value>) -> Result<ClaimIntent, crate::port::JobsError> {
    match value {
        None => Ok(ClaimIntent::Ordinary),
        Some(Value::String(value)) if value == "ordinary" => Ok(ClaimIntent::Ordinary),
        Some(Value::String(value)) if value == RESUME_RECOVERY_WIRE => {
            Ok(ClaimIntent::ResumeRecovery)
        }
        Some(_) => Err(crate::port::JobsError::RecoveryHold(
            "recovery claim intent is unreadable; claim wrote nothing".into(),
        )),
    }
}

/// Pure judgment for an authoritative claim transaction. Its caller
/// must use the stored parent and server clock under the claim locks,
/// preserve existing policy/executor checks, and record the explicit
/// intent with the successful claim. This reader performs no mutation.
/// The station pull (`station_claim::recovery_waits`) and both adapters'
/// revalidation call it with `Ordinary`, for a packet no person has yet
/// routed to real work.
pub fn admit_claim(
    metadata: &Value,
    now: DateTime<Utc>,
    intent: ClaimIntent,
) -> Result<(), crate::port::JobsError> {
    match state(metadata, Some(now)) {
        State::NotHeld | State::Elapsed => Ok(()),
        State::Waiting { .. } if intent == ClaimIntent::ResumeRecovery => Ok(()),
        State::Waiting { until } => Err(crate::port::JobsError::RecoveryHold(format!(
            "the recovery window runs until {until}; ordinary claim wrote nothing"
        ))),
        State::Unknown(why) => Err(crate::port::JobsError::RecoveryHold(format!(
            "the recovery window cannot be established: {why}; claim wrote nothing"
        ))),
    }
}

/// Bounded queue context, not a claim or completion permission. Validate
/// the stored window once with the canonical reader, without copying
/// packet prose or recording a per-read clock timestamp in queue identity.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Observation {
    Window { until: DateTime<Utc> },
    Unknown { reason: &'static str },
}

pub fn observation(metadata: &Value) -> Option<Observation> {
    match state(metadata, Some(DateTime::<Utc>::MIN_UTC)) {
        State::NotHeld => None,
        State::Waiting { until } => Some(Observation::Window { until }),
        State::Unknown(reason) => Some(Observation::Unknown { reason }),
        State::Elapsed => Some(Observation::Unknown {
            reason: "the recovery deadline cannot be established",
        }),
    }
}

impl Observation {
    /// Time changes the explanation, never row membership or authority.
    pub fn reading(&self, now: Option<DateTime<Utc>>) -> Value {
        match (self, now) {
            (Self::Unknown { reason }, _) => {
                serde_json::json!({"state":"unknown", "reason":reason})
            }
            (Self::Window { .. }, None) => {
                serde_json::json!({"state":"unknown", "reason":"the current instant was not observed"})
            }
            (Self::Window { until }, Some(now)) => serde_json::json!({
                "state": if now >= *until { "elapsed" } else { "waiting" },
                "until": until,
            }),
        }
    }
}

/// The positive marker the recovery writer has always used. A legacy
/// recovery note without a positive window is not a marked hold.
pub fn marked(metadata: &Value) -> bool {
    metadata.get(RECOVERED_AT).is_some_and(|v| !v.is_null())
        && metadata
            .get(HELD_DAYS)
            .and_then(Value::as_i64)
            .is_some_and(|days| days > 0)
}

/// One checked calculation for a recorded instant and a declared window.
/// Neither an unread instant nor an overflowing deadline means expiry.
pub fn deadline(at: &str, window: Duration) -> Result<DateTime<Utc>, &'static str> {
    if window <= Duration::zero() {
        return Err("the recovery window is not positive");
    }
    DateTime::parse_from_rfc3339(at)
        .map_err(|_| "recovered_at is not an RFC3339 instant")?
        .with_timezone(&Utc)
        .checked_add_signed(window)
        .ok_or("the recovery deadline is outside the calendar")
}

/// Judge the window recorded on this packet. A machine's ordinary end
/// note removes held_days, and a relapse removes both window and instant.
/// Contradictory or malformed markers are not an early-close permission.
pub fn state(metadata: &Value, now: Option<DateTime<Utc>>) -> State {
    // A stored null is the canonical absence of optional metadata.
    // Readers must establish field presence before passing its value.
    if metadata.is_null() {
        return State::NotHeld;
    }
    let Some(metadata) = metadata.as_object() else {
        return State::Unknown("the packet metadata is unreadable");
    };
    let days = match metadata.get(HELD_DAYS) {
        None | Some(Value::Null) => return State::NotHeld,
        Some(days) => match days.as_i64().filter(|days| *days > 0) {
            Some(days) => days,
            None => return State::Unknown("held_days is not a positive whole number"),
        },
    };
    if metadata.get(HOLD_ENDED).is_some_and(|ended| {
        !ended.is_null()
            && ended
                .as_str()
                .is_none_or(|reason| !reason.trim().is_empty())
    }) {
        return State::Unknown("hold_ended still carries a positive held_days window");
    }
    let Some(at) = metadata.get(RECOVERED_AT).and_then(Value::as_str) else {
        return State::Unknown("the marked hold has no readable recovered_at");
    };
    let Some(window) = Duration::try_days(days) else {
        return State::Unknown("held_days reaches outside the calendar");
    };
    let until = match deadline(at, window) {
        Ok(until) => until,
        Err(why) => return State::Unknown(why),
    };
    match now {
        Some(now) if now >= until => State::Elapsed,
        Some(_) => State::Waiting { until },
        None => State::Unknown("the current instant was not observed"),
    }
}

/// The writer supplies the stored packet metadata, never the caller's
/// replacement body. Refusal precedes both state and event writes.
pub(crate) fn admit_completion(
    metadata: &Value,
    now: DateTime<Utc>,
) -> Result<(), crate::port::JobsError> {
    match state(metadata, Some(now)) {
        State::NotHeld | State::Elapsed => Ok(()),
        State::Waiting { until } => Err(crate::port::JobsError::RecoveryHold(format!(
            "the recovery window runs until {until}; the refused write recorded nothing"
        ))),
        State::Unknown(why) => Err(crate::port::JobsError::RecoveryHold(format!(
            "the recovery window cannot be established: {why}; the refused write recorded nothing"
        ))),
    }
}

/// Preserve the existing real-work route only when it actually leaves
/// work open. A label cannot override the pinned protocol's terminal or
/// the ordinary all-steps-terminal close. An unavailable protocol does
/// not prove a nonclosing route.
/// Settling may also prune unused branches: a skipped declared terminal
/// does not trigger the protocol's completed-terminal close.
pub(crate) fn routes_to_open_work(
    protocol: Option<&crate::registry::WorkflowSpec>,
    current: &boss_core::job::Step,
    write: &boss_core::job::Step,
    steps: &[boss_core::job::Step],
) -> bool {
    use boss_core::job::{JobStatus, StepStatus};
    let completing = write.status == StepStatus::Completed;
    if (!completing && write.status != StepStatus::Skipped)
        || (completing && !real_work_disposition(write.metadata.get("disposition")))
    {
        return false;
    }
    let Some(protocol) = protocol else {
        return false;
    };
    let Ok(index) = usize::try_from(current.sort_order) else {
        return false;
    };
    if protocol.steps.get(index).is_none()
        || (completing && protocol.terminal_outcome_at(current.sort_order).is_some())
    {
        return false;
    }
    let after: Vec<_> = steps
        .iter()
        .map(|step| {
            if step.id == current.id {
                // Both adapters preserve the recorded requirements and
                // stamps, carrying only voids from the replacement. Judge
                // that stored result, not invented unsigned requirements
                // that would make the caller's copy appear nonclosing.
                let mut next = write.clone();
                next.sign_offs_required = current.sign_offs_required.clone();
                next.sign_offs = current.sign_offs.clone();
                next.apply_voids(&write.sign_offs);
                next
            } else {
                step.clone()
            }
        })
        .collect();
    crate::registry::compute_job_status(&after) != JobStatus::Closed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().into()
    }

    #[test]
    fn claim_intent_requires_a_typed_explicit_resume_and_never_echoes_bad_input() {
        assert_eq!(claim_intent(None).unwrap(), ClaimIntent::Ordinary);
        assert_eq!(
            claim_intent(Some(&json!("ordinary"))).unwrap(),
            ClaimIntent::Ordinary
        );
        assert_eq!(
            claim_intent(Some(&json!("resume_recovery"))).unwrap(),
            ClaimIntent::ResumeRecovery
        );
        for value in [
            Value::Null,
            json!(true),
            json!(1),
            json!({"resume_recovery":true}),
            json!([]),
            json!("private".repeat(10000)),
        ] {
            let error = claim_intent(Some(&value)).unwrap_err().to_string();
            assert!(!error.contains("private"));
            assert!(error.len() < 200);
        }
        for intent in [ClaimIntent::Ordinary, ClaimIntent::ResumeRecovery] {
            let wire = serde_json::to_value(intent).unwrap();
            assert_eq!(claim_intent(Some(&wire)).unwrap(), intent);
        }
    }

    #[test]
    fn ordinary_claim_refuses_a_waiting_window_but_explicit_resume_is_distinct() {
        let metadata = json!({RECOVERED_AT:"2026-11-22T03:30:00.881332489Z", HELD_DAYS:7});
        let now = at("2026-11-29T03:30:00.881332488Z");
        assert!(admit_claim(&metadata, now, ClaimIntent::Ordinary).is_err());
        assert!(admit_claim(&metadata, now, ClaimIntent::ResumeRecovery).is_ok());
        // A work-taking choice never grants the separate close permission.
        assert!(admit_completion(&metadata, now).is_err());
        assert_eq!(metadata[HELD_DAYS], 7);
    }

    #[test]
    fn explicit_resume_cannot_bypass_an_unknown_or_contradictory_window() {
        let now = at("2026-12-01T00:00:00Z");
        for metadata in [
            json!("unread metadata"),
            json!([]),
            json!({HELD_DAYS:7}),
            json!({RECOVERED_AT:"bad",HELD_DAYS:7}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:"7"}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:0}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:i64::MAX}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:7,HOLD_ENDED:"stale"}),
        ] {
            for intent in [ClaimIntent::Ordinary, ClaimIntent::ResumeRecovery] {
                assert!(admit_claim(&metadata, now, intent).is_err(), "{metadata}");
            }
        }
    }

    #[test]
    fn ordinary_claim_opens_at_the_exact_server_nanosecond_and_preserves_relapse_absence() {
        let metadata = json!({RECOVERED_AT:"2026-11-22T03:30:00.881332489Z", HELD_DAYS:7});
        let until = at("2026-11-29T03:30:00.881332489Z");
        assert!(
            admit_claim(
                &metadata,
                until - Duration::nanoseconds(1),
                ClaimIntent::Ordinary
            )
            .is_err()
        );
        for now in [until, until + Duration::nanoseconds(1)] {
            assert!(admit_claim(&metadata, now, ClaimIntent::Ordinary).is_ok());
        }
        for metadata in [
            Value::Null,
            json!({}),
            json!({RECOVERED_AT:"legacy note"}),
            json!({RECOVERED_AT:null,HELD_DAYS:null,HOLD_ENDED:null}),
            json!({RECOVERED_AT:"old",HELD_DAYS:null,HOLD_ENDED:"work active"}),
        ] {
            for intent in [ClaimIntent::Ordinary, ClaimIntent::ResumeRecovery] {
                assert!(admit_claim(&metadata, until, intent).is_ok());
            }
        }
    }

    #[test]
    fn queue_observation_reuses_checked_deadlines_and_never_carries_packet_prose() {
        let until = at("2026-11-29T03:30:00.881332489Z");
        let metadata = json!({RECOVERED_AT:"2026-11-22T03:30:00.881332489Z", HELD_DAYS:7, "private":"secret brief"});
        let observed = observation(&metadata).unwrap();
        assert_eq!(
            observed.reading(Some(until - Duration::nanoseconds(1)))["state"],
            "waiting"
        );
        assert_eq!(observed.reading(Some(until))["state"], "elapsed");
        assert_eq!(observed.reading(None)["state"], "unknown");
        assert!(
            !serde_json::to_string(&observed)
                .unwrap()
                .contains("secret brief")
        );
        for metadata in [
            Value::Null,
            json!({}),
            json!({HELD_DAYS:null}),
            json!({RECOVERED_AT:"old note"}),
        ] {
            assert!(observation(&metadata).is_none());
        }
        for metadata in [
            json!([]),
            json!("bad"),
            json!({HELD_DAYS:0}),
            json!({HELD_DAYS:"7"}),
            json!({HELD_DAYS:i64::MAX, RECOVERED_AT:"2026-01-01T00:00:00Z"}),
            json!({HELD_DAYS:7, RECOVERED_AT:"x".repeat(10000)}),
            json!({HELD_DAYS:7, RECOVERED_AT:"2026-01-01T00:00:00Z", HOLD_ENDED:"already ended"}),
        ] {
            let observed = observation(&metadata).unwrap();
            assert_eq!(observed.reading(Some(until))["state"], "unknown");
            assert!(serde_json::to_string(&observed).unwrap().len() < 200);
        }
    }

    #[test]
    fn recovery_is_not_expiry_and_the_exact_nanosecond_boundary_is_inclusive() {
        let metadata = json!({RECOVERED_AT:"2026-11-22T03:30:00.881332489Z", HELD_DAYS:7});
        let until = at("2026-11-29T03:30:00.881332489Z");
        assert_eq!(
            state(&metadata, Some(until - Duration::nanoseconds(1))),
            State::Waiting { until }
        );
        assert_eq!(state(&metadata, Some(until)), State::Elapsed);
        assert_eq!(
            state(&metadata, Some(until + Duration::nanoseconds(1))),
            State::Elapsed
        );
        assert!(marked(&metadata));
    }

    #[test]
    fn legacy_notes_real_hold_end_and_relapse_do_not_become_new_holds() {
        for metadata in [
            Value::Null,
            json!({}),
            json!({RECOVERED_AT:"legacy note"}),
            json!({RECOVERED_AT:"2026-11-22T03:30:00Z",HELD_DAYS:null,HOLD_ENDED:"build is active"}),
            json!({RECOVERED_AT:null,HELD_DAYS:null,HOLD_ENDED:null}),
        ] {
            assert_eq!(state(&metadata, None), State::NotHeld);
            assert!(!marked(&metadata));
        }
    }

    #[test]
    fn unread_or_inconsistent_windows_never_announce_expiry() {
        let now = Some(at("2026-12-01T00:00:00Z"));
        for metadata in [
            json!("unread metadata"),
            json!([]),
            json!({HELD_DAYS:7}),
            json!({RECOVERED_AT:"unread",HELD_DAYS:7}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:"7"}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:0}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:-1}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:i64::MAX}),
            json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:7,HOLD_ENDED:"stale bypass"}),
        ] {
            assert!(
                matches!(state(&metadata, now), State::Unknown(_)),
                "{metadata}"
            );
        }
        assert!(matches!(
            state(
                &json!({RECOVERED_AT:"2026-11-22T00:00:00Z",HELD_DAYS:7}),
                None
            ),
            State::Unknown(_)
        ));
    }
}
