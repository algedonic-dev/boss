//! WHOSE MOVE A STALE PROOF IS (backlog 3881f5c9, adef5ddf): a car past
//! the shed's band either waits on the world, as its declaration says,
//! or on us — and only the second troubles the shed.

use super::*;

#[cfg(test)]
#[path = "proof_contract_test.rs"]
mod proof_contract_test;

#[cfg(test)]
#[test]
fn path_advisory_names_only_findings_from_the_current_probe() {
    use serde_json::json;

    let probe = "grep -Fq expected /usr/local/bin/boss";
    let mut md = json!({
        "proof_probe": probe,
        "proof_expect": "expected",
        "proof_attempt": {
            "at": "2026-12-05T09:00:00+00:00",
            "probe": probe,
            "expect": "expected",
            "exit": 75,
            "paths_read": [
                {"path": "/not-an-operand", "exists": false, "kind": "missing"},
                {"path": "/usr/local/bin/boss", "exists": true, "kind": "wrapper"}
            ]
        }
    });
    assert_eq!(
        probe_path_advisory(&md).as_deref(),
        Some("suspect probe path: /usr/local/bin/boss was a wrapper on the probe host")
    );
    md["proof_attempt"]["exit"] = json!(1);
    md["proof_attempt"]["paths_read"][1] =
        json!({"path": "/usr/local/bin/boss", "exists": false, "kind": "missing"});
    assert_eq!(
        probe_path_advisory(&md).as_deref(),
        Some("suspect probe path: /usr/local/bin/boss was missing on the probe host")
    );
    md["proof_environment_refusal"] = json!({"at": "2026-12-05T09:00:30Z"});
    assert_eq!(probe_path_advisory(&md), None);
    md["proof_environment_refusal"] = json!({"at": "2026-12-05T08:59:30Z"});
    assert!(probe_path_advisory(&md).is_some());
    md["proof_attempt"]["exit"] = Value::Null;
    assert_eq!(probe_path_advisory(&md), None);
    md["proof_attempt"]["exit"] = json!(1);
    md["proof_expect"] = json!("replacement");
    assert_eq!(probe_path_advisory(&md), None);
    md["proof_expect"] = json!("expected");
    md["proof_probe"] = json!("cat /var/lib/boss-proof/other");
    assert_eq!(probe_path_advisory(&md), None);
    md["proof_probe"] = json!(probe);
    md["proof_attempt"] = json!({"probe": probe, "expect": "expected", "exit": 75});
    assert_eq!(probe_path_advisory(&md), None);
}

#[cfg(test)]
#[test]
fn current_probe_key_samples_only_add_advisory_text_to_the_shed() {
    use crate::regions::fixtures::*;
    use serde_json::json;

    let probe = "boss-sor-read '/api/jobs?kind=ops-request&limit=40' | jq '.data[] | {at: .opened_at} | select(.at != null)'";
    let absent = json!([{"kind": "ops-request", "key": "at", "sampled": 40}]);
    let advisory = "probe key sample: none of the 40 sampled ops-request packets carried at (key named by the probe scan)";
    let mut md = json!({
        "branch": "fix/converge",
        "merged": true,
        "opened_at": "2026-09-19T11:00:00Z",
        "proof_probe": probe,
        "proof_probe_unproduced": absent,
        "proof_attempt": {"exit": 75, "probe": probe}
    });
    let car = job("ship-a-change", "converge", JobStatus::Open, Value::Null);
    let rendered = |md: &Value| {
        let mut car = car.clone();
        car.metadata = md.clone();
        let steps = vec![step(&car, "proven", StepStatus::Ready, None)];
        let yard = regions(&inputs(
            &empty_status(),
            &[],
            &[],
            &[(car, steps)],
            &[],
            Some(&[]),
            Some(&[]),
        ));
        (by_name(&yard, "shed").clone(), yard.stuck)
    };
    let assert_advisory_only = |md: &Value| {
        let (mut shed, stuck) = rendered(md);
        let mut control = md.clone();
        control["proof_attempt"]["unproduced"] = json!([]);
        let (ordinary, ordinary_stuck) = rendered(&control);
        assert_eq!(shed.state, ordinary.state);
        assert_eq!(
            shed.why,
            format!("{}; fix/converge — {advisory}", ordinary.why)
        );
        shed.why.clone_from(&ordinary.why);
        assert_eq!(shed, ordinary);
        assert_eq!(stuck, ordinary_stuck);
    };
    assert_advisory_only(&md);

    md["proof_attempt"]["unproduced"] = json!([]);
    assert_eq!(rendered(&md).0.why, "1 landed car awaiting proof");
    md["proof_attempt"]["unproduced"] = json!([
        {"kind": "ops-request", "key": null, "sampled": 0}
    ]);
    assert_eq!(rendered(&md).0.why, "1 landed car awaiting proof");
    md["proof_attempt"]["unproduced"] = absent;
    assert_advisory_only(&md);
    md["proof_attempt"]["probe"] = json!("a previous probe");
    assert_eq!(rendered(&md).0.why, "1 landed car awaiting proof");

    md["proof_attempt"]["probe"] = json!(probe);
    md["opened_at"] = json!("2026-09-17T11:00:00Z");
    assert_advisory_only(&md);

    md["proof_attempt"]["waits_on_exit"] = json!(1);
    md["waits_on"] = json!({"on": "a successful converge", "owner": "world", "seen": "true"});
    let waiting = observed_wait_fixture(md);
    assert_advisory_only(&waiting);
    assert_eq!(rendered(&waiting).0.waits.len(), 1);
}

/// How long a landed car may stand unproven before the shed says so.
///
/// WHY A BOUND AT ALL (backlog 488d42e6). The shed troubled itself only
/// for a car with NO way to settle (`Unproven`) or a FAILING probe. A
/// car whose probe answers `not yet` — early, not wrong — was never
/// troubled however long it said so, and `not yet` is by far the
/// commonest place a car stops. Measured 2026-09-22: nine cars standing
/// at `proven`, every one `merged = true`, aged 9.0h to **105.7h**, and
/// the shed read `9 landed cars awaiting proof` — the same words it
/// prints ten minutes after a landing. The packet measured 58.3h as the
/// worst case two days earlier, so the age roughly doubled while the
/// COUNT fell from twelve to nine: proofs drain, just slower than they
/// accumulate. That is a rate to be seen, not a queue to be chased.
///
/// WHY 24 HOURS. Most probes are rechecked hourly and most of the
/// events they wait on happen daily, so a car that has not settled
/// inside a day is waiting on something that is not coming on its own.
/// It is a threshold for LOOKING, not a deadline: the car is still
/// correct, still landed, still retrying.
///
/// THE CLOCK IS THE CAR'S OWN `opened_at`, not a landing time, because
/// no landing time is recorded on the car — `merged` is a boolean and
/// the `merged` STEP cannot complete until `proven` does, which is the
/// very thing being waited for. So this over-reports by however long
/// the car took to build and land, and the wording says "open" rather
/// than "landed" for that reason.
pub const PROOF_STALE_HOURS: i64 = 24;

/// How long a probe may answer `not yet` WITHOUT A BREAK before the shed
/// stops calling it the world's move (backlog adef5ddf).
///
/// WHY A SECOND BOUND. [`PROOF_STALE_HOURS`] times the CAR; this times
/// the ANSWER, read from the streak each attempt carries
/// (`boss_jobs::car::not_yet_streak`). A probe that can never pass —
/// b8c4267f greps a literal a later car deliberately removed, 52e0287e
/// reads the wrong occurrence of a call — exits 75 exactly like a
/// patient one, and the shed said "waiting on the world, not on us" of
/// both.
///
/// WHY 72 HOURS, measured over the 1812 ops-requests on record
/// (2026-09-17 to 09-23). Of 37 not-yet streaks that ended in a pass,
/// the longest under the hourly recheck spanned 61h (a4a2118e, 46 runs)
/// and the longest at all 75h (8c4f8ed9, a weekly Stripe event, under
/// the old daily recheck). The six open cars still answering not-yet
/// were at 97h to 134h. So a day would have named six of the honest
/// waits that later passed, and three days names one (that 75h daily-
/// recheck wait) while every stuck car clears it. Like the bound above it is a threshold for LOOKING:
/// the probe is still rechecked hourly and may still pass. What changes
/// is whose move the sentence says it is.
///
/// ONLY FOR A CAR THAT NEVER SAID WHAT IT WAITS ON (backlog b461341d):
/// the triage of the six cars this bound measured found all six honest
/// waits on the world, so a car declaring `waits_on` is judged by
/// whether its declared event has been SEEN instead — see
/// `boss_jobs::car::starved`, the one predicate the shed and orient read.
pub const NOT_YET_STARVED_HOURS: i64 = 72;

/// WHOSE MOVE a landed car past [`PROOF_STALE_HOURS`] is — the shed's
/// classification (3881f5c9, adef5ddf, b461341d, e9b164a1), lifted out
/// of [`shed`]'s loop so the shed's sentence and the stuck block read ONE
/// answer about which car is ours (backlog 4142d821). Every variant but
/// [`StaleProof::Theirs`] is ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StaleProof {
    /// An attempt exists without its required outcome.
    Unread,
    /// No probe, no event: nothing mechanical can settle it.
    Unproven,
    /// Its probe ran and failed.
    Failing,
    /// A probe is recorded and nothing has ever run it.
    NeverProbed,
    /// Only prose names what it waits on, and no probe runs, so no `seen`
    /// check ever runs either: nothing observes it.
    ProseOnly,
    /// Told not yet without a break past [`NOT_YET_STARVED_HOURS`], with
    /// no declared wait.
    Starved(crate::car::NotYetStreak),
    /// Told not yet after what it declared it waits on was seen.
    Seen(String),
    /// Declared a wait with no `seen` check that no named actor owns.
    Unobserved,
    /// Told not yet with no declared wait.
    Undeclared,
    /// Declared and observed a wait, and named no owner.
    Unowned,
    /// Past the max wait it declared.
    Overdue(crate::car::OwnedWait),
    /// The one answer that is not ours: a declared, observed wait on its
    /// named owner, inside any patience it declared.
    Theirs(crate::car::OwnedWait),
}

/// Classify a stale car, `hours` open. A failing or unproven car is ours
/// whatever wait it declares — the shed names those first and troubles
/// on them regardless — so they are split out before the wait is read.
pub(crate) fn stale_proof(md: &Value, hours: i64) -> StaleProof {
    use crate::car::Starved;
    match shed_place(md) {
        ShedPlace::Unproven => StaleProof::Unproven,
        ShedPlace::ProbeUnread => StaleProof::Unread,
        ShedPlace::ProbePending { last: Some(_) } => StaleProof::Failing,
        ShedPlace::ProbePending { last: None } => StaleProof::NeverProbed,
        // No probe runs, so no `seen` check does either: a world event
        // here is observed by nothing and is ours. A named actor's act
        // is that actor's move all the same (3881f5c9) — the dev-door
        // login, David's to perform, is this shape.
        ShedPlace::WaitingOn(_) => match crate::car::owned_wait(md) {
            Some(o) if matches!(o.owner, crate::car::WaitOwner::Actor(_)) => owed(o, hours),
            _ => StaleProof::ProseOnly,
        },
        ShedPlace::ProbeNotYet { .. } => match crate::car::starved(md) {
            Some(Starved::Undeclared(streak)) => StaleProof::Starved(streak),
            Some(Starved::SeenWhileNotYet { on, .. }) => StaleProof::Seen(on),
            None => match crate::car::waits_on(md) {
                None => StaleProof::Undeclared,
                Some(w) => match crate::car::owned_wait(md) {
                    Some(o) => owed(o, hours),
                    None if w.seen.is_none() => StaleProof::Unobserved,
                    None => StaleProof::Unowned,
                },
            },
        },
    }
}

/// Admission time is a native immutable job field. Older packets may
/// carry only the historical metadata stamp; it never overrides a
/// native reading and a date alone cannot establish an exact deadline.
pub(crate) fn proof_opened_at(job: &Job) -> Option<Instant> {
    job.opened_at
        .or_else(|| meta_instant(&job.metadata, "opened_at"))
}

/// A present proof fault, independent of the stale-proof age band.
/// Regions and the delivery stuck block consume the same classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProofFault {
    Unproven,
    Failing,
    Unread,
    Unowned,
    Unobserved,
    Overdue(crate::car::OwnedWait),
    SatisfiedCondition(String),
}

pub(super) fn probe_key_advisory(md: &Value) -> Option<String> {
    use crate::car::{
        PROOF_ATTEMPT, PROOF_ATTEMPT_UNPRODUCED, PROOF_PROBE, PROOF_PROBE_UNPRODUCED,
    };

    let probe = md.get(PROOF_PROBE)?.as_str()?;
    let attempt = md.get(PROOF_ATTEMPT)?;
    if probe.trim().is_empty()
        || attempt.get("probe").and_then(Value::as_str) != Some(probe)
        || attempt.get("exit").and_then(Value::as_i64) != Some(75)
        || attempt.get("not_yet").and_then(Value::as_bool) == Some(false)
        || attempt.get("unrunnable").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    // An explicit fresh result wins even when it is empty, unread or
    // malformed. Attempts without this field use the sample copied with
    // their current proof intent, including attempts from the hand door.
    let sample = attempt
        .get(PROOF_ATTEMPT_UNPRODUCED)
        .or_else(|| md.get(PROOF_PROBE_UNPRODUCED))?;
    let checked = crate::probe::key_sample_stamp(sample)?;
    let row = checked
        .as_array()?
        .iter()
        .find(|row| row["key"].is_string())?;
    let key = row["key"].as_str()?;
    let sampled = row["sampled"].as_u64()?;
    let kind = row["kind"].as_str()?;
    Some(format!(
        "probe key sample: none of the {sampled} sampled {kind} packets carried {key} (key named by the probe scan)"
    ))
}

pub(super) fn probe_path_advisory(md: &Value) -> Option<String> {
    use crate::car::{
        PROOF_ATTEMPT, PROOF_ATTEMPT_PATHS_READ, PROOF_ENVIRONMENT_REFUSAL, PROOF_EXPECT,
        PROOF_PROBE,
    };
    use crate::probe::{MAX_PATH_SAMPLES, PathSample, PathSampleKind, host_path_operands};

    let probe = md.get(PROOF_PROBE)?.as_str()?;
    let attempt = md.get(PROOF_ATTEMPT)?;
    if attempt.get("probe").and_then(Value::as_str) != Some(probe)
        || attempt.get("expect").and_then(Value::as_str)
            != md.get(PROOF_EXPECT).and_then(Value::as_str)
        || attempt.get("exit").and_then(Value::as_i64).is_none()
        || attempt.get("unrunnable").and_then(Value::as_bool) == Some(true)
        || attempt.get("environment").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let rows = attempt.get(PROOF_ATTEMPT_PATHS_READ)?.as_array()?;
    // An environment refusal can preserve the last judged attempt for
    // retry selection. Only a later observation can supply an advisory.
    if let Some(refusal) = md.get(PROOF_ENVIRONMENT_REFUSAL) {
        let at =
            |record: &Value| chrono::DateTime::parse_from_rfc3339(record.get("at")?.as_str()?).ok();
        if at(refusal)? >= at(attempt)? {
            return None;
        }
    }
    let operands = host_path_operands(probe);
    if rows.len() > MAX_PATH_SAMPLES {
        return None;
    }
    rows.iter().find_map(|row| {
        let sample: PathSample = serde_json::from_value(row.clone()).ok()?;
        let kind = match (sample.exists, sample.kind) {
            (false, PathSampleKind::Missing) => "missing",
            (true, PathSampleKind::Wrapper) => "a wrapper",
            _ => return None,
        };
        operands.contains(&sample.path).then(|| {
            format!(
                "suspect probe path: {} was {kind} on the probe host",
                sample.path
            )
        })
    })
}

pub(crate) fn proof_fault(md: &Value, age_seconds: Option<i64>) -> Option<ProofFault> {
    match stale_proof(md, 0) {
        StaleProof::Unproven => Some(ProofFault::Unproven),
        StaleProof::Failing => Some(ProofFault::Failing),
        StaleProof::Unread => Some(ProofFault::Unread),
        StaleProof::Unowned => Some(ProofFault::Unowned),
        StaleProof::Unobserved => Some(ProofFault::Unobserved),
        StaleProof::Seen(on) => Some(ProofFault::SatisfiedCondition(on)),
        StaleProof::Theirs(wait) if age_seconds.is_some_and(|age| wait.overdue_seconds(age)) => {
            Some(ProofFault::Overdue(wait))
        }
        _ => None,
    }
}

/// The record behind an understood proof wait, carried to every reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedProofWait {
    pub packet: String,
    pub owner: String,
    pub condition_owner: String,
    pub title: String,
    pub condition: String,
    pub next_check_at: Instant,
    pub evidence: ProofWaitEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ProofWaitEvidence {
    Gate {
        run: String,
        head: String,
        workflow_version: i32,
        launched_at: Instant,
    },
    Review {
        run: String,
        head: String,
        workflow_version: i32,
        started_at: Instant,
    },
    Observation {
        at: Instant,
        probe: String,
        exit: i64,
    },
    CleanWindow {
        begin_at: Instant,
        duration_seconds: i64,
        through_at: Instant,
        observer: String,
    },
    Claim {
        step: String,
        assignee: String,
        observed_at: Instant,
    },
}

/// Qualification consumes recorded facts; a declaration is not an observation.
pub(crate) fn recorded_proof_wait(
    job: &Job,
    steps: &[Step],
    now: Instant,
) -> Result<Option<RecordedProofWait>, String> {
    let age = proof_opened_at(job).map(|opened| (now - opened).num_seconds());
    if proof_fault(&job.metadata, age).is_some() {
        return Ok(None);
    }
    let StaleProof::Theirs(wait) = stale_proof(&job.metadata, 0) else {
        return Ok(None);
    };
    if wait.max_wait_hours.is_some() && age.is_none() {
        return Err("bounded wait start clock is unread".into());
    }
    let md = &job.metadata;
    let read_time = |pointer: &str| -> Result<Instant, String> {
        let text = md
            .pointer(pointer)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("required wait reading absent: {pointer}"))?;
        chrono::DateTime::parse_from_rfc3339(text)
            .map(|at| at.with_timezone(&chrono::Utc))
            .map_err(|_| format!("required wait time unread: {pointer}"))
    };
    let next_check_at = read_time("/waits_on/next_check_at")?;
    if next_check_at <= now {
        return Err(format!("missed recorded next check at {next_check_at}"));
    }
    let owner = steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some("proven"))
        .and_then(|step| step.assignee_id.as_deref())
        .unwrap_or(&job.owner_id)
        .trim();
    if owner.is_empty() {
        return Err("required native action owner absent".into());
    }
    if let crate::car::WaitOwner::Actor(declared) = &wait.owner
        && declared != owner
        && declared != &job.owner_id
    {
        return Err("declared wait owner is not its native owner or step assignee".into());
    }
    if let crate::car::WaitOwner::Actor(declared) = &wait.owner
        && md.pointer("/waits_on/clean_window").is_none()
        && crate::car::waits_on(md).is_some_and(|wait| wait.seen.is_none())
    {
        let claim = steps
            .iter()
            .find(|step| {
                step.spec_slug.as_deref() == Some("proven")
                    && step.status == StepStatus::Active
                    && step.assignee_id.as_deref() == Some(declared.as_str())
            })
            .ok_or_else(|| {
                "required human claim is absent; nomination is not a claim".to_string()
            })?;
        if md.get(crate::car::PROOF_EVENT).and_then(Value::as_str) != Some(wait.on.as_str()) {
            return Err("human claim does not bind the recorded proof condition".into());
        }
        return Ok(Some(RecordedProofWait {
            packet: job.id.to_string(),
            owner: declared.clone(),
            condition_owner: wait.owner.to_string(),
            title: job.title.clone(),
            condition: wait.on,
            next_check_at,
            evidence: ProofWaitEvidence::Claim {
                step: claim.id.to_string(),
                assignee: declared.clone(),
                observed_at: now,
            },
        }));
    }
    let at = read_time("/proof_attempt/at")?;
    if at > now {
        return Err("proof observation is dated in the future".into());
    }
    let observer = crate::car::waits_on(md)
        .and_then(|wait| wait.seen)
        .ok_or_else(|| "required supporting observation absent".to_string())?;
    if md
        .pointer("/proof_attempt/waits_on_probe")
        .and_then(Value::as_str)
        != Some(observer.as_str())
    {
        return Err("observer outcome does not bind the declared observer".into());
    }
    if md.pointer("/proof_attempt/probe").and_then(Value::as_str)
        != md.get(crate::car::PROOF_PROBE).and_then(Value::as_str)
    {
        return Err("proof outcome does not bind the declared proof".into());
    }
    let exit = md
        .pointer("/proof_attempt/waits_on_exit")
        .and_then(Value::as_i64)
        .ok_or_else(|| "required observer outcome unread".to_string())?;
    if exit == 0 {
        return Err("required condition was seen but the proof still waits".into());
    }
    if crate::car::wait_observation(&md["proof_attempt"]) != crate::car::WaitObservation::Unseen {
        return Err(
            "required observer did not record an explicit successful negative reading".into(),
        );
    }
    let evidence = if md.pointer("/waits_on/clean_window").is_some() {
        let begin_at = read_time("/waits_on/clean_window/begin_at")?;
        let duration_seconds = md
            .pointer("/waits_on/clean_window/duration_seconds")
            .and_then(Value::as_i64)
            .filter(|duration| *duration > 0)
            .ok_or_else(|| "clean-window duration absent or invalid".to_string())?;
        let deadline = chrono::Duration::try_seconds(duration_seconds)
            .and_then(|duration| begin_at.checked_add_signed(duration))
            .ok_or_else(|| "clean-window deadline is outside the clock range".to_string())?;
        let coverage_begin = read_time("/proof_attempt/waits_on_coverage/begin_at")?;
        let through_at = read_time("/proof_attempt/waits_on_coverage/through_at")?;
        let gaps = md
            .pointer("/proof_attempt/waits_on_coverage/gaps")
            .and_then(Value::as_array)
            .ok_or_else(|| "clean-window gaps reading absent".to_string())?;
        if coverage_begin != begin_at
            || through_at < begin_at
            || through_at > at
            || !gaps.is_empty()
        {
            return Err(
                "clean-window coverage does not cover its recorded beginning without gaps".into(),
            );
        }
        if md
            .pointer("/proof_attempt/waits_on_coverage/source")
            .and_then(Value::as_str)
            != Some(observer.as_str())
        {
            return Err("clean-window coverage does not bind the executed observer".into());
        }
        if now >= deadline {
            return Err(
                "clean-window deadline reached; a new observation or completed proof is required"
                    .into(),
            );
        }
        ProofWaitEvidence::CleanWindow {
            begin_at,
            duration_seconds,
            through_at,
            observer,
        }
    } else {
        ProofWaitEvidence::Observation {
            at,
            probe: observer,
            exit,
        }
    };
    Ok(Some(RecordedProofWait {
        packet: job.id.to_string(),
        owner: owner.into(),
        condition_owner: wait.owner.to_string(),
        title: job.title.clone(),
        condition: wait.on,
        next_check_at,
        evidence,
    }))
}

/// Count each packet requiring action once, using the same immediate
/// faults and stale classification as the region and delivery readers.
pub(crate) fn proof_requires_action(md: &Value, age_seconds: Option<i64>) -> bool {
    proof_fault(md, age_seconds).is_some()
        || age_seconds.is_some_and(|age| {
            let hours = age / 3600;
            hours >= PROOF_STALE_HOURS && !matches!(stale_proof(md, hours), StaleProof::Theirs(_))
        })
}

/// An owned wait, inside or past the patience it declared.
fn owed(o: crate::car::OwnedWait, hours: i64) -> StaleProof {
    if o.overdue(hours) {
        StaleProof::Overdue(o)
    } else {
        StaleProof::Theirs(o)
    }
}

#[cfg(test)]
mod independent_observer_review {
    use super::*;
    use crate::regions::fixtures::*;

    #[test]
    fn an_executed_observer_error_is_not_a_negative_observation() {
        let status = std::process::Command::new("sh")
            .args([
                "-c",
                "printf 'synthetic observer read error\\n' >&2; exit 2",
            ])
            .output()
            .unwrap();
        assert_eq!(status.status.code(), Some(2));
        let packet = job(
            "ship-a-change",
            "synthetic failed observer",
            JobStatus::Open,
            serde_json::json!({
                "proof_probe": "check-proof", "proof_attempt": {
                    "at": NOW, "probe": "check-proof", "exit": 75,
                    "waits_on_probe": "read-event", "waits_on_exit": status.status.code()
                },
                "waits_on": {"on": "the event", "owner": "world", "seen": "read-event",
                    "next_check_at": "2026-09-19T13:00:00Z"}
            }),
        );
        let reading = recorded_proof_wait(&packet, &[], t(NOW));
        assert!(
            !matches!(reading, Ok(Some(_))),
            "an observer that reports an execution error cannot qualify the condition as unseen: {reading:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::fixtures::*;

    #[test]
    fn a_clean_window_requires_matching_continuous_coverage_before_its_deadline() {
        let mut j = job(
            "ship-a-change",
            "fix/clean-window",
            JobStatus::Open,
            observed_wait_fixture(json!({
                "opened_at": "2026-09-19T09:00:00Z", "proof_probe": "judge-window",
                "proof_attempt": {"at": "2026-09-19T12:00:00Z", "probe": "judge-window", "exit": 75,
                    "not_yet": true, "waits_on_exit": 1,
                    "waits_on_coverage": {"begin_at": "2026-09-19T10:00:00Z", "through_at": "2026-09-19T12:00:00Z", "gaps": [], "source": "window-observer"}},
                "waits_on": {"on": "a four-hour clean window", "owner": "world", "seen": "window-observer",
                    "next_check_at": "2026-09-19T13:00:00Z", "clean_window": {"begin_at": "2026-09-19T10:00:00Z", "duration_seconds": 14400}}
            })),
        );
        let claim = step(&j, "proven", StepStatus::Ready, None);
        let mut human_window = j.clone();
        human_window.metadata["waits_on"]["owner"] = json!("emp-david");
        human_window.metadata["waits_on"]["seen"] = Value::Null;
        human_window.metadata["proof_event"] = json!("a four-hour clean window");
        let mut human_claim = claim.clone();
        human_claim.status = StepStatus::Active;
        human_claim.assignee_id = Some("emp-david".into());
        assert!(
            recorded_proof_wait(&human_window, &[human_claim], t(NOW)).is_err(),
            "a human claim cannot replace clean-window coverage"
        );
        let wait = recorded_proof_wait(&j, std::slice::from_ref(&claim), t(NOW))
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(wait).unwrap()["evidence"]["kind"],
            "clean-window"
        );
        j.metadata["proof_attempt"]["waits_on_coverage"]["gaps"] =
            json!([{"from": "2026-09-19T11:00:00Z", "until": "2026-09-19T11:01:00Z"}]);
        assert!(recorded_proof_wait(&j, std::slice::from_ref(&claim), t(NOW)).is_err());
        j.metadata["proof_attempt"]["waits_on_coverage"]["gaps"] = json!([]);
        j.metadata["proof_attempt"]["waits_on_coverage"]["begin_at"] =
            json!("2026-09-19T11:00:00Z");
        assert!(recorded_proof_wait(&j, &[claim], t(NOW)).is_err());
    }

    #[test]
    fn a_named_human_act_can_use_its_actual_claim_as_supporting_evidence() {
        let mut j = job(
            "ship-a-change",
            "fix/ceremony",
            JobStatus::Open,
            json!({
                "proof_event": "the SSH CA ceremony",
                "waits_on": {"on": "the SSH CA ceremony", "owner": "emp-david",
                    "max_wait_hours": 72, "next_check_at": "2026-09-19T13:00:00Z"}
            }),
        );
        j.owner_id = "emp-david".into();
        j.opened_at = Some(t("2026-09-19T10:00:00Z"));
        let mut claim = step(&j, "proven", StepStatus::Active, None);
        claim.assignee_id = Some("emp-david".into());
        let wait = recorded_proof_wait(&j, &[claim.clone()], t(NOW))
            .unwrap()
            .unwrap();
        assert_eq!(wait.owner, "emp-david");
        let mut missing_clock = j.clone();
        missing_clock.opened_at = None;
        assert!(
            recorded_proof_wait(&missing_clock, &[claim.clone()], t(NOW)).is_err(),
            "a bounded wait without its start clock cannot be qualified"
        );
        let wire = serde_json::to_value(&wait).unwrap();
        assert_eq!(wire["evidence"]["step"], claim.id.to_string());
        claim.status = StepStatus::Ready;
        assert!(
            recorded_proof_wait(&j, &[claim], t(NOW)).is_err(),
            "nomination alone is not an actual claim"
        );
    }

    /// A STALE PROOF IS EITHER ON US OR ON THE WORLD, and the shed said
    /// neither.
    ///
    /// Measured 2026-09-22, an hour after the staleness signal above
    /// shipped: the shed read "8 of 12 open past 24h — oldest 108h" and
    /// three rechecks of the oldest cars each came back "not yet: no
    /// real prune since convergence", "not yet: no sponsorship packet
    /// opened since the change converged", "not yet: no answered
    /// sweep-archive-branches request". Those cars are HEALTHY and
    /// blocked on a qualifying event the world has not produced — the
    /// probe asked and was answered. A car whose probe has never been
    /// run is the opposite, and the same sentence covered both.
    ///
    /// Reporting them identically is the decay CLAUDE.md names under
    /// "a check nobody reads": a colour that fires on a state nobody
    /// can act on teaches the reader to discount it. The distinction
    /// already exists in the type — `ShedPlace::ProbeNotYet` versus a
    /// `ProbePending` with no attempt recorded — and only the stale
    /// branch threw it away.
    #[test]
    fn a_stale_proof_says_whether_it_waits_on_us_or_on_the_world() {
        // NOW is 2026-09-19T12:00:00Z; both cars are two days old, so
        // age cannot be what separates them.
        let aged = |branch: &str, attempt: Value| {
            let mut md = json!({
                "branch": branch,
                "merged": true,
                "opened_at": "2026-09-17T10:00:00Z",
                "proof_probe": "true",
            });
            if !attempt.is_null() {
                md["proof_attempt"] = attempt;
            }
            let j = job("ship-a-change", branch, JobStatus::Open, md);
            let s = vec![
                step(
                    &j,
                    "gate",
                    StepStatus::Completed,
                    Some("2026-09-17T06:00:00Z"),
                ),
                step(&j, "proven", StepStatus::Ready, None),
            ];
            (j, s)
        };
        let status = empty_status();

        // ON THE WORLD: the probe ran and was told not yet.
        let asked = vec![aged("feat/asked", json!({ "not_yet": true, "exit": 75 }))];
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &asked,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        let shed = by_name(&out, "shed");
        assert_eq!(
            shed.state,
            RegionState::Troubled,
            "still troubled — a car stuck two days is worth a look either way: {}",
            shed.why
        );
        assert!(
            shed.why.contains("told not yet"),
            "but it says the probe asked and the world answered: {}",
            shed.why
        );
        assert!(
            !shed.why.contains("never"),
            "and does not accuse anyone of neglecting it: {}",
            shed.why
        );

        // ON US, same age, same everything else: no attempt recorded,
        // so nothing has ever run this car's probe. THE CONTROL — it is
        // what stops the clause reading as always-waiting-on-the-world.
        let never = vec![aged("feat/never", Value::Null)];
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &never,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        let shed = by_name(&out, "shed");
        assert_eq!(shed.state, RegionState::Troubled, "{}", shed.why);
        assert!(
            shed.why.contains("never probed"),
            "the same age with no attempt on record reads as on us: {}",
            shed.why
        );

        // MIXED: the count has to survive both being present, or the
        // commonest real shed (a few of each) gets one of the two
        // sentences and the other half goes unmentioned.
        let both = vec![
            aged("feat/asked", json!({ "not_yet": true, "exit": 75 })),
            aged("feat/never", Value::Null),
        ];
        let out = regions(&inputs(&status, &[], &[], &both, &[], Some(&[]), Some(&[])));
        let shed = by_name(&out, "shed");
        assert!(
            shed.why.contains("1 never probed"),
            "names how many are on us, alongside the rest: {}",
            shed.why
        );
    }

    /// A PROBE THAT HAS ANSWERED NOT-YET FOR DAYS IS NOT WAITING ON THE
    /// WORLD (backlog adef5ddf). The split above read every told-not-yet
    /// car as the world's move, and two of the six measured at 86+
    /// consecutive not-yets could never pass: b8c4267f greps a literal a
    /// later car removed, 52e0287e reads the wrong occurrence of a call.
    /// Exit 75 cannot tell them apart from a patient probe; the length of
    /// the streak can, so a streak past [`NOT_YET_STARVED_HOURS`] is
    /// named as ours to read — and a short one, same car age, is not.
    #[test]
    fn a_not_yet_that_has_lasted_days_is_ours_to_read_not_the_worlds() {
        // NOW is 2026-09-19T12:00:00Z; both cars opened four days ago,
        // so the car's age cannot be what separates them — only the
        // streak the attempt carries.
        let aged = |branch: &str, since: &str, runs: u64| {
            let md = json!({
                "branch": branch,
                "merged": true,
                "opened_at": "2026-09-15T10:00:00Z",
                "proof_probe": "true",
                "proof_attempt": {
                    "at": "2026-09-19T11:00:00Z",
                    "not_yet": true,
                    "exit": 75,
                    "probe": "true",
                    (crate::car::NOT_YET_SINCE): since,
                    (crate::car::NOT_YET_RUNS): runs,
                },
            });
            let j = job("ship-a-change", branch, JobStatus::Open, md);
            let s = vec![
                step(
                    &j,
                    "gate",
                    StepStatus::Completed,
                    Some("2026-09-15T06:00:00Z"),
                ),
                step(&j, "proven", StepStatus::Ready, None),
            ];
            (j, s)
        };
        let status = empty_status();
        let read = |cars: &[(Job, Vec<Step>)]| {
            let out = regions(&inputs(&status, &[], &[], cars, &[], Some(&[]), Some(&[])));
            by_name(&out, "shed").clone()
        };

        // STARVED: 96 runs across 96 hours, all not-yet.
        let shed = read(&[aged("fix/starved", "2026-09-15T11:00:00Z", 96)]);
        assert_eq!(shed.state, RegionState::Troubled, "{}", shed.why);
        assert!(
            !shed.why.contains("waiting on the world"),
            "a streak of days is not the world's move: {}",
            shed.why
        );
        assert!(
            shed.why.contains("ours to read") && shed.why.contains("fix/starved"),
            "it names the car, as ours to read: {}",
            shed.why
        );
        assert!(
            shed.why.contains("96h") && shed.why.contains("96 runs"),
            "carrying the streak, which is the finding: {}",
            shed.why
        );

        // THE CONTROL: same age, a six-hour streak — not starved. It
        // declared no wait, so it is still not the world's (3881f5c9):
        // nothing on the car says whose move it is.
        let shed = read(&[aged("fix/patient", "2026-09-19T05:00:00Z", 7)]);
        assert!(
            shed.why.contains("no declared wait") && !shed.why.contains("waiting on the world"),
            "a short undeclared streak is not starved, and not the world's either: {}",
            shed.why
        );
        assert!(!shed.why.contains("ours to read"), "{}", shed.why);

        // MIXED: both counts survive together.
        let shed = read(&[
            aged("fix/starved", "2026-09-15T11:00:00Z", 96),
            aged("fix/patient", "2026-09-19T05:00:00Z", 7),
        ]);
        assert!(
            shed.why.contains("1 told not yet without a break")
                && shed.why.contains("1 told not yet with no declared wait"),
            "names the starved one and the undeclared one apart: {}",
            shed.why
        );
    }

    /// A CAR THAT SAID WHAT IT WAITS ON IS NOT STARVED BY DURATION
    /// (backlog b461341d). All six cars adef5ddf's streak measured were
    /// honest waits on the world; with `waits_on` declared, a 96h streak
    /// is the world's — until the declared event is SEEN in the record
    /// while the probe still says not-yet, which is ours at once.
    #[test]
    fn a_declared_wait_is_the_worlds_until_its_event_is_seen() {
        let car = |branch: &str, seen_at: Option<&str>| {
            let mut attempt = json!({
                "at": "2026-09-19T11:00:00Z", "not_yet": true, "exit": 75, "probe": "true", "waits_on_exit": 1,
                (crate::car::NOT_YET_SINCE): "2026-09-15T11:00:00Z",
                (crate::car::NOT_YET_RUNS): 96,
            });
            if let Some(s) = seen_at {
                attempt[crate::car::WAITS_ON_SEEN_AT] = json!(s);
            }
            let md = observed_wait_fixture(json!({
                "branch": branch, "merged": true, "opened_at": "2026-09-15T10:00:00Z",
                "proof_probe": "true", "proof_attempt": attempt,
                (crate::car::WAITS_ON): {
                    "on": "a real Stripe sponsorship charge", "seen": "true",
                    (crate::car::WAITS_ON_OWNER): "world",
                },
            }));
            let j = job("ship-a-change", branch, JobStatus::Open, md);
            let s = vec![
                step(
                    &j,
                    "gate",
                    StepStatus::Completed,
                    Some("2026-09-15T06:00:00Z"),
                ),
                step(&j, "proven", StepStatus::Ready, None),
            ];
            (j, s)
        };
        let status = empty_status();
        let read = |cars: &[(Job, Vec<Step>)]| {
            let out = regions(&inputs(&status, &[], &[], cars, &[], Some(&[]), Some(&[])));
            by_name(&out, "shed").clone()
        };

        let shed = read(&[car("fix/declared", None)]);
        assert!(
            shed.why.contains("waiting on the world") && !shed.why.contains("ours to read"),
            "a declared wait not yet seen is the world's, at 96h: {}",
            shed.why
        );
        assert_eq!(shed.state, RegionState::Attention, "{}", shed.why);

        let shed = read(&[car("fix/contradicted", Some("2026-09-19T10:00:00Z"))]);
        assert!(
            shed.why.contains("ours to read")
                && shed.why.contains("fix/contradicted")
                && shed.why.contains("a real Stripe sponsorship charge"),
            "seen in the record, still not yet — ours, naming what it waited on: {}",
            shed.why
        );
    }

    /// A DECLARED WAIT WITH NO OBSERVER IS COUNTED, NOT SILENT (backlog
    /// e9b164a1). b461341d exempts a declared wait from the streak bound
    /// and hands its judgement to the `seen` check — so a declaration
    /// with `seen` null has handed it to nothing, and without this count
    /// it read exactly like an observed wait: "waiting on the world",
    /// forever. All six cars declared on 2026-09-23 were in that shape.
    #[test]
    fn a_declared_wait_with_no_seen_check_is_counted_as_ours() {
        let car = |branch: &str, seen: Option<&str>| {
            let md = json!({
                "branch": branch, "merged": true, "opened_at": "2026-09-15T10:00:00Z",
                "proof_probe": "true",
                "proof_attempt": {
                    "at": "2026-09-19T11:00:00Z", "not_yet": true, "exit": 75, "probe": "true", "waits_on_exit": 1,
                    (crate::car::NOT_YET_SINCE): "2026-09-15T11:00:00Z",
                    (crate::car::NOT_YET_RUNS): 96,
                },
                (crate::car::WAITS_ON): {
                    "on": "a real Stripe sponsorship charge", "seen": seen,
                    (crate::car::WAITS_ON_OWNER): "world",
                },
            });
            let j = job(
                "ship-a-change",
                branch,
                JobStatus::Open,
                observed_wait_fixture(md),
            );
            let s = vec![
                step(
                    &j,
                    "gate",
                    StepStatus::Completed,
                    Some("2026-09-15T06:00:00Z"),
                ),
                step(&j, "proven", StepStatus::Ready, None),
            ];
            (j, s)
        };
        let status = empty_status();
        let read = |cars: &[(Job, Vec<Step>)]| {
            let out = regions(&inputs(&status, &[], &[], cars, &[], Some(&[]), Some(&[])));
            by_name(&out, "shed").clone()
        };

        let shed = read(&[car("fix/unobserved", None)]);
        assert!(
            shed.why.contains("1 declared a wait with no seen check")
                && shed.why.contains("fix/unobserved")
                && !shed.why.contains("waiting on the world"),
            "a declaration nothing observes is ours, and counted: {}",
            shed.why
        );

        let shed = read(&[
            car("fix/unobserved", None),
            car("fix/observed", Some("true")),
        ]);
        assert!(
            shed.why.contains("1 declared a wait with no seen check")
                && shed.why.contains("the rest wait on their declared owner")
                && shed.why.contains("waiting on the world"),
            "an observed wait stays the world's beside it: {}",
            shed.why
        );

        let shed = read(&[car("fix/observed", Some("true"))]);
        assert!(
            !shed.why.contains("no seen check"),
            "an observed wait is not counted: {}",
            shed.why
        );
    }

    /// A NAMED PERSON'S ACT IS THEIRS WITH OR WITHOUT A PROBE (backlog
    /// 3881f5c9, fix shape (2)). Measured 2026-09-24 16:42Z: GET
    /// /api/yard/regions read the shed TROUBLED on exactly one car,
    /// fix/the-dev-door-maps-the-access-principal-to-root — no probe, a
    /// prose event, and a `waits_on` declaring `owner: emp-david` for
    /// the Access SSH CA ceremony. Its next move is David's, declared as
    /// data, and the shed called it ours because nothing observed it. A
    /// WORLD event still needs an observer to be the world's; an actor
    /// is its own. The control is the same car with its owner set to
    /// the world, which stays ours.
    #[test]
    fn a_declared_act_of_a_named_actor_is_theirs_even_with_no_probe_to_observe_it() {
        let car = |branch: &str, owner: &str, max: Value, probe: bool| {
            let mut md = json!({
                "branch": branch, "merged": true, "opened_at": "2026-09-15T10:00:00Z",
                (crate::car::WAITS_ON): {
                    "on": "the Access SSH CA ceremony",
                    "next_check_at": "2026-09-19T13:00:00Z",
                    (crate::car::WAITS_ON_OWNER): owner,
                    (crate::car::WAITS_ON_MAX_WAIT_HOURS): max,
                },
            });
            md["proof_event"] = json!("the Access SSH CA ceremony");
            if probe {
                md["proof_probe"] = json!("true");
                md["proof_attempt"] = json!({
                    "at": "2026-09-19T11:00:00Z", "not_yet": true, "exit": 75, "probe": "true",
                    (crate::car::NOT_YET_SINCE): "2026-09-15T11:00:00Z",
                    (crate::car::NOT_YET_RUNS): 96,
                });
            }
            let j = job("ship-a-change", branch, JobStatus::Open, md);
            let s = vec![
                step(
                    &j,
                    "gate",
                    StepStatus::Completed,
                    Some("2026-09-15T06:00:00Z"),
                ),
                {
                    let mut claim = step(&j, "proven", StepStatus::Active, None);
                    claim.assignee_id = Some("emp-david".into());
                    claim
                },
            ];
            (j, s)
        };
        let status = empty_status();
        let read = |cars: &[(Job, Vec<Step>)]| {
            let out = regions(&inputs(&status, &[], &[], cars, &[], Some(&[]), Some(&[])));
            by_name(&out, "shed").clone()
        };

        // The live shape: prose event, no probe, David's act.
        let shed = read(&[car("fix/dev-door", "emp-david", Value::Null, false)]);
        assert_eq!(shed.state, RegionState::Attention, "{}", shed.why);
        assert_eq!(shed.kpi[0].value, Some(0.0), "{}", shed.why);
        assert!(
            shed.why
                .contains("waiting on emp-david: the Access SSH CA ceremony (fix/dev-door)")
                && !shed.why.contains("only prose names"),
            "shown as waiting on its owner, not as ours: {}",
            shed.why
        );

        // The same act behind a probe that says not yet, no seen check.
        let shed = read(&[car("fix/probed", "emp-david", Value::Null, true)]);
        assert_eq!(shed.state, RegionState::Attention, "{}", shed.why);
        assert!(!shed.why.contains("no seen check"), "{}", shed.why);

        // CONTROL: the world's event with nothing observing it is ours,
        // in both shapes.
        let shed = read(&[car("fix/world-prose", "world", Value::Null, false)]);
        assert_eq!(shed.state, RegionState::Troubled, "{}", shed.why);
        assert!(shed.why.contains("only prose names"), "{}", shed.why);
        let shed = read(&[car("fix/world-probed", "world", Value::Null, true)]);
        assert_eq!(shed.state, RegionState::Troubled, "{}", shed.why);
        assert!(shed.why.contains("no seen check"), "{}", shed.why);

        // PATIENCE STILL BINDS: 98h open against the 48h David's car
        // declared is ours again.
        let shed = read(&[car("fix/late", "emp-david", json!(48), false)]);
        assert_eq!(shed.state, RegionState::Troubled, "{}", shed.why);
        assert!(
            shed.why.contains("past the max wait they declared") && shed.why.contains("fix/late"),
            "{}",
            shed.why
        );
    }
}
