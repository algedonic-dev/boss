//! A seat asks the factory for a check, and a program that already has
//! the power creates it (item 7bfa8db1; design a58f8eab Q1, emp-david
//! 2026-12-17, option A: "the seat files a signed request through the jobs
//! API, and a program that already has the power creates the job from the
//! definition on main. The seat never holds a cluster key").
//!
//! THIS MODULE DECIDES AND DOES NOTHING. It holds what a seat may ask for
//! ([`Request`]), the write that files it ([`file`]) and the judgement of
//! the program that answers ([`plan`]). It reads no cluster and no forge:
//! what was read is handed in, and a read that failed is handed in as one.
//! The conductor calls it (boss-cli's train/check_line.rs), and `boss check
//! <branch> --ask` files a request and reads what became of it (boss-cli's
//! check_ask.rs).
//!
//! WHAT A SEAT CHOOSES: a branch at one exact head, for its own run, and
//! which of the two checks there are ([`Check`]). The record carries those,
//! plus who asked and the command's id, which are how the server's receipt
//! of the write is found. It has no field for
//! a Job, an image, a command, a mount or an environment, and a record
//! with any other field is refused, never trimmed ([`Request`] denies
//! unknown fields). The crates are not asked for either: they are read off
//! the branch's own diff ([`crates_changed`]).
//!
//! THE CHOICE IS LEFT OUT OF A RECORD THAT ASKS FOR TESTS. The verb and the
//! conductor come out of one build and are not rolled in one act, and a
//! conductor built before the choice refuses a field it does not know. So a
//! request for tests stays the record it was, and that conductor answers
//! it. One for a pre-flight it refuses, and runs nothing in its place.
//!
//! WHO ASKED IS THE SERVER'S WORD. The request is written through the
//! conditional metadata door, which retains a receipt of the exact patch
//! and of the actor the server resolved for the caller. That actor is the
//! `X-Boss-User` a caller holding the estate's machine token named, so the
//! receipt says whom the write was signed as, and no credential of one
//! seat's own stands behind it yet. [`plan`] believes the receipt and
//! never the record: anyone who may update the run can write the key
//! through the plain merge door, and such a record has no receipt. The run
//! must be open with its `building` step active and held by that actor.
//! The server checks neither of those two, so a program that creates a
//! check without asking here has no such fence.
//!
//! ONE JOB PER REQUEST. The Job's name is made of the request's id, so a
//! repeated pass, a restarted conductor and a create whose answer was lost
//! all meet the same name. The Job outlives its end by a day
//! (check-lane.yaml, `ttlSecondsAfterFinished`) and a request is refused
//! once it is older than [`GOOD_FOR`], so a Job made for a request that can
//! still be answered is always there to be seen.
//!
//! A CREATE IS ON RECORD BEFORE IT IS SENT, AND IS SENT ONCE (review
//! d196f135 F1). [`attempt`] writes it down under an id made of the request
//! ([`attempt_id`]), so the server lands one per request, and only the
//! program whose own `sender` it holds may send. A request with an attempt
//! and no answer is never created again: its Job is looked for, and once
//! [`CREATE_SETTLES`] has passed with no Job there, its answer is
//! [`CheckOutcome::Unknown`]. No refusal is claimed that nobody recorded.
//!
//! A BUILD MAY END BEFORE THE LANE GETS TO ITS REQUEST. That is
//! [`CheckOutcome::Overtaken`], with the reason it waited, and no refusal:
//! the seat was allowed to ask (a35c0906).
//!
//! AN UNREADABLE ANSWER CREATES NOTHING, and says so ([`Verdict::Wait`]);
//! the next pass asks again.
//!
//! AN ANSWER IS FINAL, AND THE RECORD THAT SAYS SO CANNOT BE EDITED
//! (ac55aba2). [`Answer`] is written on the run, with a refusal's reason,
//! for the seat to read, and whoever may update the run may null it or
//! write over it. So it is written through the conditional door too
//! ([`write`]), under an id made of the request itself ([`answer_id`]), and
//! the server's receipt of that write outlives the answer. A request whose
//! answer has a receipt is never judged again, and the door lands one
//! answer per request however often it is sent. What can still be written
//! by hand is a false answer. It stops a request the server's receipts
//! say nothing of yet, and creates nothing; it does not stop the collection
//! of a Job they say was created (review aed2a70c).
//!
//! WHAT IS STILL OWED IS READ OFF THE RECEIPTS TOO (review 3a36bbc6 F2).
//! A request whose answer's receipt says its Job was created has that
//! Job's result collected, and one whose end has a receipt ([`ended_id`])
//! is done, whatever the run's copy says ([`kept`]).

use std::collections::{BTreeMap, BTreeSet};

use boss_core::job::{Job, JobId, JobStatus, Step, StepStatus, canonical_json_bytes};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::agent_budget::RUN_KIND;
use crate::car_release::BUILDING_SLUG;
use crate::conditional_metadata::{Command, Expected, Receipt};

/// The run metadata key a request is filed under: one per run, replaced by
/// the next, so the record does not grow with the number of checks.
pub const KEY: &str = "check_request";
/// The run metadata key its [`Answer`] is written under, the same.
pub const ANSWER_KEY: &str = "check_request_answer";
/// The run metadata key the create of its Job is on record under, the
/// same: written before the create is sent ([`attempt`]).
pub const ATTEMPT_KEY: &str = "check_request_attempt";
/// The first observed wait for the standing request. It is diagnostic only
/// and never authorizes a create or counts as an answer.
pub const WAIT_KEY: &str = "check_request_wait";
/// The run metadata key the result of its Job is written under, the same. It
/// is never `check_receipt`, which is the run's own `boss check`'s: a
/// request's result may be written long after it was read, and would replace
/// a newer one there (review b675eeba F4).
pub const RESULT_KEY: &str = "check_request_result";
/// The shape [`file`] writes.
pub const SCHEMA: u32 = 1;
/// A check Job's name is this prefix and a uuid's 32 digits, whoever
/// created it.
pub const JOB_PREFIX: &str = "check-lane-";
/// How long a request waits for the lane before it is refused: three of
/// the lane's longest checks. It must stay under the day an ended Job is
/// kept, or an old request could be answered with a second Job.
pub const GOOD_FOR: TimeDelta = TimeDelta::hours(6);
/// How long after its [`attempt`] a create may still make its Job: past the
/// four minutes a pass of the check line may take, the half minute its client
/// may, and the minute the API server gives one write. A Job that is not
/// there by then was not made, or is gone again.
pub const CREATE_SETTLES: TimeDelta = TimeDelta::minutes(10);
/// The longest actor the receipt read takes (`read_conditional_metadata_receipt`
/// in http/jobs.rs reads this). A longer `asked_by` could never be vouched
/// for, so it is refused and not waited on.
pub const ACTOR_MAX: usize = 256;
/// The longest reason written on a run. A parse error quotes the record.
const WHY_MAX: usize = 600;

/// Which check a request asks the lane for. [`Self::Tests`] is the one there
/// was before there was a choice, so a request or a result that names none
/// is that one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Check {
    /// `cargo test -p` of each crate the branch changed.
    #[default]
    Tests,
    /// `infra/gate.sh --lint` over the branch, the builder's pre-flight.
    PreFlight,
}

impl Check {
    /// Its one spelling: on the record, in the Job and in the result.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tests => "tests",
            Self::PreFlight => "pre-flight",
        }
    }

    /// Which check `result` says it is of, and `None` for one this does not
    /// know. A lane built before the choice names none, and ran tests.
    pub fn of(result: &Value) -> Option<Self> {
        match result.get("check") {
            None => Some(Self::Tests),
            Some(named) => serde_json::from_value(named.clone()).ok(),
        }
    }

    fn is_tests(&self) -> bool {
        *self == Self::Tests
    }
}

/// What a seat asks for. The whole of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: u32,
    /// The conditional command that filed it, and so the Job's name.
    pub id: Uuid,
    /// The actor whose receipt vouches for it, as the server resolved it.
    pub asked_by: String,
    /// The run it is for, which is the packet it stands on.
    pub run: Uuid,
    pub branch: String,
    /// The branch's head as the seat pushed it, all 40 digits.
    pub head: String,
    /// Which check, written only when it is not the tests: a conductor
    /// built before the choice refuses the field.
    #[serde(default, skip_serializing_if = "Check::is_tests")]
    pub check: Check,
}

impl Request {
    /// The stored record as a request, or why it is not one.
    pub fn read(stored: &Value) -> Result<Self, String> {
        let request: Self = serde_json::from_value(stored.clone()).map_err(|error| {
            format!(
                "a check request names a branch, its head, its run and which check, and nothing \
                 else: {error}"
            )
        })?;
        request.validate()?;
        Ok(request)
    }

    fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!(
                "check request schema {} is not {SCHEMA}",
                self.schema
            ));
        }
        if self.id.is_nil() || self.run.is_nil() || self.asked_by.trim().is_empty() {
            return Err("a check request names its id, its run and who asks".into());
        }
        if self.asked_by.len() > ACTOR_MAX {
            return Err(format!(
                "who asks is {} bytes, and the longest actor a receipt is read for is {ACTOR_MAX}",
                self.asked_by.len()
            ));
        }
        if !valid_branch(&self.branch) {
            return Err(format!(
                "{:?} is not a branch name the lane carries",
                self.branch
            ));
        }
        if !full_head(&self.head) {
            return Err(format!("{:?} is not a whole commit id", self.head));
        }
        Ok(())
    }

    /// The one name a Job for this request can have.
    pub fn job_name(&self) -> String {
        format!("{JOB_PREFIX}{}", self.id.simple())
    }
}

/// The conditional command that files `request` on a run whose metadata
/// reads `on` now. It lands only while the key still reads so: of two
/// requests filed at once, the second is told the first is there.
pub fn file(request: &Request, on: &Value) -> Result<Command, String> {
    request.validate()?;
    let value = serde_json::to_value(request).map_err(|error| error.to_string())?;
    Ok(Command {
        contract_version: 2,
        idempotency_key: request.id,
        expected: BTreeMap::from([(KEY.to_string(), as_read(on, KEY))]),
        patch: Map::from_iter([(KEY.to_string(), value)]),
        immutable_keys: vec![],
        guarded_keys: vec![],
        expected_step: None,
    })
}

/// A branch name safe to carry into the Job: git ref characters only, so
/// it can neither break the YAML it is quoted in nor reach a shell as
/// anything but one word. Refused, never sanitized: a check of a different
/// branch than the one asked for is a wrong receipt.
pub fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 200
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.ends_with(".lock")
}

/// A crate name as cargo spells one.
pub fn valid_crate(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !name.starts_with('-')
}

/// A whole commit id, spelled the one way git prints it.
fn full_head(head: &str) -> bool {
    head.len() == 40
        && head
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The branch as the forge holds it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub head: String,
    /// The paths that differ between the merge-base with main and `head`.
    pub changed: Vec<String>,
    /// Every path of a `Cargo.toml` at `head`.
    pub manifests: BTreeSet<String>,
}

/// The crates a diff changed, off `crates/<tier>/<name>/`, the layout
/// infra/gate.sh reads a crate's name from. A crate the branch deleted is
/// left out: cargo has no such package. A path outside `crates/` names no
/// crate, so this is narrower than a gate's scope, which is why a check is
/// never a gate.
pub fn crates_changed(source: &Source) -> Vec<String> {
    source
        .changed
        .iter()
        .filter_map(|path| {
            let mut parts = path.strip_prefix("crates/")?.splitn(3, '/');
            let (tier, name, _) = (parts.next()?, parts.next()?, parts.next()?);
            let stands = source
                .manifests
                .contains(&format!("crates/{tier}/{name}/Cargo.toml"));
            (stands && valid_crate(name)).then(|| name.to_string())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// One check Job as the cluster lists it, whoever created it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenJob {
    pub name: String,
    /// The cluster's id of this one Job. Its name can be given to another
    /// once it is gone, and this cannot. Empty when the list named none.
    pub uid: String,
    /// Not ended: it has the lane, or is waiting for it.
    pub live: bool,
    /// The run and branch its annotations name.
    pub run: String,
    pub branch: String,
}

/// One run that carries a request, and what was read about it. `Err` is a
/// read that failed, with why, and is never an absence.
pub struct Asked {
    pub run: Job,
    /// The run's own steps, read with it.
    pub steps: Vec<Step>,
    /// The server's receipt for the record's `asked_by` and `id`; `None`
    /// when the server answered that it holds none.
    pub receipt: Result<Option<Receipt>, String>,
    /// The server's receipt of the answer already given to this request,
    /// read under the answering program's own actor and [`answer_id`].
    pub answered: Result<Option<Receipt>, String>,
    /// The server's receipt of the create already on record for this
    /// request, read before the Jobs were, the same way by [`attempt_id`].
    pub attempted: Result<Option<Receipt>, String>,
    /// The branch at the forge; `None` when the forge has no such branch.
    pub source: Result<Option<Source>, String>,
}

/// What is written on the run under [`ANSWER_KEY`]. It names the request by
/// the digest of the whole stored record, so one that cannot be read can
/// still be answered once, and a new request is not taken for answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub request_sha256: String,
    #[serde(flatten)]
    pub outcome: CheckOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum CheckOutcome {
    /// This Job is the request's, and its result is still owed.
    Created {
        job: String,
    },
    /// The Job ended and what it said is on the run, or it was withdrawn
    /// with nothing judged and why is there.
    Ended {
        job: String,
    },
    Refused {
        why: String,
    },
    /// The asker's build ended while this request waited, so nothing was made
    /// for it and nobody is left to use the result (a35c0906).
    Overtaken {
        why: String,
    },
    /// The create of this Job was on record as sent, what came of it was
    /// not, and the Job is not there. It says neither made nor refused.
    Unknown {
        job: String,
        why: String,
    },
}

/// What to do about one run's request in this pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Put its [`attempt`] on record, create this Job from main's
    /// definition, then write what came of it. At most one a pass.
    Create {
        job: String,
        request: Request,
        crates: Vec<String>,
    },
    /// Write this answer; create nothing.
    Write(Answer),
    /// No attempt or answer is written and nothing is created; the next
    /// pass asks again. The conductor may keep a diagnostic observation.
    Wait(String),
    /// The run carries no request, or its request has its answer.
    Nothing,
}

/// The answer to the request `stored`.
pub fn answer(stored: &Value, outcome: CheckOutcome) -> Answer {
    let bounded = |why: String| why.chars().take(WHY_MAX).collect();
    let outcome = match outcome {
        CheckOutcome::Refused { why } => CheckOutcome::Refused { why: bounded(why) },
        CheckOutcome::Overtaken { why } => CheckOutcome::Overtaken { why: bounded(why) },
        with_job => with_job,
    };
    Answer {
        request_sha256: digest(stored),
        outcome,
    }
}

/// The id of the one command that answers the request `stored`, and so the
/// id its receipt is found by whatever the run says since.
pub fn answer_id(stored: &Value) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("{ANSWER_KEY}:{}", digest(stored)).as_bytes(),
    )
}

/// What is written on the run under [`ATTEMPT_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Attempt {
    request_sha256: String,
    job: String,
    /// The one pass that may send it. Two that try at once file two
    /// commands under one id, and the server takes the first.
    sender: Uuid,
}

/// The id of the one command that puts the create for the request `stored`
/// on record, and so the id its receipt is found by.
pub fn attempt_id(stored: &Value) -> Uuid {
    Uuid::new_v5(&answer_id(stored), b"attempt")
}

/// The conditional command that puts the create of `job` on record, for a
/// run whose metadata reads `on` now. It lands while the request still
/// stands unanswered, and once: the caller may send its create only on a
/// receipt of this very command, `sender` included.
pub fn attempt(job: &str, sender: Uuid, on: &Value) -> Result<Command, String> {
    let stored = on.get(KEY).unwrap_or(&Value::Null);
    let value = serde_json::to_value(Attempt {
        request_sha256: digest(stored),
        job: job.into(),
        sender,
    })
    .map_err(|error| error.to_string())?;
    Ok(Command {
        contract_version: 2,
        idempotency_key: attempt_id(stored),
        expected: [KEY, ANSWER_KEY, ATTEMPT_KEY]
            .map(|key| (key.to_string(), as_read(on, key)))
            .into(),
        patch: Map::from_iter([(ATTEMPT_KEY.to_string(), value)]),
        immutable_keys: vec![],
        guarded_keys: vec![],
        expected_step: None,
    })
}

/// The conditional command that writes `answer` on a run whose metadata
/// reads `on` now. It lands only while the request it answers still stands
/// and no other answer was written since, and once.
pub fn write(answer: &Answer, on: &Value) -> Result<Command, String> {
    let stored = on.get(KEY).unwrap_or(&Value::Null);
    if answer.request_sha256 != digest(stored) {
        return Err("the answer is for another request than the one on the run".into());
    }
    let value = serde_json::to_value(answer).map_err(|error| error.to_string())?;
    Ok(Command {
        contract_version: 2,
        idempotency_key: answer_id(stored),
        expected: [KEY, ANSWER_KEY]
            .map(|key| (key.to_string(), as_read(on, key)))
            .into(),
        patch: Map::from_iter([(ANSWER_KEY.to_string(), value)]),
        immutable_keys: vec![],
        guarded_keys: vec![],
        expected_step: None,
    })
}

/// The answer the run `on` holds to the request that stands on it; `None`
/// for a run with no request, or one whose answer is another request's or
/// cannot be read.
pub fn given(on: &Value) -> Option<Answer> {
    let stored = on.get(KEY).filter(|stored| !stored.is_null())?;
    let written: Answer = serde_json::from_value(on.get(ANSWER_KEY)?.clone()).ok()?;
    (written.request_sha256 == digest(stored)).then_some(written)
}

/// Keep one observed wait per request. A repeated poll leaves the first
/// observation on record. A replacement request can replace it, while a
/// concurrent request, attempt or answer invalidates the write.
pub fn record_wait(on: &Value, now: DateTime<Utc>, why: &str) -> Option<Command> {
    let stored = on.get(KEY).filter(|stored| !stored.is_null())?;
    let request_sha256 = digest(stored);
    if on[WAIT_KEY]["request_sha256"].as_str() == Some(request_sha256.as_str()) {
        return None;
    }
    let value = serde_json::json!({
        "request_sha256": request_sha256,
        "observed_at": now,
        "why": why.chars().take(WHY_MAX).collect::<String>(),
    });
    Some(Command {
        contract_version: 2,
        idempotency_key: Uuid::new_v5(&answer_id(stored), b"first-wait"),
        expected: [KEY, ANSWER_KEY, ATTEMPT_KEY, WAIT_KEY]
            .map(|key| (key.to_string(), as_read(on, key)))
            .into(),
        patch: Map::from_iter([(WAIT_KEY.to_string(), value)]),
        immutable_keys: vec![],
        guarded_keys: vec![],
        expected_step: None,
    })
}

/// The conditional command that records how `job`, the standing request's,
/// ended: `results` beside the answer turned to [`CheckOutcome::Ended`], in
/// one write, so a result is collected once. The caller files it under
/// [`RESULT_KEY`], so no other check's result is written over by it.
pub fn end(on: &Value, job: &str, results: Map<String, Value>) -> Result<Command, String> {
    let stored = on.get(KEY).unwrap_or(&Value::Null);
    let ended = answer(stored, CheckOutcome::Ended { job: job.into() });
    let mut command = write(&ended, on)?;
    command.idempotency_key = ended_id(stored);
    command.patch.extend(results);
    Ok(command)
}

/// The id of the one command that records how the request `stored`'s Job
/// ended ([`end`]), and so the id its receipt is found by.
pub fn ended_id(stored: &Value) -> Uuid {
    Uuid::new_v5(&answer_id(stored), b"ended")
}

/// The answer the server's `receipt` of the command `id` wrote for the
/// request standing on `run`, whatever the run says since; `None` when the
/// receipt is of another run, command or request (review 3a36bbc6 F2: the
/// run's copy can be taken off it, and the receipt is the record). A
/// Created answer is kept only when it names that request's own Job.
pub fn kept(run: &Job, receipt: &Receipt, id: Uuid) -> Option<Answer> {
    let stored = run.metadata.get(KEY).filter(|stored| !stored.is_null())?;
    if receipt.job_id != run.id || receipt.command.idempotency_key != id {
        return None;
    }
    let written = receipt.command.patch.get(ANSWER_KEY)?.clone();
    let written: Answer = serde_json::from_value(written).ok()?;
    if written.request_sha256 != digest(stored) {
        return None;
    }
    match &written.outcome {
        CheckOutcome::Created { job }
        | CheckOutcome::Ended { job }
        | CheckOutcome::Unknown { job, .. } => {
            let own = Request::read(stored).ok()?.job_name();
            (*job == own).then_some(written)
        }
        CheckOutcome::Refused { .. } | CheckOutcome::Overtaken { .. } => Some(written),
    }
}

/// `key` as `on` holds it, for a command's precondition.
fn as_read(on: &Value, key: &str) -> Expected {
    Expected {
        present: on.get(key).is_some(),
        value: on.get(key).cloned().unwrap_or(Value::Null),
    }
}

fn digest(stored: &Value) -> String {
    boss_core::evidence::sha256_hex(&canonical_json_bytes(stored))
}

/// PURE: one verdict per run, in the order given. `jobs` is the list of
/// every check Job in the lane's namespace, whole, or why it is not known.
/// The oldest request that may have the lane is the one that gets it.
pub fn plan(
    asked: &[Asked],
    jobs: &Result<Vec<SeenJob>, String>,
    now: DateTime<Utc>,
) -> Vec<(JobId, Verdict)> {
    let judged: Vec<(Verdict, Option<DateTime<Utc>>)> = asked
        .iter()
        .map(|asked| {
            let at = asked.receipt.as_ref().ok().and_then(Option::as_ref);
            (
                judge(asked, jobs, now),
                at.map(|receipt| receipt.applied_at),
            )
        })
        .collect();
    let first = judged
        .iter()
        .enumerate()
        .filter_map(|(index, (verdict, at))| match verdict {
            Verdict::Create { request, .. } => Some((*at, request.id, index)),
            _ => None,
        })
        .min()
        .map(|(_, _, index)| index);
    let holder = jobs
        .as_ref()
        .ok()
        .and_then(|jobs| jobs.iter().find(|job| job.live));
    asked
        .iter()
        .zip(judged)
        .enumerate()
        .map(|(index, (asked, (verdict, _)))| {
            let verdict = match (verdict, holder) {
                (Verdict::Create { .. }, Some(holder)) => Verdict::Wait(format!(
                    "the check lane is taken by {} for {}",
                    holder.name, holder.branch
                )),
                (Verdict::Create { .. }, None) if Some(index) != first => {
                    Verdict::Wait("an older request has the check lane first".into())
                }
                (verdict, _) => verdict,
            };
            (asked.run.id, verdict)
        })
        .collect()
}

/// One request on its own, as if the lane were free.
fn judge(asked: &Asked, jobs: &Result<Vec<SeenJob>, String>, now: DateTime<Utc>) -> Verdict {
    let metadata = &asked.run.metadata;
    let Some(stored) = metadata.get(KEY).filter(|stored| !stored.is_null()) else {
        return Verdict::Nothing;
    };
    // Whether its create was sent outranks what the run says of it: a
    // final answer written there by hand leaves a Job nobody collects.
    let sent = match &asked.attempted {
        Ok(None) => None,
        Ok(Some(receipt)) if tried(receipt, &asked.run, stored) => Some(receipt.applied_at),
        Ok(Some(_)) => {
            return Verdict::Wait(
                "the receipt read for this request's create is of another write, so whether it \
                 was sent is unknown"
                    .into(),
            );
        }
        Err(why) => {
            return Verdict::Wait(format!(
                "whether this request's create was sent before was not read: {why}"
            ));
        }
    };
    match metadata
        .get(ANSWER_KEY)
        .filter(|answer| sent.is_none() && !answer.is_null())
    {
        None => {}
        Some(written) => match serde_json::from_value::<Answer>(written.clone()) {
            Ok(written) if written.request_sha256 == digest(stored) => return Verdict::Nothing,
            Ok(_) => {}
            Err(error) => {
                return Verdict::Wait(format!(
                    "the run's `{ANSWER_KEY}` cannot be read, so whether this request has its \
                     answer is unknown: {error}"
                ));
            }
        },
    }
    // The run no longer says it was answered, and the run can be edited.
    match &asked.answered {
        Ok(None) => {}
        Ok(Some(receipt)) if answers(receipt, &asked.run, stored) => return Verdict::Nothing,
        Ok(Some(_)) => {
            return Verdict::Wait(
                "the receipt read for this request's answer is of another write, so whether it \
                 has its answer is unknown"
                    .into(),
            );
        }
        Err(why) => {
            return Verdict::Wait(format!(
                "whether this request was answered before was not read: {why}"
            ));
        }
    }
    let refuse = |why: String| Verdict::Write(answer(stored, CheckOutcome::Refused { why }));
    let request = match Request::read(stored) {
        Ok(request) => request,
        Err(why) => return refuse(why),
    };
    let receipt = match &asked.receipt {
        Ok(Some(receipt)) => receipt,
        Ok(None) => {
            return refuse(format!(
                "the server holds no receipt of this request from {}, so who asked is not known; \
                 file it through the conditional metadata door",
                request.asked_by
            ));
        }
        Err(why) => return Verdict::Wait(format!("the request's receipt was not read: {why}")),
    };
    if let Err(why) = vouched(&asked.run, &request, stored, receipt) {
        return refuse(why);
    }

    // Before anything else is asked of it: a Job already made for this
    // request is its answer, whatever has changed since.
    let jobs = match jobs {
        Ok(jobs) => jobs,
        Err(why) => return Verdict::Wait(format!("the check Jobs were not read: {why}")),
    };
    let job = request.job_name();
    if let Some(seen) = jobs.iter().find(|seen| seen.name == job) {
        if seen.run != request.run.to_string() || seen.branch != request.branch {
            return refuse(format!(
                "Job {job} is there and is for run {} and branch {}, not this request",
                seen.run, seen.branch
            ));
        }
        return Verdict::Write(answer(stored, CheckOutcome::Created { job }));
    }

    // Its create was sent and its Job is not there. Nothing below may
    // answer it: each would say it was refused, or send it again.
    if let Some(at) = sent {
        let sent = format!(
            "the create of Job {job} was put on record at {} and what came of it was not",
            at.to_rfc3339()
        );
        if now.signed_duration_since(at) < CREATE_SETTLES {
            return Verdict::Wait(format!("{sent}; the Job is not there yet"));
        }
        let why = format!(
            "{sent}, and the Job is not there: it was never made, or it is gone. It is not sent \
             again; ask again if the check is still wanted"
        );
        return Verdict::Write(answer(stored, CheckOutcome::Unknown { job, why }));
    }

    if let Err(why) = may_ask(&asked.run, &asked.steps, &receipt.actor) {
        return match overtaken(asked, stored, receipt) {
            Some(why) => Verdict::Write(answer(stored, CheckOutcome::Overtaken { why })),
            None => refuse(why),
        };
    }
    if now.signed_duration_since(receipt.applied_at) > GOOD_FOR {
        return refuse(format!(
            "asked at {} and not answered within {} hours; ask again if the check is still wanted",
            receipt.applied_at.to_rfc3339(),
            GOOD_FOR.num_hours()
        ));
    }
    let source = match &asked.source {
        Ok(Some(source)) => source,
        Ok(None) => return refuse(format!("the forge has no branch {}", request.branch)),
        Err(why) => return Verdict::Wait(format!("{} was not read: {why}", request.branch)),
    };
    if source.head != request.head {
        return refuse(format!(
            "{} is at {} and the check was asked for {}",
            request.branch, source.head, request.head
        ));
    }
    // A pre-flight reads its own scope off the tree, and has lints to run
    // on a branch that changes no crate.
    let crates = match request.check {
        Check::PreFlight => Vec::new(),
        Check::Tests => crates_changed(source),
    };
    if request.check == Check::Tests && crates.is_empty() {
        return refuse(format!(
            "{} changes no crate under crates/, so there is nothing for the lane to test",
            request.branch
        ));
    }
    Verdict::Create {
        job,
        request,
        crates,
    }
}

/// Why the request `stored` was overtaken: the build its asker was working
/// when it asked is over. It holds the first reason the request waited, when
/// this request has one on record. `None` when no such build ended.
fn overtaken(asked: &Asked, stored: &Value, receipt: &Receipt) -> Option<String> {
    let ended = asked
        .steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
        .filter(|step| step.status == StepStatus::Completed)
        .filter(|step| step.assignee_id.as_deref() == Some(receipt.actor.as_str()))
        .and_then(|step| step.completed_at)
        .filter(|ended| asked.run.kind == RUN_KIND && *ended >= receipt.applied_at)?;
    let noted = &asked.run.metadata[WAIT_KEY];
    let waited = noted["why"]
        .as_str()
        .filter(|_| noted["request_sha256"].as_str() == Some(digest(stored).as_str()))
        .map_or_else(
            || "why it waited is not on record".to_string(),
            |why| format!("it first waited because {why}"),
        );
    Some(format!(
        "the build that asked at {} ended at {} before the lane started its check, so nothing \
         was judged; {waited}",
        receipt.applied_at.to_rfc3339(),
        ended.to_rfc3339()
    ))
}

/// Is `receipt` the server's, of the answer to the request `stored` on `run`?
fn answers(receipt: &Receipt, run: &Job, stored: &Value) -> bool {
    receipt.job_id == run.id
        && receipt.command.idempotency_key == answer_id(stored)
        && receipt
            .command
            .patch
            .get(ANSWER_KEY)
            .and_then(|written| serde_json::from_value::<Answer>(written.clone()).ok())
            .is_some_and(|written| written.request_sha256 == digest(stored))
}

/// Is `receipt` the server's, of the create for the request `stored` on
/// `run`?
fn tried(receipt: &Receipt, run: &Job, stored: &Value) -> bool {
    receipt.job_id == run.id
        && receipt.command.idempotency_key == attempt_id(stored)
        && receipt
            .command
            .patch
            .get(ATTEMPT_KEY)
            .and_then(|written| serde_json::from_value::<Attempt>(written.clone()).ok())
            .is_some_and(|written| written.request_sha256 == digest(stored))
}

/// Does the server's receipt vouch for exactly this record, on this run?
fn vouched(run: &Job, request: &Request, stored: &Value, receipt: &Receipt) -> Result<(), String> {
    if request.run.to_string() != run.id.to_string() {
        return Err(format!(
            "the request is for run {} and stands on {}",
            request.run, run.id
        ));
    }
    if receipt.job_id != run.id
        || receipt.actor != request.asked_by
        || receipt.command.idempotency_key != request.id
        || receipt.command.patch.get(KEY) != Some(stored)
    {
        return Err(
            "the server's receipt is for another request, so this record is not what was asked"
                .into(),
        );
    }
    Ok(())
}

/// Is `run` open, and is it `actor` who is working it now? The one rule of
/// who may ask: [`plan`] judges a filed request by it, and the verb that
/// files one judges its own caller by it first.
pub fn may_ask(run: &Job, steps: &[Step], actor: &str) -> Result<(), String> {
    if run.kind != RUN_KIND {
        return Err(format!("{} is a {}, not an agent run", run.id, run.kind));
    }
    if run.status != JobStatus::Open {
        return Err(format!("run {} is not open", run.id));
    }
    let working = steps
        .iter()
        .find(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
        .filter(|step| step.status == StepStatus::Active);
    match working.map(|step| step.assignee_id.as_deref()) {
        Some(Some(holder)) if holder == actor => Ok(()),
        Some(holder) => Err(format!(
            "{actor} asked, and run {} is worked by {}",
            run.id,
            holder.unwrap_or("nobody")
        )),
        None => Err(format!(
            "run {} is not being worked: its {BUILDING_SLUG} step is not active",
            run.id
        )),
    }
}

#[cfg(test)]
mod tests;
