//! `POST /api/jobs/{id}/release` — release a car held for its review, on
//! that review's verdict (backlog ed8e5c85). This is the ONE door.
//! `boss release <car> --review <run>` calls it, and so does the yard's
//! Release control. The rule is [`crate::car_release::judge`], the code
//! `boss-cli` ran alone until now. The write goes through the step
//! metadata merge handler ([`patch_step_metadata`]), so the
//! release passes the same policy, scope, signer and terminal-step checks
//! as any other write to the judged step. It is one body: `{hold: null,
//! release: record}`, as `boss release` always wrote it.
//!
//! Body: [`crate::car_release::ReleaseAsk`]. Answers 200 with `{car,
//! branch, head, release}` after the step reads back released, 409 with
//! the rule's refusal as plain text, 422 for a body
//! that is not one, and the merge door's own answer when it refuses the
//! write.
//!
//! THE HOLD IT LIFTS IS THE HOLD THAT WAS JUDGED (review 792b871a N1).
//! The body names the hold its asker read (`hold: {reason, sha}`,
//! required); the judge refuses a car carrying another, and the write
//! carries the hold the judge read as a precondition the adapter checks
//! under the row's lock. A hold written at any point after the asker
//! read the car is therefore refused, never lifted, whether it landed
//! before the POST (the rule's read-then-ask gap, the yard's poll) or
//! between this door's read and its write. (The same text at the same
//! head is the same hold to the record, and is not refused.)
//!
//! Policy: the packet read scope to read the car and the review run,
//! then the merge door's `(Update, step)` gate on the write. The `by` on
//! the record is the request's authenticated caller, in the spelling its
//! event records ([`release_actor`]). A body cannot name it, and an
//! anonymous request is refused before anything is read.

use super::*;

use axum::extract::Path;
use boss_core::actor::{ActorId, ExecutorKind};
use futures::StreamExt;

use crate::car_release::review_history_row;
use crate::car_release::{self, ExecutorRecordReader, ReleaseAsk};
use crate::port::JobsError;

/// The rule's reads, answered from this process's own stores. These
/// are the same rows `GET /api/workflows/{kind}/versions/{v}` and `GET
/// /api/jobs/{id}/steps/{step}/records/{key}` serve the CLI.
pub(super) struct StoreReader<'a, R: JobsRepository, B: EventBus> {
    pub state: &'a JobsApiState<R, B>,
    pub(super) history_scope: Option<(&'a boss_policy_client::User, &'a boss_policy_client::Scope)>,
}

async fn review_history_rows<R: JobsRepository>(
    jobs: &R,
    car: &str,
) -> anyhow::Result<Vec<(Job, Vec<Step>)>> {
    let filter = JobFilter {
        kind: Some("agent-run".into()),
        review_car: Some(car.into()),
        ..Default::default()
    };
    // Read the whole population before applying visibility. A subset
    // cannot establish that another review or its findings are absent.
    let (rows, total) = jobs
        .list_jobs(&filter, car_release::REVIEW_HISTORY_LIMIT, 0)
        .await?;
    anyhow::ensure!(
        i64::try_from(rows.len()) == Ok(total),
        "the car's review history was not read whole"
    );
    let rows = rows
        .into_iter()
        .filter(|job| car_release::review_history_member(&job.metadata, car))
        .collect();
    Ok(super::yard::rows_with_steps(jobs, rows).await?)
}

/// Read the reviewer seats excluded from a separately declared release step.
/// A verdict elsewhere in history cannot stand in for the completed review's
/// passing verdict. Other passing authors still count once that source stands.
pub(super) async fn reviewers_for_release<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    job: &Job,
) -> anyhow::Result<Vec<crate::eligibility::Reviewer>> {
    let car = packet_value(state, job.clone())
        .await
        .map_err(anyhow::Error::msg)?;
    let Some(source_run) = car_release::completed_review_run(&car) else {
        return Ok(Vec::new());
    };
    let Some(head) = car_release::hold_sha(&car) else {
        return Ok(Vec::new());
    };
    let car_id = job.id.to_string();
    let rows = review_history_rows(state.jobs.as_ref(), &car_id).await?;
    let Some((source, steps)) = rows.iter().find(|(run, _)| {
        run.id.to_string() == source_run
            && run.metadata["packet"] == car_id.as_str()
            && run.metadata["step"] == crate::car::REVIEW_SLUG
    }) else {
        return Ok(Vec::new());
    };
    let source = serde_json::to_value(JobDetail::new(source.clone(), steps.clone()))?;
    let rows = rows
        .into_iter()
        .map(|(job, steps)| review_history_row(&job, &steps))
        .collect::<Vec<_>>();
    let reader = StoreReader {
        state,
        history_scope: None,
    };
    let reviewers = car_release::reviewers_at_held_head(&reader, &car, head, &rows).await?;
    if !reviewers.iter().any(|reviewer| reviewer.run == source_run) {
        return Ok(Vec::new());
    }
    // The completed source owes release only when the ordinary review guard
    // vouches for it. Other passing authors still count for seat separation.
    let reviewed = source["metadata"][car_release::REVIEW_KEY]["reviewed_sha"]
        .as_str()
        .unwrap_or_default();
    let eligibility =
        car_release::read_executor_eligibility(&reader, &source, &car, reviewed).await?;
    if car_release::vouches_with_executor(&source, &car, reviewed, &eligibility).is_err() {
        return Ok(Vec::new());
    }
    Ok(reviewers)
}

#[async_trait::async_trait]
impl<R: JobsRepository + 'static, B: EventBus + 'static> ExecutorRecordReader
    for StoreReader<'_, R, B>
{
    async fn review_runs(&self, car: &str) -> anyhow::Result<Vec<serde_json::Value>> {
        let (user, scope) = self
            .history_scope
            .ok_or_else(|| anyhow::anyhow!("review history scope is absent"))?;
        review_history_rows(self.state.jobs.as_ref(), car)
            .await?
            .into_iter()
            .map(|(job, steps)| {
                anyhow::ensure!(
                    packet_readable_reported(self.state, user, scope, &job, &steps),
                    "the caller cannot read the whole review history of this car"
                );
                Ok(review_history_row(&job, &steps))
            })
            .collect()
    }

    async fn release_actor_rows(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        let registry = self.state.agents.as_ref().ok_or_else(|| {
            anyhow::anyhow!("the agents registry is not configured for release aliases")
        })?;
        registry
            .list()
            .await?
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// The car's builder run, read from this process's own store for the
    /// builder-actor check (backlog 8e97a4ec). Unscoped like the
    /// registry read: it decides a refusal, and is never served.
    async fn job_packet(&self, id: &str) -> anyhow::Result<Option<serde_json::Value>> {
        let Some(job_id) = parse_job_id(id.trim()) else {
            anyhow::bail!("{id:?} is not a packet id");
        };
        match self.state.jobs.get_job(&job_id).await {
            Ok(Some(job)) => packet_value(self.state, job)
                .await
                .map(Some)
                .map_err(|e| anyhow::anyhow!(e)),
            Ok(None) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("reading packet {id}: {e}")),
        }
    }

    async fn protocol_version(
        &self,
        kind: &str,
        version: i64,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let Some(reg) = self.state.kind_registry.as_ref() else {
            anyhow::bail!("the workflow registry is not configured");
        };
        let Ok(version) = i32::try_from(version) else {
            return Ok(None);
        };
        match reg.get_version(kind, version).await {
            Ok(spec) => Ok(Some(serde_json::to_value(spec)?)),
            Err(WorkflowError::NotFound(_)) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("reading {kind} v{version}: {e}")),
        }
    }

    async fn executor_original(
        &self,
        job: uuid::Uuid,
        step: uuid::Uuid,
        key: &str,
    ) -> anyhow::Result<Option<crate::first_record::FirstRecord>> {
        let step_id = boss_core::job::StepId::from_uuid(step);
        let record = self
            .state
            .jobs
            .first_step_record(&step_id, key)
            .await
            .map_err(|e| anyhow::anyhow!("reading record {key}: {e}"))?;
        if let Some(r) = &record {
            car_release::immutable_record_resource(r, job, step, key)?;
        }
        Ok(record)
    }
}

/// The car's review runs, and beside them the findings a RELEASE answers
/// with a reason for each recorded review left out (backlog 66646900):
/// `findings` is the release door's own reading at this moment
/// ([`car_release::applicable_findings`]), because the rows alone showed a
/// blocker the door did not count. A reading that fails is said in
/// `findings_unread`. The rows still answer: the door reads them, and it
/// refuses on the same failure itself.
pub(super) async fn get_review_history<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) if job.kind == "ship-a-change" => job,
        Ok(_) => return packet_not_found(),
        Err(refusal) => return refusal,
    };
    let car = job.id.to_string();
    let reader = StoreReader {
        state: &state,
        history_scope: Some((&user, &scope)),
    };
    let rows = match reader.review_runs(&car).await {
        Ok(rows) => rows,
        Err(error) => return refused(format!("reading the car's review history: {error:#}")),
    };
    let now = boss_clock_client::wall_now();
    let findings = match packet_value(&state, job).await {
        Ok(packet) => car_release::applicable_findings(&reader, &packet, &rows, now)
            .await
            .map_err(|error| format!("{error:#}")),
        Err(error) => Err(error),
    };
    let mut body = serde_json::json!({"car": car, "total": rows.len(), "data": rows});
    match findings {
        Ok(findings) => body["findings"] = serde_json::json!(findings),
        Err(why) => body["findings_unread"] = serde_json::json!(why),
    }
    Json(body).into_response()
}

/// A packet as `GET /api/jobs/{id}` serves it: the rule reads the same
/// shape on both sides of the wire.
pub(super) async fn packet_value<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    job: Job,
) -> Result<serde_json::Value, String> {
    let steps = state
        .jobs
        .list_steps(&job.id)
        .await
        .map_err(|e| format!("reading the steps of {}: {e}", job.id))?;
    serde_json::to_value(JobDetail::new(job, steps)).map_err(|e| e.to_string())
}

/// The yard's held-car rows, each with what its release rests on
/// ([`car_release::decision`]): the same judge the door runs, asked as a
/// person with no run, so a row offers Release exactly when the door
/// would grant it (backlog ed8e5c85). Only an operator's hold is asked.
/// A red re-gate is not released by a review. A car or run this caller
/// cannot read leaves its row as it was (a car), or says so (a run).
pub(super) async fn with_release_decisions<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    mut status: crate::yard::YardStatus,
) -> crate::yard::YardStatus {
    if status.held_cars.is_empty() {
        return status;
    }
    let Ok(scope) = job_read_scope(state, user).await else {
        return status;
    };
    let reader = StoreReader {
        state,
        history_scope: Some((user, &scope)),
    };
    // SIDE BY SIDE, two at a time (backlog aad6c5db): each car is judged
    // from its own reads, seven or more one after another, and four held
    // cars took 0.2 to 0.7 s on 2026-12-29. The bound is the yard's own:
    // one page has two reads out at a time. Each writes its own row, so
    // the order stands.
    let (reader, scope) = (&reader, &scope);
    futures::stream::iter(
        status
            .held_cars
            .iter_mut()
            .filter(|h| h.kind == crate::yard::CarHoldKind::Operator),
    )
    .for_each_concurrent(HELD_CARS_AT_ONCE, |held| {
        decide_held_car(state, user, scope, reader, held)
    })
    .await;
    status
}

/// How many held cars one page judges at the same time.
const HELD_CARS_AT_ONCE: usize = 2;

/// One held car's row: whether its carrier is spent, its release decision,
/// and what it is owed. A read that fails leaves the rest as it was.
async fn decide_held_car<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    reader: &StoreReader<'_, R, B>,
    held: &mut crate::yard::HeldCar,
) {
    // A FOLDED car's carrier, read as this viewer reads it (design
    // 2f75d67d D2, backlog 6e6ab9ac): spent without landing, the car
    // will not land with it and no rule retires it, so the row says
    // so. Read before the car's own read, on which it does not
    // depend; a carrier this viewer cannot read states nothing.
    if let Some(into) = held.folded_into.as_deref().and_then(parse_job_id)
        && let Ok(job) = readable_job(state, user, scope, &into).await
        && let Ok(carrier) = packet_value(state, job).await
    {
        held.carrier_spent = crate::car_fold::carrier_spent(&carrier);
    }
    let Some(car_id) = parse_job_id(&held.car.id) else {
        return;
    };
    let Ok(job) = readable_job(state, user, scope, &car_id).await else {
        return;
    };
    let Ok(car) = packet_value(state, job).await else {
        return;
    };
    let run = match car_release::reviewer_of_record(&car).and_then(parse_job_id) {
        None => Err("its review step names no reviewer run".to_string()),
        Some(run_id) => match readable_job(state, user, scope, &run_id).await {
            Ok(job) => packet_value(state, job).await,
            Err(_) => Err("the reviewer's run could not be read".to_string()),
        },
    };
    let mut decision = car_release::decision_for(
        reader,
        &car,
        run.as_ref().map_err(Clone::clone),
        &release_actor(user),
        &crate::car::stamp(boss_clock_client::wall_now()),
    )
    .await;
    // What the car is owed reads its reviewer of RECORD, which is the
    // run above whenever the step names one, and else the run a step
    // release freed it from (6618b3c6: car 0966b9e0 read no repair).
    let of_record = match car_release::dispatched_reviewer(&car) {
        Some(_) => run.ok(),
        None => reviewer_of_record_as_read(state, user, scope, &car).await,
    };
    let standing = standing_run_as_read(state, user, scope, &car, of_record.as_ref()).await;
    held.owed = crate::yard::held_car_owed(&car, standing.as_ref());
    // The door refuses on the run the step names, so the row says
    // whose verdict that run hid (backlog 44e257f0).
    if let (Some(ended), Some(standing), Some(refusal)) =
        (&of_record, &standing, &mut decision.refusal)
        && ended["id"] != standing["id"]
    {
        refusal.push(' ');
        refusal.push_str(&car_release::hidden_verdict_note(ended, standing));
    }
    // Its work is on main already: a release would board an empty diff
    // (backlog 36845335), so the row offers the close instead.
    if let Ok(twin) = super::retire_twin::landed_twin(state, user, scope, &car).await {
        let refusal = car_release::may_retire_as(reader, &car, &release_actor(user))
            .await
            .err();
        decision.releasable = false;
        decision.refusal = Some(landed_elsewhere(&twin.carrier));
        held.landed_in = Some(crate::yard::LandedIn {
            carrier: twin.carrier,
            refusal,
        });
    }
    held.release = Some(decision);
}

/// Why a car whose work landed inside another is not released.
fn landed_elsewhere(carrier: &str) -> String {
    format!(
        "its work already landed inside car {}, so releasing it would board an empty change; \
         close it instead",
        &carrier[..8.min(carrier.len())]
    )
}

/// The run whose verdict stands on `car`'s review, given its reviewer of
/// record as read ([`car_release::standing_run`], backlog 44e257f0). The
/// history is read only when that run ended without a verdict. `readable`
/// is asked of every run in it, because a part of it cannot say which
/// verdict is newest.
pub(super) async fn standing_review_run<R: JobsRepository>(
    jobs: &R,
    car: &serde_json::Value,
    of_record: &serde_json::Value,
    readable: impl Fn(&Job, &[Step]) -> bool,
) -> anyhow::Result<serde_json::Value> {
    if !car_release::ended_without_verdict(of_record) {
        return Ok(of_record.clone());
    }
    let car_id = car["id"].as_str().unwrap_or_default();
    let runs = review_history_rows(jobs, car_id)
        .await?
        .into_iter()
        .map(|(job, steps)| {
            anyhow::ensure!(
                readable(&job, &steps),
                "the caller cannot read the whole review history of this car"
            );
            Ok(serde_json::to_value(JobDetail::new(job, steps))?)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(car_release::standing_run(car_id, of_record, &runs).clone())
}

/// [`standing_review_run`] under this caller's scope; `None` when the
/// reviewer of record or the history could not be read.
async fn standing_run_as_read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    car: &serde_json::Value,
    of_record: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    standing_review_run(state.jobs.as_ref(), car, of_record?, |job, steps| {
        packet_readable_reported(state, user, scope, job, steps)
    })
    .await
    .ok()
}

/// The car's reviewer of record ([`car_release::reviewer_of_record`]) read
/// under the caller's scope, `None` when it names none or is not readable.
async fn reviewer_of_record_as_read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    car: &serde_json::Value,
) -> Option<serde_json::Value> {
    let run_id = car_release::reviewer_of_record(car).and_then(parse_job_id)?;
    let job = readable_job(state, user, scope, &run_id).await.ok()?;
    packet_value(state, job).await.ok()
}

/// [`crate::yard::held_car_owed`] for a held `car`, on the run whose
/// verdict stands ([`standing_review_run`]) read under the caller's scope.
/// A run named and not readable is passed as unread, which the judgement
/// answers with nothing rather than a first review.
pub(super) async fn held_car_owed_as_read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    car: &serde_json::Value,
) -> Option<crate::yard::HeldCarOwed> {
    let of_record = reviewer_of_record_as_read(state, user, scope, car).await;
    let standing = standing_run_as_read(state, user, scope, car, of_record.as_ref()).await;
    crate::yard::held_car_owed(car, standing.as_ref())
}

/// The yard's held-car rows with only what each is OWED filled
/// ([`held_car_owed_as_read`]), for the map's dock count (backlog
/// 8493ca22): the dock said "21 cars cannot board (21 on an operator's
/// hold)" while 15 of them were owed a re-review and 3 a repair. Lighter
/// than [`with_release_decisions`], which also asks the release door.
/// A car this caller cannot read keeps its row unjudged.
pub(super) async fn with_owed<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    status: &mut crate::yard::YardStatus,
) {
    if status.held_cars.is_empty() {
        return;
    }
    let Ok(scope) = job_read_scope(state, user).await else {
        return;
    };
    for held in status
        .held_cars
        .iter_mut()
        .filter(|h| h.kind == crate::yard::CarHoldKind::Operator)
    {
        let Some(car_id) = parse_job_id(&held.car.id) else {
            continue;
        };
        let Ok(job) = readable_job(state, user, &scope, &car_id).await else {
            continue;
        };
        let Ok(car) = packet_value(state, job).await else {
            continue;
        };
        held.owed = held_car_owed_as_read(state, user, &scope, &car).await;
    }
}

/// The car's open review step when it names a releaser: the only steps
/// the human-required view judges for a reserved release (design
/// 58c72d95 D7 — 1 of 1557 open packets on 2026-11-20). The review step
/// is found as [`car_release::review_step`] finds it, slug first, then
/// title, so the view and the door read the same step.
pub(super) fn reserved_review(steps: &[Step]) -> Option<&Step> {
    let review = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some(crate::car::REVIEW_SLUG))
        .or_else(|| steps.iter().find(|s| s.title == crate::car::REVIEW))?;
    let names_one = review
        .metadata
        .get(crate::car::RELEASER)
        .and_then(serde_json::Value::as_str)
        .is_some_and(|r| !r.trim().is_empty());
    (matches!(review.status, StepStatus::Ready | StepStatus::Active) && names_one).then_some(review)
}

/// A car's release reserved for a person, judged as that person.
struct ReservedRelease<'a> {
    review: &'a Step,
    car: serde_json::Value,
    releaser: String,
    /// The reviewer's run, `None` when it is not named or not readable.
    run: Option<serde_json::Value>,
    decision: car_release::Decision,
}

/// A car reserved for a person whose work landed inside another car
/// ([`super::retire_twin::landed_twin`]): its review step, that person and
/// the carrier. The person's act on it is to close it, never to release it
/// (backlog 36845335), and it waits on no review.
async fn reserved_twin<'a, R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: &Job,
    steps: &'a [Step],
) -> Option<(&'a Step, String, String)> {
    let review = reserved_review(steps)?;
    let car = serde_json::to_value(JobDetail::new(job.clone(), steps.to_vec())).ok()?;
    let releaser = car_release::reserved_for(&car).filter(|r| is_person(r))?;
    let twin = super::retire_twin::landed_twin(state, user, scope, &car)
        .await
        .ok()?;
    Some((review, releaser.to_string(), twin.carrier))
}

/// The one reading of a reserved release, for the human-required view's
/// line and the releaser's assignments: `None` unless the open review
/// step names a person. It is judged AS THE RESERVED ACTOR, through
/// [`car_release::decision_for`], with the reviewer's run read under the
/// caller's scope.
async fn reserved_release<'a, R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    job: &Job,
    steps: &'a [Step],
) -> Option<ReservedRelease<'a>> {
    let review = reserved_review(steps)?;
    let car = serde_json::to_value(JobDetail::new(job.clone(), steps.to_vec())).ok()?;
    let releaser = car_release::reserved_for(&car)?.to_string();
    // These reads are for people. Decide from the reservation, even
    // though the review step itself can be assigned to an agent (bfb71dd4).
    if !is_person(&releaser) {
        return None;
    }
    let run = match car_release::reviewer_of_record(&car).and_then(parse_job_id) {
        None => Err("its review step names no reviewer run".to_string()),
        Some(id) => match readable_job(state, user, scope, &id).await {
            Ok(run) => packet_value(state, run).await,
            Err(_) => Err("the reviewer's run could not be read".to_string()),
        },
    };
    let decision = car_release::decision_for(
        &StoreReader {
            state,
            history_scope: Some((user, scope)),
        },
        &car,
        run.as_ref().map_err(Clone::clone),
        &releaser,
        &crate::car::stamp(boss_clock_client::wall_now()),
    )
    .await;
    Some(ReservedRelease {
        review,
        car,
        releaser,
        run: run.ok(),
        decision,
    })
}

fn is_person(id: &str) -> bool {
    id.parse::<ActorId>()
        .is_ok_and(|actor| actor.executor_kind() == ExecutorKind::Human)
}

/// The held cars whose release is reserved for `who`, each as its review
/// step's assignment row and the words that row carries
/// ([`crate::owned_wait_queue::release_wait`], backlog ee9a627a). Only a
/// person's queue is asked, as the human-required view asks (bfb71dd4). A
/// folded car lands with its carrier and no release lifts its hold
/// (design 2f75d67d Q1), so it is nobody's act here.
pub(super) async fn reserved_for_assignee<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    scope: &boss_policy_client::Scope,
    who: &str,
) -> Result<Vec<(crate::port::AssignmentRow, serde_json::Value)>, crate::JobsError> {
    if !is_person(who) {
        return Ok(Vec::new());
    }
    let cars = crate::owned_wait_queue::open_cars(state.jobs.as_ref()).await?;
    let mut mine = Vec::new();
    for (job, steps) in super::yard::rows_with_steps(state.jobs.as_ref(), cars).await? {
        // The row's readers know the review step by its slug, so a step
        // found by its title alone is not routed.
        let named = reserved_review(&steps).is_some_and(|review| {
            review.spec_slug.as_deref() == Some(crate::car::REVIEW_SLUG)
                && review.metadata[crate::car::RELEASER]
                    .as_str()
                    .map(str::trim)
                    == Some(who)
        });
        if !named {
            continue;
        }
        if let Some((review, _, carrier)) = reserved_twin(state, user, scope, &job, &steps).await {
            let wait = crate::owned_wait_queue::twin_wait(&job.id.to_string(), who, &carrier);
            mine.push((crate::port::AssignmentRow::of(&job, review.clone()), wait));
            continue;
        }
        let Some(held) = reserved_release(state, user, scope, &job, &steps).await else {
            continue;
        };
        let Some(hold) = car_release::held_review(&held.car)
            .and_then(|step| crate::stranded::marked(&step["metadata"], "hold"))
        else {
            continue;
        };
        if crate::car_fold::folded_into(&held.car).is_some() {
            continue;
        }
        let reviewed_at = held
            .run
            .as_ref()
            .and_then(|run| run["metadata"][car_release::REVIEW_KEY]["at"].as_str());
        let wait = crate::owned_wait_queue::release_wait(
            &job.id.to_string(),
            who,
            &hold,
            &held.decision,
            held.run.is_some(),
            reviewed_at,
        );
        mine.push((
            crate::port::AssignmentRow::of(&job, held.review.clone()),
            wait,
        ));
    }
    Ok(mine)
}

/// The human-required view's line for a car whose release is reserved
/// for a person and which the door would grant that person NOW (backlog
/// 8ad93d25, design 58c72d95). Measured 2026-11-20: the reservation is
/// metadata on a review step assigned to the reviewer, which declares
/// no `human_only`, so car 06bca3f0 sat RELEASE-reviewed for seven
/// hours and no board told David it was his.
///
/// DERIVED, NEVER WRITTEN (D1): the line exists exactly while
/// [`car_release::decision_for`] grants the release — the judge the
/// yard row and `POST /release` run (D2, §9a) — so it appears on the
/// first read after the RELEASE verdict and leaves on the first read
/// after the release, a re-hold at another head or a closed window,
/// with no step to open or withdraw. It is judged AS THE RESERVED
/// ACTOR, never as the reader (D3): the view stays the same whoever
/// reads it. The reviewer's run is read under the caller's read scope;
/// when it cannot be read, or the judge refuses, there is no line, and
/// the yard's held-car row keeps the reason in the door's words (D7).
///
/// The line is the review step itself — its own id and status — marked
/// with the act and the actor it is reserved for (D4).
pub(super) async fn reserved_release_line<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    job: &Job,
    steps: &[Step],
) -> Option<serde_json::Value> {
    let scope = job_read_scope(state, user).await.ok()?;
    if let Some((review, releaser, carrier)) = reserved_twin(state, user, &scope, job, steps).await
    {
        let carrier: String = carrier.chars().take(8).collect();
        return Some(serde_json::json!({
            "id": review.id, "kind": "release",
            "title": format!("Close it: its work landed in car {carrier}, reserved for {releaser}"),
            "status": review.status, "human_required": true,
            "act": "retire-twin", "reserved_for": releaser,
        }));
    }
    let ReservedRelease {
        review,
        releaser,
        decision,
        ..
    } = reserved_release(state, user, &scope, job, steps).await?;
    if !decision.releasable {
        return None;
    }
    let head: String = decision.head.unwrap_or_default().chars().take(8).collect();
    Some(serde_json::json!({
        "id": review.id, "kind": "release",
        "title": format!("Release at {head}, reserved for {releaser}"),
        "status": review.status, "human_required": true,
        "act": "release", "reserved_for": releaser,
    }))
}

/// The `by` a release records: the actor the merge event will record for
/// this caller (`User::ambient_actor`), in its text form. A dispatcher
/// rule's wire id `rule:<name>` is thereby recorded as the automation
/// `automation:rule:<name>`, as its event is (backlog 0cfc57e6), and the
/// judge reads it as an automation. Every other id prints back as sent.
pub(super) fn release_actor(user: &boss_policy_client::User) -> String {
    user.ambient_actor()
        .map(|a| a.to_string())
        .unwrap_or_else(|| user.id.clone())
}

/// The rule's refusal, as plain text: the CLI prints it after the status
/// line, and the yard shows it as it came. A JSON body would reach both
/// with its quotes escaped.
fn refused(why: impl Into<String>) -> Response {
    (StatusCode::CONFLICT, why.into()).into_response()
}

/// The merge door's answer to the release write, as the release door
/// says it. The step race (409 `step_changed`) here means the review
/// step moved between the judge's read and the write — under the
/// precondition the door sends, its hold — so it is the rule's refusal
/// in the rule's words, and nothing was written. Every other answer is
/// passed on as the merge door gave it.
async fn hold_moved_refusal(written: Response, car: boss_core::job::JobId) -> Response {
    let (race, written) = step_raced(written).await;
    if race {
        return refused(format!(
            "boss release: REFUSED — car {}'s judged step changed while this release was being \
             written, so its hold or release reservation is not the authority that was judged (review \
             792b871a N1). Nothing was written. Read the car again and judge the hold it \
             carries.",
            car.to_string().chars().take(8).collect::<String>()
        ));
    }
    written
}

/// Is the merge door's answer the step race (409 `step_changed`)? The
/// answer comes back whole beside the reading, to pass on.
pub(super) async fn step_raced(written: Response) -> (bool, Response) {
    if written.status() != StatusCode::CONFLICT {
        return (false, written);
    }
    let (parts, body) = written.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        let unread = (parts.status, "the merge door's refusal could not be read");
        return (false, unread.into_response());
    };
    let race = serde_json::from_slice::<serde_json::Value>(&bytes)
        .is_ok_and(|b| crate::step_metadata_write::is_step_race(&b));
    let answer = Response::from_parts(parts, axum::body::Body::from(bytes));
    (race, answer)
}

pub(super) async fn release_car<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let ask: ReleaseAsk = match serde_json::from_value(body) {
        Ok(ask) => ask,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "a release body is {{review, hold: {{reason, sha}}, head?, main_sha?, run?, \
                     agent_shell?}} — `hold` is the hold the asker judged, as it read the car: \
                     {e}"
                ),
            )
                .into_response();
        }
    };
    // Who released it is the record's first fact; an unnamed release is
    // refused before it is read, as the CLI refused one before sending.
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed release is refused: the record names who released the car",
        )
            .into_response();
    }
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let car_job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let car_id = car_job.id;
    let (steps, versions): (Vec<_>, Vec<_>) = match state.jobs.list_steps_versioned(&car_id).await {
        Ok(rows) => rows.into_iter().unzip(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let separate_release_version = steps
        .iter()
        .zip(versions)
        .find(|(step, _)| step.spec_slug.as_deref() == Some(crate::eligibility::RELEASE_STEP))
        .map(|(step, version)| (step.id.to_string(), version));
    let car = match serde_json::to_value(JobDetail::new(car_job, steps)) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if let Ok(twin) = super::retire_twin::landed_twin(&state, &user, &scope, &car).await {
        return refused(format!(
            "boss release: REFUSED — {}. Nothing was written.",
            landed_elsewhere(&twin.carrier)
        ));
    }
    let Some(run_id) = parse_job_id(ask.review.trim()) else {
        return refused(format!(
            "--review {:?} is not a full run id — the record carries the id that was checked, \
             never the characters that were typed",
            ask.review
        ));
    };
    let run = match readable_job(&state, &user, &scope, &run_id).await {
        Ok(job) => match packet_value(&state, job).await {
            Ok(v) => v,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Err(refusal) => return refusal,
    };
    let at = crate::car::stamp(boss_clock_client::wall_now());
    let reader = StoreReader {
        state: &state,
        history_scope: Some((&user, &scope)),
    };
    let by = release_actor(&user);
    let granted = match car_release::judge(&reader, &car, &run, &ask, &by, &at).await {
        Ok(g) => g,
        Err(why) if why.starts_with("boss release:") => return refused(why),
        Err(why) => return refused(format!("boss release: REFUSED — {why}")),
    };
    // The legacy write fences the Review hold and reservation it judged.
    // The separate phase also fences Release's whole row, including the
    // status and holder the judge just checked. Both checks ride the
    // adapter's write lock. The staged writer records release evidence;
    // phase completion and publication depend on the hold transfer and
    // boarding readers moving to Release.
    let version = match separate_release_version {
        Some((step_id, version)) if step_id == granted.step_id => Some(version),
        Some(_) => return refused("the judged step does not match the separate release row"),
        None => None,
    };
    let written = patch_step_metadata_expecting(
        State(state.clone()),
        Path((car_id.to_string(), granted.step_id.clone())),
        CurrentUser(user),
        caller,
        headers,
        Json(granted.patch.clone()),
        StepMetadataExpectation {
            metadata: granted.expect.as_object().cloned(),
            release_version: version.map(|version| (version, by)),
        },
    )
    .await;
    if !written.status().is_success() {
        return hold_moved_refusal(written, car_id).await;
    }
    // Read back the write we made before reporting success.
    let after = match state.jobs.get_job(&car_id).await {
        Ok(Some(job)) => match packet_value(&state, job).await {
            Ok(v) => v,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Ok(None) => return packet_not_found(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    release_response(car_id, &after, &granted)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewTransferAsk {
    review: uuid::Uuid,
}

/// The station machine's hand-off. Its authenticated caller cannot use
/// this door to release the car or to spend a person's reservation.
pub(super) async fn transfer_review<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    proof: Option<axum::Extension<boss_core::machine_gate::VerifiedEstate>>,
    Json(ask): Json<ReviewTransferAsk>,
) -> Response {
    use crate::car_release::transfer_write::{self, Request};

    let Some(actor) = user
        .ambient_actor()
        .filter(|a| transfer_write::station_actor(&a.to_string()))
    else {
        return (
            StatusCode::FORBIDDEN,
            "only the station's review verdict rule transfers Review",
        )
            .into_response();
    };
    if proof.is_none() {
        return (
            StatusCode::FORBIDDEN,
            "the review transfer needs a verified machine credential",
        )
            .into_response();
    }
    let read_scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let car = match readable_path_job(&state, &user, &read_scope, &id).await {
        Ok(job) if job.kind == "ship-a-change" => job,
        Ok(_) => return packet_not_found(),
        Err(refusal) => return refusal,
    };
    let steps = match state.jobs.list_steps(&car.id).await {
        Ok(steps) => steps,
        Err(error) => return transfer_error(error),
    };
    let (review, release) = match transfer_write::phase_steps(&steps) {
        Ok(pair) => pair,
        Err(error) => return transfer_error(error),
    };
    let write_scope = match state
        .policy
        .ask(&user, boss_policy_client::controls::UPDATE_STEP)
        .await
    {
        Ok(boss_policy_client::Decision::Allow { scope }) => scope,
        Ok(boss_policy_client::Decision::Deny { reason }) => {
            return (StatusCode::FORBIDDEN, reason).into_response();
        }
        Err(error) => return error.into_response(),
    };
    if ![review, release]
        .into_iter()
        .all(|step| step_writable_reported(&state, &user, &write_scope, Some(&car), step))
    {
        return packet_not_found();
    }
    let run_id = boss_core::job::JobId::from_uuid(ask.review);
    match transfer_write::replay(&steps, run_id) {
        Ok(Some(receipt)) => return settled(&state, &car, &actor, receipt).await,
        Ok(None) => {}
        Err(error) => return transfer_error(error),
    }
    let run = match readable_job(&state, &user, &read_scope, &run_id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let run_steps = match state.jobs.list_steps(&run_id).await {
        Ok(steps) => steps,
        Err(error) => return transfer_error(error),
    };
    let car_snapshot = match transfer_write::packet(&car, &steps) {
        Ok(value) => value,
        Err(error) => return transfer_error(error),
    };
    let run_snapshot = match transfer_write::packet(&run, &run_steps) {
        Ok(value) => value,
        Err(error) => return transfer_error(error),
    };
    let reader = StoreReader {
        state: &state,
        history_scope: None,
    };
    let judgement =
        match car_release::prepare_review_transfer(&reader, &car_snapshot, &run_snapshot).await {
            Ok(judgement) => judgement,
            Err(why) => return refused(why),
        };
    let Some(registry) = &state.kind_registry else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "the pinned workflow cannot be read",
        )
            .into_response();
    };
    let protocol = match registry.get_version(&car.kind, car.workflow_version).await {
        Ok(protocol) => protocol,
        Err(error) => return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    };
    let history_readable = |job: &Job, steps: &[Step]| {
        packet_readable_reported(&state, &user, &read_scope, job, steps)
    };
    let request = Request {
        car: car.id,
        run: run.id,
        judgement: &judgement,
        protocol: &protocol,
        types: &state.step_registry,
        history_readable: &history_readable,
    };
    let stamp = state
        .publisher
        .stamp_with_actor(actor.clone())
        .await
        .with_partition(car.partition);
    match state.jobs.transfer_car_review_at(&request, &stamp).await {
        Ok(receipt) => settled(&state, &car, &actor, receipt).await,
        Err(error) => transfer_error(error),
    }
}

/// What the transfer owes the packet once its two rows have landed: the
/// readiness pass and the station frames' pass, the two every ordinary
/// step write runs ([`super::steps::reevaluate_reported`],
/// [`super::steps::reevaluate_open_frames`]).
///
/// WHY (F7 of review 047a657c, backlog 74515a2c). The transfer completes
/// Review, and its store write promotes Release alone: another step the
/// pinned protocol readies on that completion stayed pending, and a frame
/// step waiting on it stayed unwoken, until some later write on the
/// packet happened to run either pass. A replayed receipt settles too, as
/// a re-sent step write does (backlog 17bf6f3e): a pass the first answer
/// lost runs again, and over a settled packet it writes nothing.
///
/// A pass that does not complete is answered 500 NAMING THE TRANSFER AS
/// LANDED, never 200: the rows are written and only the pass is owed.
async fn settled<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    car: &Job,
    actor: &ActorId,
    receipt: serde_json::Value,
) -> Response {
    let passes = async {
        super::steps::reevaluate_reported(state, car, actor).await?;
        super::steps::reevaluate_open_frames(state, car, actor).await
    };
    match passes.await {
        Ok(()) => Json(serde_json::json!({"receipt": receipt})).into_response(),
        Err(why) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "the review transfer of car {} LANDED (Review completed, Release ready, \
                 receipt {receipt}), but the readiness pass after it did not complete: {why}. \
                 The same transfer sent again replays its receipt and runs the pass again; so \
                 does any later step write on the car",
                car.id
            ),
        )
            .into_response(),
    }
}

fn transfer_error(error: JobsError) -> Response {
    match &error {
        JobsError::NotFound(_) => packet_not_found(),
        JobsError::StepChanged { .. }
        | JobsError::JobChanged { .. }
        | JobsError::SelectionConflict(_) => refused(error.to_string()),
        JobsError::OverBudget(_) => {
            (StatusCode::PAYLOAD_TOO_LARGE, error.to_string()).into_response()
        }
        _ => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

fn release_response(
    car_id: boss_core::job::JobId,
    after: &serde_json::Value,
    granted: &car_release::Granted,
) -> Response {
    // D4 will let the judge choose a separate Release step. Even on
    // Review, a later same-head release is not the record we just wrote.
    let metadata = after["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s["id"].as_str() == Some(granted.step_id.as_str()))
        })
        .and_then(|step| step.get("metadata"))
        .unwrap_or(&serde_json::Value::Null);
    if let Some(hold) = crate::stranded::marked(metadata, "hold") {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the release was written but the judged step still reads as held: {hold:?}"),
        )
            .into_response();
    }
    if crate::car::has_operator_stop(metadata) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "the release was written but the judged step still carries an operator stop",
        )
            .into_response();
    }
    let release = metadata.get(crate::car::RELEASE);
    if release != Some(&granted.record) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "the release was written but step {} does not read back the judged release at {}",
                granted.step_id, granted.head
            ),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "car": car_id.to_string(),
        "branch": after.pointer("/metadata/branch").cloned().unwrap_or_default(),
        "head": granted.head,
        "release": release,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str) -> boss_policy_client::User {
        serde_json::from_value(serde_json::json!({"id": id, "role": "platform-admin"}))
            .expect("a user")
    }

    async fn said(r: Response) -> (StatusCode, String) {
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 64 * 1024)
            .await
            .expect("a body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn the_release_readback_follows_the_judged_step() {
        let car = boss_core::job::JobId::from_uuid(uuid::Uuid::new_v4());
        let review_step_id = uuid::Uuid::new_v4().to_string();
        let release_step_id = uuid::Uuid::new_v4().to_string();
        let head = "1111111111111111111111111111111111111111";
        let granted = |step_id: &str| car_release::Granted {
            step_id: step_id.into(),
            head: head.into(),
            record: serde_json::json!({"sha": head, "review": "fixture-review"}),
            patch: serde_json::Value::Null,
            expect: serde_json::Value::Null,
        };
        let legacy_grant = granted(&review_step_id);
        let mut legacy = serde_json::json!({"steps": [{
            "id": review_step_id, "spec_slug": "review", "metadata": {"release": legacy_grant.record}
        }]});
        assert_eq!(
            release_response(car, &legacy, &legacy_grant).status(),
            StatusCode::OK
        );
        legacy["steps"][0]["metadata"]["release"]["review"] = serde_json::json!("other-review");
        assert_eq!(
            release_response(car, &legacy, &legacy_grant).status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "a different record at the same head cannot confirm a legacy write"
        );

        let separate_grant = granted(&release_step_id);
        let mut separate = serde_json::json!({"steps": [{
            "id": review_step_id, "spec_slug": "review", "metadata": {"release": legacy_grant.record}
        }, {
            "id": release_step_id, "spec_slug": "release", "metadata": {"hold": "still held"}
        }]});
        assert_eq!(
            release_response(car, &separate, &separate_grant).status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "a record on Review cannot confirm a write to Release"
        );

        separate["steps"][1]["metadata"] =
            serde_json::json!({"release": {"sha": head, "review": "other-review"}});
        assert_eq!(
            release_response(car, &separate, &separate_grant).status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "the same head alone cannot confirm the judged record"
        );

        separate["steps"][1]["metadata"]["release"] = separate_grant.record.clone();
        separate["steps"][1]["metadata"]["operator_stop"] = serde_json::json!(true);
        assert_eq!(
            release_response(car, &separate, &separate_grant).status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "the judged step must read back without a stop"
        );
        separate["steps"][1]["metadata"] = serde_json::json!({"release": separate_grant.record});
        let (status, body) = said(release_response(car, &separate, &separate_grant)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["release"],
            separate_grant.record
        );
    }

    #[tokio::test]
    async fn a_completed_release_source_must_be_independent_of_the_latest_editor() {
        use crate::InMemoryWorkflows;
        use crate::agents::{AgentsRegistry, InMemoryAgents, types::AgentInput};
        use boss_core::job::{Priority, Subject};
        use boss_core::publish::PublishMode;
        use boss_core::publisher::EventStamp;

        let jobs = Arc::new(crate::InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let policy = Arc::new(boss_policy_client::FakePolicyClient::builder().build());
        let mut state = JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            boss_core::publisher::DomainPublisher::new(bus, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        );
        let spec = crate::seed_loader::parse_workflows(
            include_str!("../../../../../infra/platform/workflows/ship-a-change.toml"),
            "platform",
            "ship-a-change.toml",
        )
        .unwrap()
        .remove(0);
        let version = spec.version;
        let protocols = Arc::new(InMemoryWorkflows::for_bootstrap());
        protocols.seed(spec).unwrap();
        state.kind_registry = Some(protocols);
        let agents = Arc::new(InMemoryAgents::new());
        agents
            .publish(
                &[AgentInput {
                    id: "agent-editor".into(),
                    display_name: "Editor".into(),
                    default_model: "fixture".into(),
                    aliases: vec!["editor@example.test".into()],
                    model_class: None,
                    role: Some("platform-admin".into()),
                    department: None,
                    factory_rotation: Some(true),
                    hourly_budget_usd_micros: None,
                    max_concurrent_runs: None,
                    stations: None,
                }],
                PublishMode::Take,
                &EventStamp::new("jobs", ActorId::Automation("test".into())),
            )
            .await
            .unwrap();
        state.agents = Some(agents);

        let packet = |kind| {
            Job::new(
                kind,
                Subject::new("custom", "fixture"),
                "release claim source fixture",
                "emp-owner",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            )
        };
        let head = "1111111111111111111111111111111111111111";
        for (actor, eligible) in [("agent-reviewer", true), ("agent-editor", false)] {
            let mut car = packet("ship-a-change").with_workflow_version(version);
            car.metadata = serde_json::json!({"built_by": "editor@example.test"});
            jobs.create_job(&car).await.unwrap();
            let mut run = packet("agent-run");
            run.metadata = serde_json::json!({
                "packet": car.id,
                "step": "review",
                "agent": actor,
                "review": {"car": car.id, "verdict": "release", "reviewed_sha": head},
            });
            jobs.create_job(&run).await.unwrap();
            let review = Step {
                spec_slug: Some(crate::car::REVIEW_SLUG.into()),
                status: boss_core::job::StepStatus::Completed,
                metadata: serde_json::json!({"agent_run": run.id, "hold_sha": head}),
                ..Step::new(car.id, "task", crate::car::REVIEW, 1)
            };
            jobs.add_step(&review).await.unwrap();
            let reviewers = reviewers_for_release(&state, &car).await.unwrap();
            assert_eq!(reviewers.iter().any(|r| r.actor == actor), eligible);
        }
    }

    #[tokio::test]
    async fn a_caller_who_can_read_only_the_car_cannot_read_a_partial_history() {
        use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
        let jobs = Arc::new(crate::InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let policy = Arc::new(
            FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    Action::Read,
                    Resource::job(),
                    Scope::Self_,
                )
                .build(),
        );
        let state = Arc::new(JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            boss_core::publisher::DomainPublisher::new(bus, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let job = |kind, owner| {
            Job::new(
                kind,
                boss_core::job::Subject::new("custom", "fixture"),
                "review history scope",
                owner,
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            )
        };
        let car = job("ship-a-change", "emp-car-owner");
        let mut hidden = job("agent-run", "emp-other");
        hidden.metadata = serde_json::json!({"review": {"car": car.id}});
        jobs.create_job(&car).await.unwrap();
        jobs.create_job(&hidden).await.unwrap();

        let response = get_review_history(
            State(state.clone()),
            Path(car.id.to_string()),
            CurrentUser(user("emp-car-owner")),
        )
        .await;
        let (status, text) = said(response).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            text.contains("cannot read the whole review history"),
            "{text}"
        );
        assert!(!text.contains(&hidden.id.to_string()), "{text}");
        let response = get_review_history(
            State(state),
            Path(car.id.to_string()),
            CurrentUser(user("emp-other")),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// THE DOOR'S OWN READ-TO-WRITE GAP (review 792b871a N1). The write
    /// carries the hold the judge read as a precondition; when the merge
    /// door answers the step race, the review step moved after the
    /// judgement, and the release door says so in the rule's words —
    /// nothing was written. Any other answer passes through as given.
    #[tokio::test]
    async fn a_step_race_on_the_release_write_is_the_rules_refusal() {
        let car = boss_core::job::JobId::from_uuid(
            uuid::Uuid::parse_str("c0ffee00-0000-4000-8000-000000000000").unwrap(),
        );
        let race = (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": crate::step_metadata_write::STEP_CHANGED_ERROR,
                "code": crate::step_metadata_write::STEP_CHANGED_CODE,
            })),
        )
            .into_response();
        let (status, text) = said(hold_moved_refusal(race, car).await).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            text.starts_with("boss release: REFUSED — car c0ffee00"),
            "{text}"
        );
        assert!(text.contains("Nothing was written"), "{text}");
        for (status, body) in [
            (StatusCode::CONFLICT, "step is terminal"),
            (StatusCode::FORBIDDEN, "no grant"),
        ] {
            let (s, t) = said(hold_moved_refusal((status, body).into_response(), car).await).await;
            assert_eq!((s, t.as_str()), (status, body));
        }
    }

    /// WHO IS CREDITED (backlog 0cfc57e6). A dispatcher rule calls with
    /// the wire id `rule:<name>`, and the merge event the release writes
    /// records it as `automation:rule:<name>` (`User::ambient_actor`).
    /// The record's `by` is the same actor in the same spelling, so a
    /// reader of `by` and a reader of the event agree on who released
    /// the car. A person and an agent are stamped as they always were.
    #[test]
    fn the_release_is_stamped_with_the_actor_the_event_records() {
        assert_eq!(
            release_actor(&user("rule:release-a-held-car-on-its-reviewer-verdict")),
            "automation:rule:release-a-held-car-on-its-reviewer-verdict"
        );
        for id in ["emp-david", "agent-codex", "automation:rule:x"] {
            assert_eq!(release_actor(&user(id)), id);
        }
    }
}
