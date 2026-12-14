//! `POST /api/jobs/{id}/unfold`, end to end through the real router
//! (backlog 6e6ab9ac, design 2f75d67d Q1).
//!
//! WHY THIS EXISTS. Q1 says the road back from a fold is "`boss car fold
//! <car> --undo` (also a yard control)", and until this door the undo was
//! two judged writes the CLI sent itself, so a web control had nothing to
//! call. The fold each test undoes is laid by the real planners
//! (`car_fold::claim_writes`, `fold_writes`), and every answer is read
//! back from the store, never from a function's return.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::car_fold::{
    self, CARRIES, FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS, FOLDED_INTO, FoldProof, UNFOLDED,
};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{
    Action, Decision, FakePolicyClient, PolicyClient, PolicyClientError, Predicate, Resource,
    Scope, User,
};
use boss_testing::{RecordingEventBus, TestRequest, TestResponse};
use chrono::NaiveDate;
use serde_json::{Map, Value, json};

const HEAD: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";
const OTHER_HEAD: &str = "d0ffee00d0ffee00d0ffee00d0ffee00d0ffee00";
const SOURCE: &str = "5005ce005005ce005005ce005005ce005005ce00";
const HOLD: &str = "waits for its adversarial review";
const TOKEN: &str = "token-1";
const WHY: &str = "the two changes no longer land together";

/// What happens as the Nth ask of `(Update, step)` is answered — each
/// merge asks once, so 1 is the mark's write and 2 the claim's.
#[derive(Clone)]
enum OnWrite {
    Deny,
    Merge(StepId, Value),
}

type Race = Arc<Mutex<Option<(usize, OnWrite)>>>;

struct RacePolicy {
    inner: FakePolicyClient,
    jobs: Arc<InMemoryJobs>,
    race: Race,
}

#[async_trait::async_trait]
impl PolicyClient for RacePolicy {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<Decision, PolicyClientError> {
        let due = if action == Action::Update && resource == Resource::step() {
            let mut race = self.race.lock().unwrap();
            match race.take() {
                Some((1, on)) => Some(on),
                Some((n, on)) => {
                    *race = Some((n - 1, on));
                    None
                }
                None => None,
            }
        } else {
            None
        };
        match due {
            Some(OnWrite::Deny) => {
                return Ok(Decision::Deny {
                    reason: "the second write is denied".into(),
                });
            }
            Some(OnWrite::Merge(step, patch)) => merge(&self.jobs, &step, patch).await,
            None => {}
        }
        self.inner.check(user, action, resource).await
    }

    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<Predicate, PolicyClientError> {
        self.inner.scope_predicate(user, resource).await
    }
}

async fn merge(jobs: &InMemoryJobs, step: &StepId, patch: Value) {
    jobs.merge_step_metadata_at(step, &object(patch), &stamp())
        .await
        .unwrap();
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("fixture".into()))
}

fn object(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

struct Yard {
    app: Router,
    jobs: Arc<InMemoryJobs>,
    race: Race,
    /// The folded car and its review step.
    car: (JobId, StepId),
    /// The carrier and its review step.
    carrier: (JobId, StepId),
}

async fn car_at_the_dock(jobs: &InMemoryJobs, branch: &str) -> (JobId, StepId) {
    let mut job = Job::new(
        "ship-a-change",
        Subject::new("custom", branch),
        "A held car",
        "emp-bootstrap-admin",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 12).unwrap(),
    );
    job.status = JobStatus::Open;
    job.metadata = json!({ "branch": branch, "regate_receipt": { "head": HEAD } });
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", boss_jobs::car::REVIEW, 4);
    step.spec_slug = Some(boss_jobs::car::REVIEW_SLUG.into());
    step.status = StepStatus::Ready;
    step.metadata = json!({ "hold": HOLD });
    jobs.add_step(&step).await.unwrap();
    (job.id, step.id)
}

impl Yard {
    /// Two held cars at the dock, the first folded into the second.
    async fn folded() -> Self {
        let jobs = Arc::new(InMemoryJobs::new());
        let car = car_at_the_dock(&jobs, "fix/folded").await;
        let carrier = car_at_the_dock(&jobs, "fix/carrier").await;
        let mut policy = FakePolicyClient::builder();
        for (action, resource) in [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ] {
            policy = policy.allow("platform-admin", action, resource, Scope::All);
        }
        let race = Race::default();
        let bus = RecordingEventBus::new();
        let bus_dyn: Arc<dyn EventBus> = bus.clone();
        let app = router(JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            Arc::new(RacePolicy {
                inner: policy.build(),
                jobs: jobs.clone(),
                race: race.clone(),
            }),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let yard = Self {
            app,
            jobs,
            race,
            car,
            carrier,
        };
        yard.fold().await;
        yard
    }

    /// The fold `boss car fold` records: the claim, then the mark.
    async fn fold(&self) {
        let proof = FoldProof {
            evidence: "1 commit(s) carried".into(),
            source_head: SOURCE.into(),
            carrier_head: HEAD.into(),
        };
        let claim = car_fold::claim_writes(
            &self.packet(&self.car).await,
            &self.packet(&self.carrier).await,
            TOKEN,
            &proof,
        )
        .unwrap();
        merge(&self.jobs, &self.carrier.1, claim.body).await;
        let mark = car_fold::fold_writes(
            &self.packet(&self.car).await,
            &self.packet(&self.carrier).await,
            &proof,
            TOKEN,
        )
        .unwrap();
        merge(&self.jobs, &self.car.1, mark.body).await;
    }

    async fn packet(&self, (id, _): &(JobId, StepId)) -> Value {
        let job = self.jobs.get_job(id).await.unwrap().unwrap();
        let mut packet = serde_json::to_value(&job).unwrap();
        packet["steps"] = serde_json::to_value(self.jobs.list_steps(id).await.unwrap()).unwrap();
        packet
    }

    /// A car's review-step metadata as the STORE holds it.
    async fn review(&self, (_, step): &(JobId, StepId)) -> Value {
        self.jobs.get_step(step).await.unwrap().unwrap().metadata
    }

    async fn set_job(&self, (id, _): &(JobId, StepId), status: JobStatus, metadata: Value) {
        let mut job = self.jobs.get_job(id).await.unwrap().unwrap();
        job.status = status;
        for (key, value) in object(metadata) {
            job.metadata[key] = value;
        }
        self.jobs.update_job(&job).await.unwrap();
    }

    async fn end_review(&self, (_, step): &(JobId, StepId), status: StepStatus) {
        let mut step = self.jobs.get_step(step).await.unwrap().unwrap();
        step.status = status;
        self.jobs.update_step(&step).await.unwrap();
    }

    async fn ask_as(&self, who: &str, body: Value) -> TestResponse {
        TestRequest::post(format!("/api/jobs/{}/unfold", self.car.0))
            .as_user(who, "platform-admin")
            .json(&body)
            .send(&self.app)
            .await
    }

    fn ask(&self) -> Value {
        json!({ "why": WHY, "folded_into": self.carrier.0.to_string() })
    }

    async fn undo(&self) -> TestResponse {
        self.ask_as("emp-david", self.ask()).await
    }

    /// The door refuses, names `needle`, and writes nothing on either car.
    async fn refuses(&self, who: &str, body: Value, status: StatusCode, needle: &str) {
        let before = (
            self.review(&self.car).await,
            self.review(&self.carrier).await,
        );
        let events = self.jobs.recorded_events().len();
        let answer = self.ask_as(who, body).await;
        answer.assert_status(status);
        let said = answer.body_text();
        assert!(said.contains(needle), "{needle:?} not in {said}");
        let after = (
            self.review(&self.car).await,
            self.review(&self.carrier).await,
        );
        assert_eq!(before, after, "a refusal writes nothing: {said}");
        assert_eq!(self.jobs.recorded_events().len(), events, "{said}");
    }

    /// The car reads unfolded and STILL HELD, by its own hold.
    async fn assert_unfolded_and_held(&self) -> Value {
        let md = self.review(&self.car).await;
        for key in [FOLDED_INTO, FOLD_EVIDENCE, FOLD_CLAIM, FOLD_HEADS] {
            assert!(md.get(key).is_none(), "{key} is gone: {md}");
        }
        assert_eq!(md["hold"], json!(HOLD), "{md}");
        assert!(md.get(boss_jobs::car::RELEASE).is_none(), "{md}");
        md
    }
}

/// THE UNDO: the mark cleared, its record credited to the request's own
/// caller, the car still held, and the carrier's claim withdrawn.
#[tokio::test]
async fn a_person_undoes_a_fold_and_the_car_stays_held() {
    let yard = Yard::folded().await;
    let answer = yard.undo().await;
    answer.assert_status(StatusCode::OK);
    let md = yard.assert_unfolded_and_held().await;
    let record = &md[UNFOLDED];
    assert_eq!(record["from"], json!(yard.carrier.0.to_string()));
    assert_eq!(record["by"], json!("emp-david"), "the caller, {record}");
    assert_eq!(record["why"], json!(WHY));
    assert_eq!(record["claim"], json!(TOKEN));
    assert_eq!(record["heads"]["carrier"], json!(HEAD));
    let carrier = yard.review(&yard.carrier).await;
    assert!(carrier.get(CARRIES).is_none(), "{carrier}");
    assert_eq!(carrier["hold"], json!(HOLD), "the carrier keeps its hold");

    let said: Value = answer.assert_json();
    assert_eq!(said["car"], json!(yard.car.0.to_string()));
    assert_eq!(said["branch"], json!("fix/folded"));
    assert_eq!(said["unfolded"], *record);
    assert_eq!(said["claim"], json!("withdrawn"));
    assert_eq!(said["hold"], json!(HOLD));
}

/// The body says why and which fold; nothing else is accepted, and a
/// caller with no name is refused before anything is read.
#[tokio::test]
async fn an_undo_says_why_and_who() {
    let yard = Yard::folded().await;
    let into = yard.carrier.0.to_string();
    for body in [
        json!({}),
        json!({ "why": WHY }),
        json!({ "folded_into": into }),
        json!({ "why": "  ", "folded_into": into }),
        json!({ "why": WHY, "folded_into": into, "by": "emp-someone" }),
    ] {
        yard.refuses("emp-david", body, StatusCode::UNPROCESSABLE_ENTITY, "why")
            .await;
    }
    yard.refuses(
        User::ANONYMOUS_ID,
        yard.ask(),
        StatusCode::UNAUTHORIZED,
        "unnamed",
    )
    .await;
}

/// THE FOLD THAT WAS READ IS THE FOLD THAT IS UNDONE: a car folded into
/// another carrier since the asker read it keeps that fold.
#[tokio::test]
async fn an_undo_ends_only_the_fold_it_names() {
    let yard = Yard::folded().await;
    let mut body = yard.ask();
    body["folded_into"] = json!("a0000000-0000-4000-8000-000000000000");
    yard.refuses("emp-david", body, StatusCode::CONFLICT, "a0000000")
        .await;
    // The caller's text is cut by character: a byte cut panics on this.
    let mut body = yard.ask();
    body["folded_into"] = json!("wagons–number–nine");
    yard.refuses("emp-david", body, StatusCode::CONFLICT, "wagons–n")
        .await;

    // ...and one that changes under the write is refused there.
    let newer = json!({ FOLD_CLAIM: "token-2" });
    *yard.race.lock().unwrap() = Some((1, OnWrite::Merge(yard.car.1, newer)));
    let answer = yard.undo().await;
    answer.assert_status(StatusCode::CONFLICT);
    assert!(
        answer.body_text().contains("Nothing was written"),
        "{}",
        answer.body_text()
    );
    let md = yard.review(&yard.car).await;
    assert_eq!(md[FOLDED_INTO], json!(yard.carrier.0.to_string()));
    assert_eq!(md[FOLD_CLAIM], json!("token-2"));
    assert!(md.get(UNFOLDED).is_none(), "{md}");
}

#[tokio::test]
async fn a_car_that_is_not_folded_or_is_closed_is_refused_by_name() {
    let yard = Yard::folded().await;
    yard.set_job(
        &yard.car,
        JobStatus::Closed,
        json!({ "outcome": "abandoned" }),
    )
    .await;
    yard.refuses("emp-david", yard.ask(), StatusCode::CONFLICT, "is closed")
        .await;

    let yard = Yard::folded().await;
    yard.undo().await.assert_status(StatusCode::OK);
    yard.refuses(
        "emp-david",
        yard.ask(),
        StatusCode::CONFLICT,
        "nothing to undo",
    )
    .await;
}

/// A CARRIER THAT LANDED THE HEAD THE FOLD PROVED put the car's commits
/// on main, so the car is retired, never put back at the dock. One aboard
/// a train is about to. Neither is undone.
#[tokio::test]
async fn a_fold_whose_carrier_landed_or_is_riding_is_not_undone() {
    let yard = Yard::folded().await;
    let train = json!({ "train": "7a7a7a7a-0000-4000-8000-000000000000" });
    yard.set_job(&yard.carrier, JobStatus::Open, train).await;
    yard.refuses(
        "emp-david",
        yard.ask(),
        StatusCode::CONFLICT,
        "aboard train",
    )
    .await;
    for (status, landing) in [
        // A landing that names no head shows nothing: still refused.
        (JobStatus::Open, json!({ "merged": "true" })),
        (JobStatus::Open, json!({ "boarded_head": HEAD })),
        (JobStatus::Closed, json!({ "outcome": "merged" })),
    ] {
        yard.set_job(&yard.carrier, status, landing).await;
        yard.refuses("emp-david", yard.ask(), StatusCode::CONFLICT, "has landed")
            .await;
    }
}

/// A CARRIER WHOSE LANDING DOES NOT CARRY THE CAR leaves the undo as the
/// only road back: it landed another head than the fold proved, main lost
/// its landing, or it was abandoned. Its review step is finished by then,
/// so the claim on it cannot be withdrawn and need not be: no finished
/// car is folded. The CLI's undo reported that as a failure.
#[tokio::test]
async fn a_fold_whose_carrier_did_not_carry_it_is_undone() {
    for (status, review, metadata) in [
        (
            JobStatus::Closed,
            StepStatus::Skipped,
            json!({ "abandoned": "true", "outcome": "abandoned" }),
        ),
        (
            JobStatus::Open,
            StepStatus::Completed,
            json!({ "merged": "true", "boarded_head": OTHER_HEAD }),
        ),
        (
            JobStatus::Closed,
            StepStatus::Completed,
            json!({ "merged": "true", "boarded_head": HEAD, "unlanded": "true" }),
        ),
    ] {
        let yard = Yard::folded().await;
        yard.end_review(&yard.carrier, review).await;
        yard.set_job(&yard.carrier, status, metadata.clone()).await;
        let answer = yard.undo().await;
        answer.assert_status(StatusCode::OK);
        yard.assert_unfolded_and_held().await;
        let said: Value = answer.assert_json();
        assert!(
            said["claim"]
                .as_str()
                .is_some_and(|c| c.starts_with("left standing")),
            "{metadata}: {said}"
        );
    }
}

/// A RETIREMENT STOPPED PART-WAY is not an undone fold: an arrival
/// finishes it, so the undo leaves it alone and says so.
#[tokio::test]
async fn a_car_being_retired_is_not_undone() {
    let yard = Yard::folded().await;
    let unfold = car_fold::retire_unfold(
        &yard.packet(&yard.car).await,
        boss_jobs::car_retire::LANDED_TWIN_SLUG,
    )
    .unwrap();
    merge(&yard.jobs, &yard.car.1, unfold.body).await;
    yard.refuses(
        "emp-david",
        yard.ask(),
        StatusCode::CONFLICT,
        "being retired",
    )
    .await;
}

/// THE RELEASE DOOR'S JUDGEMENT OF THE ACTOR, over a fold: a reserved car
/// answers only its own actor, and no automation acts on an operator's stop.
#[tokio::test]
async fn a_reserved_or_stopped_car_is_undone_only_by_who_may_release_it() {
    let yard = Yard::folded().await;
    merge(
        &yard.jobs,
        &yard.car.1,
        json!({ boss_jobs::car::RELEASER: "emp-david" }),
    )
    .await;
    yard.refuses(
        "agent-codex",
        yard.ask(),
        StatusCode::CONFLICT,
        "reserved for emp-david",
    )
    .await;
    yard.undo().await.assert_status(StatusCode::OK);
    let md = yard.assert_unfolded_and_held().await;
    assert_eq!(md[boss_jobs::car::RELEASER], json!("emp-david"));

    let yard = Yard::folded().await;
    merge(
        &yard.jobs,
        &yard.car.1,
        json!({ boss_jobs::car::OPERATOR_STOP: "true" }),
    )
    .await;
    yard.refuses(
        "rule:some-rule",
        yard.ask(),
        StatusCode::CONFLICT,
        "operator_stop",
    )
    .await;
}

/// A folded car that reads UNHELD would board on its own the moment its
/// fold ended, so the undo refuses it until it is held.
#[tokio::test]
async fn an_unheld_folded_car_is_held_before_its_fold_is_undone() {
    let yard = Yard::folded().await;
    merge(&yard.jobs, &yard.car.1, json!({ "hold": null })).await;
    yard.refuses("emp-david", yard.ask(), StatusCode::CONFLICT, "NOT HELD")
        .await;
}

/// PARTIAL FAILURE NAMES WHAT IT LEFT: the mark cleared and the claim's
/// withdrawal refused, the answer says the car is unfolded and held and
/// the claim stands, and the same request again finishes it.
#[tokio::test]
async fn an_undo_that_stops_between_its_writes_says_what_stands_and_is_finished() {
    let yard = Yard::folded().await;
    *yard.race.lock().unwrap() = Some((2, OnWrite::Deny));
    let answer = yard.undo().await;
    answer.assert_status(StatusCode::FORBIDDEN);
    let said = answer.body_text();
    for needle in ["is unfolded", "still held", "STILL STANDS", "again"] {
        assert!(said.contains(needle), "{needle:?} not in {said}");
    }
    let record = yard.assert_unfolded_and_held().await[UNFOLDED].clone();
    assert_eq!(
        car_fold::claim_tokens(&yard.packet(&yard.carrier).await, &yard.car.0.to_string()),
        vec![TOKEN.to_string()]
    );

    let again = yard.undo().await;
    again.assert_status(StatusCode::OK);
    assert_eq!(again.assert_json::<Value>()["claim"], json!("withdrawn"));
    assert!(yard.review(&yard.carrier).await.get(CARRIES).is_none());
    assert_eq!(
        yard.review(&yard.car).await[UNFOLDED],
        record,
        "finishing it writes nothing on the car"
    );
}

/// The claim's withdrawal is planned again when the carrier's step moves
/// under it, and takes only this fold's token.
#[tokio::test]
async fn a_carrier_that_moves_under_the_withdrawal_keeps_every_other_claim() {
    let yard = Yard::folded().await;
    let other = json!({ CARRIES: {
        (yard.car.0.to_string()): { "branch": "fix/folded", "claims": [TOKEN], "head": HEAD },
        "b0000000-0000-4000-8000-000000000000": { "branch": "fix/b", "claims": ["t-b"], "head": HEAD },
    } });
    *yard.race.lock().unwrap() = Some((2, OnWrite::Merge(yard.carrier.1, other)));
    yard.undo().await.assert_status(StatusCode::OK);
    assert_eq!(
        car_fold::carries(&yard.packet(&yard.carrier).await),
        vec!["b0000000-0000-4000-8000-000000000000".to_string()]
    );
}
