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
//! Nothing calls it yet. `boss check --ask` and the conductor's pass are
//! the next car of 7bfa8db1.
//!
//! WHAT A SEAT CHOOSES: a branch at one exact head, for its own run. The
//! record carries those three, plus who asked and the command's id, which
//! are how the server's receipt of the write is found. It has no field for
//! a Job, an image, a command, a mount or an environment, and a record
//! with any other field is refused, never trimmed ([`Request`] denies
//! unknown fields). The crates are not asked for either: they are read off
//! the branch's own diff ([`crates_changed`]).
//!
//! WHO ASKED IS THE SERVER'S WORD. The request is written through the
//! conditional metadata door, which retains a receipt naming the actor it
//! authenticated and the exact patch. [`plan`] believes the receipt and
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
//! AN UNREADABLE ANSWER CREATES NOTHING, and says so ([`Verdict::Wait`]);
//! the next pass asks again. A refusal is final for that request and is
//! written on it with its reason ([`Answer`]).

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
/// The shape [`file`] writes.
pub const SCHEMA: u32 = 1;
/// A check Job's name is this prefix and a uuid's 32 digits, whoever
/// created it.
pub const JOB_PREFIX: &str = "check-lane-";
/// How long a request waits for the lane before it is refused: three of
/// the lane's longest checks. It must stay under the day an ended Job is
/// kept, or an old request could be answered with a second Job.
pub const GOOD_FOR: TimeDelta = TimeDelta::hours(6);
/// The longest reason written on a run. A parse error quotes the record.
const WHY_MAX: usize = 600;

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
}

impl Request {
    /// The stored record as a request, or why it is not one.
    pub fn read(stored: &Value) -> Result<Self, String> {
        let request: Self = serde_json::from_value(stored.clone()).map_err(|error| {
            format!(
                "a check request names a branch, its head and its run, and nothing else: {error}"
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
    let stood = on.get(KEY);
    Ok(Command {
        contract_version: 2,
        idempotency_key: request.id,
        expected: BTreeMap::from([(
            KEY.to_string(),
            Expected {
                present: stood.is_some(),
                value: stood.cloned().unwrap_or(Value::Null),
            },
        )]),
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
    /// This Job is the request's.
    Created {
        job: String,
    },
    Refused {
        why: String,
    },
}

/// What to do about one run's request in this pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Create this Job from main's definition, then write
    /// [`CheckOutcome::Created`]. At most one a pass.
    Create {
        job: String,
        request: Request,
        crates: Vec<String>,
    },
    /// Write this answer; create nothing.
    Write(Answer),
    /// Nothing is written and nothing created; the next pass asks again.
    Wait(String),
    /// The run carries no request, or its request has its answer.
    Nothing,
}

/// The answer to the request `stored`.
pub fn answer(stored: &Value, outcome: CheckOutcome) -> Answer {
    let outcome = match outcome {
        CheckOutcome::Refused { why } => CheckOutcome::Refused {
            why: why.chars().take(WHY_MAX).collect(),
        },
        created => created,
    };
    Answer {
        request_sha256: digest(stored),
        outcome,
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
    match metadata.get(ANSWER_KEY).filter(|answer| !answer.is_null()) {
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

    if let Err(why) = may_ask(&asked.run, &asked.steps, &receipt.actor) {
        return refuse(why);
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
    let crates = crates_changed(source);
    if crates.is_empty() {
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

/// Is `run` open, and is it `actor` who is working it now?
fn may_ask(run: &Job, steps: &[Step], actor: &str) -> Result<(), String> {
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
