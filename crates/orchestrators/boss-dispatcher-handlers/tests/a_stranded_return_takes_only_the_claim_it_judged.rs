//! A review goes back to its station only as the claim or nomination the
//! return JUDGED (review a966ff88 F1 of car bed7275c; backlog efe5454e).
//!
//! THE DEFECT. `jobs.return_stranded_review` sent two writes: a merge
//! judged on the step's metadata, then a status PUT that cleared the
//! holder and was judged on nothing. A step that went ready and was taken
//! or named again between them lost its new holder, while the new
//! nomination's record stayed: one step, two destinations.
//!
//! Every case runs the handler against the real jobs router over a
//! socket. The writes in between go through the same router, at the last
//! moment before the write that moves the step.

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_dispatcher::rules::expr::Value as Arg;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_dispatcher_handlers::handlers::jobs_return_stranded_review::JobsReturnStrandedReview;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// The car's latest editor, which may not review it.
const EDITOR: &str = "agent-codex";
/// The seat whose claim or nomination the return judges.
const REVIEWER: &str = "agent-claude-b";
/// Another seat that may review it.
const OTHER: &str = "agent-claude";
const REVIEWED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HELD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TICK: &str = "2026-12-25T13:15:00Z";

/// What happens at the last moment before the write that moves the step.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Between {
    Nothing,
    /// Another tick returns it, then a hand names [`OTHER`].
    ReturnedThenNamed,
    /// Another tick returns it, then [`OTHER`] claims it.
    ReturnedThenClaimed,
    /// Another tick returns it, then the same reviewer is assigned it and
    /// claims it again. A claim by the holder it was assigned to keeps the
    /// run edge (9562f6df), so holder, edge and held head read as before.
    ReturnedThenClaimedAgain,
    /// A hand names [`OTHER`] over the standing nomination.
    NamedAgain,
    /// A hand names the same nominee afresh, which starts its bound again.
    NominationRenewed,
    /// The nominee claims the step it was named to.
    NomineeClaims,
    /// A dispatch ties its new run to the step.
    RunTied,
    /// The car's hold moves to another head.
    HeldAgain,
    /// A release lifts the hold at the head it stands at.
    HoldLifted,
    /// Its release is reserved to a named releaser.
    Reserved,
    /// The run on the edge publishes its verdict, closed as it is.
    VerdictPublished,
    /// The write never reaches the API, once.
    Lost,
    /// The API predates the review's return.
    OldApi,
}

/// One served car: the board, the step under test, and every request that
/// was not a read, with its answer.
struct Floor {
    jobs: Arc<InMemoryJobs>,
    app: Router,
    base: String,
    car: Job,
    step: Step,
    writes: Arc<Mutex<Vec<(String, StatusCode)>>>,
    /// The step as the interleaved writes left it.
    left: Arc<Mutex<Option<Step>>>,
}

fn actor(id: &str) -> String {
    json!({"id": id, "role": "platform-admin", "access_tier": "operator",
           "territory_account_ids": [], "direct_report_ids": []})
    .to_string()
}

async fn send(app: &Router, who: &str, method: Method, uri: &str, body: Value) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", actor(who))
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

/// The return as the dispatcher before this change sends it: the merge,
/// then the status. Both must still land on this API.
async fn older_return(app: &Router, step_uri: &str) {
    let note = json!({
        "returned_to_station": {"reason": "repaired", "at": "2026-12-25T13:14:59Z"},
        "lapsed": {"at": "2026-12-25T13:14:59Z"}, "nomination_requested": null,
    });
    let merge = format!("{step_uri}/metadata");
    let who = "automation:rule:another-tick";
    let sent = send(app, who, Method::PATCH, &merge, note).await;
    assert_eq!(sent, StatusCode::NO_CONTENT, "the older merge");
    let put = json!({"status": "ready", "assignee_id": null});
    let sent = send(app, who, Method::PUT, step_uri, put).await;
    assert_eq!(sent, StatusCode::NO_CONTENT, "the older status write");
}

/// `boss step nominate`: the record, then the holder.
async fn name(app: &Router, step_uri: &str, who: &str) {
    let record = json!({"nomination_requested":
        {"assignee_id": who, "by": "emp-david", "why": "take it", "at": TICK}});
    let merge = format!("{step_uri}/metadata");
    let sent = send(app, "emp-david", Method::PATCH, &merge, record).await;
    assert_eq!(sent, StatusCode::NO_CONTENT, "the nomination's record");
    let put = json!({"assignee_id": who});
    let sent = send(app, "emp-david", Method::PUT, step_uri, put).await;
    assert_eq!(sent, StatusCode::NO_CONTENT, "the nomination's holder");
}

async fn claim(app: &Router, step_uri: &str, who: &str) {
    let uri = format!("{step_uri}/claim");
    let sent = send(app, who, Method::POST, &uri, json!({})).await;
    assert_eq!(sent, StatusCode::OK, "{who} claims");
}

async fn merge(app: &Router, step_uri: &str, patch: Value) {
    let uri = format!("{step_uri}/metadata");
    let sent = send(app, "emp-david", Method::PATCH, &uri, patch).await;
    assert_eq!(sent, StatusCode::NO_CONTENT, "the merge");
}

async fn interleave(app: &Router, jobs: &InMemoryJobs, step: &Step, uri: &str, between: Between) {
    match between {
        Between::ReturnedThenNamed => {
            older_return(app, uri).await;
            name(app, uri, OTHER).await;
        }
        Between::ReturnedThenClaimed => {
            older_return(app, uri).await;
            claim(app, uri, OTHER).await;
        }
        Between::ReturnedThenClaimedAgain => {
            older_return(app, uri).await;
            let put = json!({"assignee_id": REVIEWER});
            let sent = send(app, "emp-david", Method::PUT, uri, put).await;
            assert_eq!(sent, StatusCode::NO_CONTENT, "the assignment");
            claim(app, uri, REVIEWER).await;
        }
        Between::NamedAgain => name(app, uri, OTHER).await,
        Between::NominationRenewed => name(app, uri, REVIEWER).await,
        Between::NomineeClaims => claim(app, uri, REVIEWER).await,
        Between::RunTied => merge(app, uri, json!({"agent_run": "a-newer-run"})).await,
        Between::HeldAgain => merge(app, uri, json!({"hold_sha": "c".repeat(40)})).await,
        // What the hold and release doors leave on the step; they read a
        // gate and registries this floor does not stand up.
        Between::HoldLifted | Between::Reserved => {
            let (key, to) = match between {
                Between::HoldLifted => ("hold", json!(false)),
                _ => ("releaser", json!("emp-david")),
            };
            let mut row = jobs.get_step(&step.id).await.unwrap().unwrap();
            row.metadata[key] = to;
            jobs.update_step(&row).await.unwrap();
        }
        Between::VerdictPublished => {
            let run = step.metadata["agent_run"].as_str().unwrap();
            let review = json!({"review": {"car": step.job_id.to_string(),
                "verdict": "release", "reviewed_sha": HELD}});
            let run = format!("/api/jobs/{run}/metadata");
            let sent = send(app, REVIEWER, Method::PATCH, &run, review).await;
            assert_eq!(sent, StatusCode::NO_CONTENT, "the verdict");
        }
        Between::Nothing | Between::Lost | Between::OldApi => {}
    }
}

fn job(kind: &str, metadata: Value) -> Job {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "bosspipeline"),
        "a car and its runs",
        "emp-david",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 25).unwrap(),
    );
    job.metadata = metadata;
    job
}

/// [`floor_after`] a run that asked for changes.
async fn floor(
    status: StepStatus,
    holder: &str,
    nominated_at: Option<&str>,
    between: Between,
) -> Floor {
    floor_after(Some("changes"), status, holder, nominated_at, between).await
}

/// A held car edited by [`EDITOR`], its review step as `status` held by
/// `holder`. The run on the edge closed recording `verdict` at a head the
/// hold has moved past. `nominated_at` dates the record naming the holder.
async fn floor_after(
    verdict: Option<&str>,
    status: StepStatus,
    holder: &str,
    nominated_at: Option<&str>,
    between: Between,
) -> Floor {
    let jobs = Arc::new(InMemoryJobs::new());
    let mut editing = job("agent-run", json!({"agent": EDITOR}));
    editing.status = JobStatus::Closed;
    let mut car = job(
        "ship-a-change",
        json!({"built_by": EDITOR, "agent_run": editing.id.to_string()}),
    );
    car.status = JobStatus::Open;
    let mut reviewing = job("agent-run", json!({"agent": REVIEWER}));
    if let Some(verdict) = verdict {
        reviewing.metadata["review"] = json!({"car": car.id.to_string(),
            "verdict": verdict, "reviewed_sha": REVIEWED});
    }
    reviewing.status = JobStatus::Closed;
    for row in [&editing, &car, &reviewing] {
        jobs.create_job(row).await.unwrap();
    }
    let mut step = Step::new(car.id, "task", "Review the change", 1);
    step.spec_slug = Some("review".into());
    step.status = status;
    step.assignee_id = Some(holder.into());
    step.metadata = json!({
        "agent_profile": "reviewer", "agent_model": "opus-5-5",
        "agent_budget_usd": 3.0, "agent_effort": "high",
        "authority_role": "platform-admin", "hold": "trust boundary",
        "hold_sha": HELD, "agent_run": reviewing.id.to_string(),
    });
    if let Some(at) = nominated_at {
        step.metadata["nomination_requested"] =
            json!({"assignee_id": holder, "by": "emp-david", "why": "take it", "at": at});
    }
    jobs.add_step(&step).await.unwrap();

    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Update, Resource::step()),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState::minimal(
        jobs.clone(),
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));

    let writes: Arc<Mutex<Vec<(String, StatusCode)>>> = Arc::default();
    let left: Arc<Mutex<Option<Step>>> = Arc::default();
    let armed = Arc::new(Mutex::new(Some(between)));
    let served = {
        let (app, jobs, writes, left) = (app.clone(), jobs.clone(), writes.clone(), left.clone());
        let uri = format!("/api/jobs/{}/steps/{}", car.id, step.id);
        let step = step.clone();
        Router::new().fallback(move |request: Request| {
            let (app, jobs, writes, left) =
                (app.clone(), jobs.clone(), writes.clone(), left.clone());
            let (armed, uri, step) = (armed.clone(), uri.clone(), step.clone());
            async move {
                let (method, path) = (request.method().clone(), request.uri().path().to_string());
                // The agents registry has a router of its own.
                if path == "/api/agents" {
                    let rows = [EDITOR, REVIEWER, OTHER].map(|id| json!({"id": id}));
                    return axum::Json(json!({"data": rows, "total": 3})).into_response();
                }
                if method == Method::GET {
                    return app.oneshot(request).await.unwrap();
                }
                // The write that moves the step, whichever shape it has.
                let moves = path == uri || path == format!("{uri}/return-claim");
                let between = moves.then(|| armed.lock().unwrap().take()).flatten();
                let answer = match between {
                    Some(Between::Lost) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    Some(Between::OldApi) => {
                        // The body this route took before it knew a review.
                        let (parts, body) = request.into_parts();
                        let bytes = body.collect().await.unwrap().to_bytes();
                        let known =
                            serde_json::from_slice::<boss_jobs::step_release::ClaimReturn>(&bytes);
                        if path == uri || known.is_ok() {
                            let request = Request::from_parts(parts, Body::from(bytes));
                            app.oneshot(request).await.unwrap()
                        } else {
                            StatusCode::UNPROCESSABLE_ENTITY.into_response()
                        }
                    }
                    Some(between) => {
                        interleave(&app, &jobs, &step, &uri, between).await;
                        *left.lock().unwrap() = jobs.get_step(&step.id).await.unwrap();
                        app.oneshot(request).await.unwrap()
                    }
                    None => app.oneshot(request).await.unwrap(),
                };
                writes
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), answer.status()));
                answer as Response
            }
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    Floor {
        jobs,
        app,
        base,
        car,
        step,
        writes,
        left,
    }
}

impl Floor {
    /// The fifteen-minute sweep.
    async fn tick(&self, at: &str) -> Result<(), HandlerError> {
        let mut args = Self::args();
        args.push(("unclaimed_minutes".into(), Arg::Int(120)));
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "a-stranded-review-nomination-returns-to-its-station".into(),
            triggering_event_id: format!("clock-tick:{at}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": at}),
        };
        JobsReturnStrandedReview::new(self.base.clone())
            .invoke(&args, &ctx)
            .await
    }

    /// Its twin on the assignment marker.
    async fn marker(&self) -> Result<(), HandlerError> {
        let ctx = InvocationContext {
            event_timestamp: Some(TICK.parse().unwrap()),
            rule_name: "a-review-nominated-to-its-builder-returns-to-its-station".into(),
            triggering_event_id: "evt-assigned".into(),
            triggering_topic: "step.assigned.task".into(),
            event_payload: json!({"job_id": self.car.id, "step_id": self.step.id}),
        };
        JobsReturnStrandedReview::new(self.base.clone())
            .invoke(&Self::args(), &ctx)
            .await
    }

    fn args() -> Vec<(String, Arg)> {
        vec![
            ("kind".into(), Arg::String("ship-a-change".into())),
            ("profile".into(), Arg::String("reviewer".into())),
        ]
    }

    async fn now(&self) -> Step {
        self.jobs.get_step(&self.step.id).await.unwrap().unwrap()
    }

    fn writes(&self) -> Vec<(String, StatusCode)> {
        self.writes.lock().unwrap().clone()
    }

    fn uri(&self) -> String {
        format!("/api/jobs/{}/steps/{}", self.car.id, self.step.id)
    }
}

/// THE FINDING, from each state the handler judges. Whatever took or named
/// the step after the judgement keeps it, whole: the late return writes
/// nothing, and is no error.
#[tokio::test]
async fn a_newer_claim_or_nomination_keeps_the_step() {
    use Between::*;
    let old = Some("2026-12-25T09:00:00Z");
    let mut wrong = Vec::new();
    // A claim whose CHANGES a repair has answered; nominated or not.
    let claims = [None, old].into_iter().flat_map(|nominated| {
        [
            ReturnedThenNamed,
            ReturnedThenClaimed,
            ReturnedThenClaimedAgain,
            RunTied,
            HeldAgain,
        ]
        .map(|between| (StepStatus::Active, REVIEWER, nominated, false, between))
    });
    // A nomination nobody took, and one of the car's latest editor
    // answered on its marker.
    let nominations = [
        NamedAgain,
        NominationRenewed,
        NomineeClaims,
        RunTied,
        ReturnedThenNamed,
    ]
    .map(|between| (StepStatus::Ready, REVIEWER, old, false, between));
    let markers = [NamedAgain, RunTied, ReturnedThenClaimed]
        .map(|between| (StepStatus::Ready, EDITOR, Some(TICK), true, between));
    for (status, holder, nominated, marker, between) in claims.chain(nominations).chain(markers) {
        let case = format!("{status:?} {holder} nominated {nominated:?}: {between:?}");
        let floor = floor(status, holder, nominated, between).await;
        let fired = if marker {
            floor.marker().await
        } else {
            floor.tick(TICK).await
        };
        assert!(fired.is_ok(), "{case}: {fired:?}");
        let left = floor.left.lock().unwrap().clone().expect("it was judged");
        let now = floor.now().await;
        if (now.status, &now.assignee_id, &now.metadata)
            != (left.status, &left.assignee_id, &left.metadata)
        {
            wrong.push(format!(
                "{case}: left {:?} {:?}, now {:?} {:?}, nomination {}",
                left.status,
                left.assignee_id,
                now.status,
                now.assignee_id,
                now.metadata["nomination_requested"]
            ));
        }
    }
    assert!(wrong.is_empty(), "taken back:\n  {}", wrong.join("\n  "));
}

/// The two judgements that rest on more than the claim. A RELEASE its car
/// has moved past is taken back only while the car is held for a review: a
/// release that lifts the hold, or a reservation, ends that. And a run is
/// read as closed without a verdict only until it publishes one, which
/// leaves its id on the step as it was.
#[tokio::test]
async fn a_hold_or_a_verdict_that_moved_keeps_the_claim() {
    use Between::*;
    let mut wrong = Vec::new();
    for (verdict, between) in [
        (Some("release"), HoldLifted),
        (Some("release"), Reserved),
        (None, VerdictPublished),
    ] {
        let floor = floor_after(verdict, StepStatus::Active, REVIEWER, None, between).await;
        floor.tick(TICK).await.unwrap();
        let left = floor.left.lock().unwrap().clone().expect("it was judged");
        assert_ne!(left.metadata, floor.step.metadata, "{between:?} moved it");
        let now = floor.now().await;
        // Judged afresh, the claim stays: there is nothing to take back.
        floor.tick("2026-12-25T13:30:00Z").await.unwrap();
        if (now.status, &now.assignee_id, &now.metadata)
            != (left.status, &left.assignee_id, &left.metadata)
            || floor.writes().len() != 1
        {
            wrong.push(format!(
                "{between:?}: {:?} {:?}",
                now.status, now.assignee_id
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "taken back:
  {}",
        wrong.join(
            "
  "
        )
    );
}

/// The return itself, through the real router: ready, nobody's, the old
/// nomination off, the first round's run and its hold still on the step
/// for the release door, why beside them. The tick delivered again, and
/// the next one, write nothing.
#[tokio::test]
async fn a_review_goes_back_once_and_keeps_its_first_round() {
    for (status, holder, reason) in [
        (StepStatus::Active, REVIEWER, "repaired"),
        (StepStatus::Active, EDITOR, "builder"),
        (StepStatus::Ready, REVIEWER, "unclaimed"),
        (StepStatus::Ready, EDITOR, "builder"),
    ] {
        let old = Some("2026-12-25T09:00:00Z");
        let floor = floor(status, holder, old, Between::Nothing).await;
        floor.tick(TICK).await.unwrap();
        let now = floor.now().await;
        assert_eq!(now.status, StepStatus::Ready, "{reason}");
        assert_eq!(now.assignee_id, None, "{reason}");
        let md = &now.metadata;
        assert!(md.get("nomination_requested").is_none(), "{md}");
        assert_eq!(md["agent_run"], floor.step.metadata["agent_run"]);
        assert_eq!(md["hold_sha"], HELD);
        assert_eq!(md["returned_to_station"]["reason"], reason, "{md}");
        assert_eq!(md["returned_to_station"]["holder"], holder);
        assert_eq!(md["lapsed"]["holder"], holder);
        let once = vec![(
            format!("POST {}/return-claim", floor.uri()),
            StatusCode::NO_CONTENT,
        )];
        assert_eq!(floor.writes(), once, "{reason}: one write");
        for at in [TICK, "2026-12-25T13:30:00Z"] {
            floor.tick(at).await.unwrap();
            assert_eq!(floor.writes(), once, "{reason}: {at}");
        }
        // It is open to another seat, whose claim no later tick touches.
        claim(&floor.app, &floor.uri(), OTHER).await;
        floor.tick("2026-12-25T13:45:00Z").await.unwrap();
        assert_eq!(floor.now().await.assignee_id.as_deref(), Some(OTHER));
    }
}

/// A dispatcher that dies at its write, or an API too old to know this
/// return, leaves the step exactly as it was judged: no note, the holder
/// and nomination both standing. The next tick returns it.
#[tokio::test]
async fn a_return_that_does_not_land_leaves_the_step_whole() {
    let old = Some("2026-12-25T09:00:00Z");
    for between in [Between::Lost, Between::OldApi] {
        for (status, holder) in [(StepStatus::Active, REVIEWER), (StepStatus::Ready, EDITOR)] {
            let floor = floor(status, holder, old, between).await;
            assert!(floor.tick(TICK).await.is_err(), "{between:?} is said");
            let now = floor.now().await;
            assert_eq!(now.status, status, "{between:?}");
            assert_eq!(now.assignee_id.as_deref(), Some(holder), "{between:?}");
            assert_eq!(now.metadata, floor.step.metadata, "{between:?}");

            floor.tick("2026-12-25T13:30:00Z").await.unwrap();
            let now = floor.now().await;
            assert_eq!((now.status, now.assignee_id), (StepStatus::Ready, None));
        }
    }
}
