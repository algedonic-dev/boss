//! The verb against the real jobs router over an in-memory store. The
//! conductor's half is written as it writes it, through
//! `check_request`'s own commands; the two halves together, the real check
//! line included, are in train/check_line/tests.rs.

use super::*;
use boss_core::job::{Priority, StepStatus, Subject};
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::check_request::ANSWER_KEY;
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{FakePolicyClient, Scope, controls};
use serde_json::{Map, json};
use std::sync::{Arc, Mutex};

const SEAT: &str = "agent-codex";
const BRANCH: &str = "feat/x";
const HEAD: &str = "14be611b5b7f262e11b19a053c111fd20885add9";
const MOVED: &str = "90ef364069fe304d367a766b89728979f19e169d";

/// A wait short enough to test, and long enough that only a test of a
/// bound comes to one.
const SHORT: Pace = Pace {
    every: Duration::from_millis(5),
    call: Duration::from_secs(20),
    unread: Duration::from_secs(20),
    longest: Duration::from_secs(40),
};

/// What becomes of a call the test names, in place of its answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// It never arrives.
    Lost,
    /// It arrives, and its answer is lost.
    LandsUnheard,
    /// It arrives, and its answer never ends.
    LandsAndHangs,
    /// It arrives, and a proxy answers 502 for it.
    LandsAnd502,
    /// It arrives, and its body is cut off.
    LandsCutOff,
    /// It arrives signed as somebody else.
    AsAnother,
}

struct Desk {
    base: String,
    http: crate::machine_http::MachineClient,
    store: Arc<InMemoryJobs>,
    run: Job,
    calls: Mutex<Vec<String>>,
    /// What happens to the writes, and to every read of the run.
    writes: Mutex<Option<Cut>>,
    reads: Mutex<Option<Cut>>,
    /// Another request that lands just before the next write arrives.
    first: Mutex<Option<Request>>,
}

/// One call as `actor`, over the wire.
pub(crate) async fn wire(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    (method, path, body): (Method, String, Option<Value>),
) -> Result<(StatusCode, Vec<u8>)> {
    let request = http
        .request(method, format!("{base}{path}"))
        .header("x-boss-user", crate::identity::header(actor));
    let request = match &body {
        Some(body) => request.json(body),
        None => request,
    };
    let answer = request.send().await?;
    Ok((answer.status(), answer.bytes().await?.to_vec()))
}

/// The verb, as `actor` on `run`, for the check line's own tests.
pub(crate) async fn ask_over(
    http: &crate::machine_http::MachineClient,
    base: &str,
    (actor, run): (&str, Uuid),
    (branch, head, check): (&str, &str, Check),
) -> Result<Value> {
    let api = async |method, path, body| wire(http, base, actor, (method, path, body)).await;
    let seat = Seat {
        api: &api,
        actor,
        run,
        pace: SHORT,
    };
    let (request, result) = seat.ask((branch, head, check), Uuid::new_v4()).await?;
    judged(&result, &request)?;
    Ok(result)
}

impl Desk {
    async fn new() -> Self {
        let store = Arc::new(InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let policy = [controls::READ_JOB, controls::UPDATE_JOB]
            .into_iter()
            .fold(FakePolicyClient::builder(), |policy, pair| {
                policy.allow("platform-admin", pair.action(), pair.resource(), Scope::All)
            })
            .build();
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            store.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            Arc::new(policy),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let run = run_of(
            &store,
            boss_jobs::agent_budget::RUN_KIND,
            StepStatus::Active,
        )
        .await;
        Self {
            base,
            http: crate::machine_http::MachineClient::unstamped(
                reqwest::Client::builder().no_proxy(),
            )
            .unwrap(),
            store,
            run,
            calls: Mutex::default(),
            writes: Mutex::default(),
            reads: Mutex::default(),
            first: Mutex::default(),
        }
    }

    async fn call(
        &self,
        actor: &str,
        method: Method,
        path: String,
        body: Option<Value>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        self.calls.lock().unwrap().push(format!("{method} {path}"));
        let write = method == Method::POST;
        let first = self.first.lock().unwrap().take_if(|_| write);
        if let Some(first) = first {
            self.stands(&first).await;
        }
        let cut = match write {
            true => *self.writes.lock().unwrap(),
            false => (*self.reads.lock().unwrap()).filter(|_| !path.contains("conditional")),
        };
        if cut == Some(Cut::Lost) {
            bail!("the connection was reset");
        }
        let actor = match cut {
            Some(Cut::AsAnother) => "agent-claude-b",
            _ => actor,
        };
        let (status, mut answer) =
            wire(&self.http, &self.base, actor, (method, path, body)).await?;
        match cut {
            Some(Cut::LandsUnheard) => bail!("the connection was reset"),
            Some(Cut::LandsAndHangs) => std::future::pending().await,
            Some(Cut::LandsAnd502) => return Ok((StatusCode::BAD_GATEWAY, b"no upstream".into())),
            Some(Cut::LandsCutOff) => answer.truncate(9),
            _ => {}
        }
        Ok((status, answer))
    }

    async fn ask_at(
        &self,
        actor: &str,
        pace: Pace,
        branch: &str,
        head: &str,
    ) -> Result<(Request, Value)> {
        self.ask_for(actor, pace, (branch, head, Check::Tests))
            .await
    }

    async fn ask_for(
        &self,
        actor: &str,
        pace: Pace,
        (branch, head, check): (&str, &str, Check),
    ) -> Result<(Request, Value)> {
        let api = async |method, path, body| self.call(actor, method, path, body).await;
        let seat = Seat {
            api: &api,
            actor,
            run: self.run_id(),
            pace,
        };
        seat.ask((branch, head, check), Uuid::new_v4()).await
    }

    /// What the record says of `request`, as the verb reads it.
    async fn look(&self, request: &Request) -> Said {
        let api = async |method, path, body| self.call(SEAT, method, path, body).await;
        let seat = Seat {
            api: &api,
            actor: SEAT,
            run: self.run_id(),
            pace: SHORT,
        };
        seat.look(request).await.unwrap()
    }

    async fn ask(&self) -> Result<(Request, Value)> {
        self.ask_at(SEAT, SHORT, BRANCH, HEAD).await
    }

    fn run_id(&self) -> Uuid {
        *self.run.id.inner().as_uuid()
    }

    /// The writes the verb sent since the last look.
    fn posts(&self) -> Vec<String> {
        let calls = std::mem::take(&mut *self.calls.lock().unwrap());
        calls
            .into_iter()
            .filter(|call| !call.starts_with("GET"))
            .collect()
    }

    fn request(&self, branch: &str, head: &str) -> Request {
        Request {
            schema: SCHEMA,
            id: Uuid::new_v4(),
            asked_by: SEAT.into(),
            run: self.run_id(),
            branch: branch.into(),
            head: head.into(),
            check: Check::Tests,
        }
    }

    async fn metadata(&self) -> Value {
        let run = self.store.get_job(&self.run.id).await.unwrap().unwrap();
        run.metadata
    }

    async fn writes_as(&self, actor: &str, command: &Command) {
        let stamp = EventStamp::new("jobs", actor.parse().unwrap());
        self.store
            .conditional_job_metadata_at(&self.run.id, command, None, &stamp)
            .await
            .unwrap();
    }

    /// `request` stands on the run, filed by its seat.
    async fn stands(&self, request: &Request) {
        let command = check_request::file(request, &self.metadata().await).unwrap();
        self.writes_as(SEAT, &command).await;
    }

    /// The conductor's answer to the request that stands.
    async fn answers(&self, outcome: CheckOutcome, result: Option<Value>) {
        let on = self.metadata().await;
        let answer = check_request::answer(&on[KEY], outcome);
        let mut command = check_request::write(&answer, &on).unwrap();
        command
            .patch
            .extend(result.map(|result| (RESULT_KEY.to_string(), result)));
        self.writes_as(CONDUCTOR, &command).await;
    }

    /// The conductor's write of how `job` ended.
    async fn ends(&self, job: &str, results: Map<String, Value>) {
        let command = check_request::end(&self.metadata().await, job, results).unwrap();
        self.writes_as(CONDUCTOR, &command).await;
    }

    /// `request`'s Job was created and ended with `result`.
    async fn ran(&self, request: &Request, result: &Value) {
        let job = request.job_name();
        self.answers(CheckOutcome::Created { job: job.clone() }, None)
            .await;
        self.ends(
            &job,
            Map::from_iter([(RESULT_KEY.to_string(), result.clone())]),
        )
        .await;
    }

    /// Whoever may update the run, through the plain merge door.
    async fn merge(&self, patch: Value) {
        let stamp = EventStamp::new("jobs", SEAT.parse().unwrap());
        self.store
            .merge_job_metadata_at(&self.run.id, patch.as_object().unwrap(), None, &stamp)
            .await
            .unwrap();
    }

    /// Wait for a request other than `before` to stand, and answer it.
    async fn conducts(&self, before: Option<Uuid>, status: &str, exit: i64) -> Request {
        loop {
            let standing = Request::read(&self.metadata().await[KEY]).ok();
            if let Some(request) = standing.filter(|it| Some(it.id) != before) {
                self.ran(&request, &result_of(&request, status, exit)).await;
                return request;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

async fn run_of(store: &InMemoryJobs, kind: &str, building: StepStatus) -> Job {
    let mut run = Job::new(
        kind,
        Subject::new("custom", "bosspipeline"),
        "run",
        "emp-david",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 26).unwrap(),
    );
    run.status = JobStatus::Open;
    run.metadata = json!({"agent": SEAT, "check_receipt": {"job": "its own"}});
    store.create_job(&run).await.unwrap();
    let mut step = Step::new(run.id, "task", "Building", 2).with_assignee(SEAT);
    step.spec_slug = Some("building".into());
    step.status = building;
    store.add_step(&step).await.unwrap();
    run
}

fn result_of(request: &Request, status: &str, exit: i64) -> Value {
    json!({"job": request.job_name(), "head": request.head, "status": status, "exit": exit})
}

fn text(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_is_asked_for_once_and_its_result_is_waited_for() {
    let desk = Desk::new().await;
    let (asked, answered) = tokio::join!(desk.ask(), desk.conducts(None, "passed", 0));
    let (request, result) = asked.unwrap();
    assert_eq!(request, answered);
    assert_eq!(
        (request.asked_by.as_str(), request.run),
        (SEAT, desk.run_id())
    );
    assert_eq!((request.branch.as_str(), &*request.head), (BRANCH, HEAD));
    assert_eq!(result, result_of(&request, "passed", 0));
    assert!(judged(&result, &request).is_ok());
    // One write, through the conditional door, and nothing but the request.
    let door = format!("POST /api/jobs/{}/metadata/conditional", desk.run.id);
    assert_eq!(desk.posts(), [door]);
    assert_eq!(desk.metadata().await["check_receipt"]["job"], "its own");
}

/// The conductor would refuse each of these, so none is written.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_actor_working_the_run_may_ask() {
    let mut desk = Desk::new().await;
    let other = desk
        .ask_at("agent-claude-b", SHORT, BRANCH, HEAD)
        .await
        .unwrap_err();
    assert!(
        text(&other).contains("agent-claude-b asked") && text(&other).contains("agent-codex"),
        "{other:#}"
    );
    let run_kind = boss_jobs::agent_budget::RUN_KIND;
    for (kind, building, says) in [
        (run_kind, StepStatus::Ready, "is not active"),
        (run_kind, StepStatus::Completed, "is not active"),
        ("backlog-item", StepStatus::Active, "not an agent run"),
    ] {
        desk.run = run_of(&desk.store, kind, building).await;
        let why = desk.ask().await.unwrap_err();
        assert!(text(&why).contains(says), "{says}: {why:#}");
        assert_eq!(desk.metadata().await.get(KEY), None);
    }
    assert!(desk.posts().is_empty(), "nothing was written");
}

/// Every way an answer can go missing after the write landed: the request is
/// found by its id, and the write is not sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_whose_answer_was_lost_is_found_by_its_id() {
    for cut in [
        Cut::LandsUnheard,
        Cut::LandsAndHangs,
        Cut::LandsAnd502,
        Cut::LandsCutOff,
    ] {
        let desk = Desk::new().await;
        *desk.writes.lock().unwrap() = Some(cut);
        let pace = Pace {
            call: Duration::from_secs(2),
            ..SHORT
        };
        let (asked, answered) = tokio::join!(
            desk.ask_at(SEAT, pace, BRANCH, HEAD),
            desk.conducts(None, "passed", 0)
        );
        let (request, result) = asked.unwrap_or_else(|why| panic!("{cut:?}: {why:#}"));
        assert_eq!(request.id, answered.id, "{cut:?}");
        assert_eq!(result["status"], "passed");
        assert_eq!(desk.posts().len(), 1, "{cut:?}: sent once");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_nobody_has_a_record_of_is_unknown_and_not_sent_again() {
    let desk = Desk::new().await;
    *desk.writes.lock().unwrap() = Some(Cut::Lost);
    let pace = Pace {
        unread: Duration::from_millis(60),
        ..SHORT
    };
    let why = desk.ask_at(SEAT, pace, BRANCH, HEAD).await.unwrap_err();
    assert!(text(&why).contains("was filed is unknown"), "{why:#}");
    assert!(text(&why).contains("holds no receipt"), "{why:#}");
    assert_eq!(desk.posts().len(), 1);
    assert_eq!(desk.metadata().await.get(KEY), None);
}

/// A request that lands between this one's read and its write: the server
/// refuses this one, and it is not looked for or waited on.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_write_says_why_and_leaves_the_other_request() {
    let desk = Desk::new().await;
    let other = desk.request("feat/y", MOVED);
    *desk.first.lock().unwrap() = Some(other.clone());
    let why = text(&desk.ask().await.unwrap_err());
    assert!(
        why.contains("refused and not filed") && why.contains("409"),
        "{why}"
    );
    let calls = desk.calls.lock().unwrap().clone();
    assert!(calls.last().unwrap().starts_with("POST"), "{calls:?}");
    assert_eq!(desk.metadata().await[KEY], json!(other));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_signed_as_somebody_else_is_said_at_once() {
    let desk = Desk::new().await;
    *desk.writes.lock().unwrap() = Some(Cut::AsAnother);
    let why = text(&desk.ask().await.unwrap_err());
    assert!(
        why.contains("signed the request as agent-claude-b"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_of_another_write_is_not_this_requests() {
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    let receipt = seat.receipt(SEAT, request.id).await.unwrap().unwrap();
    assert!(seat.filed(&receipt.command, &receipt).is_ok());
    let mut command = receipt.command.clone();
    command.patch[KEY]["head"] = json!(MOVED);
    assert!(seat.filed(&command, &receipt).is_err());
    let elsewhere = Seat {
        run: Uuid::new_v4(),
        ..seat
    };
    assert!(elsewhere.filed(&receipt.command, &receipt).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_still_owed_is_followed_and_never_replaced() {
    for created in [false, true] {
        let desk = Desk::new().await;
        let request = desk.request(BRANCH, HEAD);
        desk.stands(&request).await;
        let job = request.job_name();
        if created {
            desk.answers(CheckOutcome::Created { job: job.clone() }, None)
                .await;
            // The run's copy taken off it changes nothing.
            desk.merge(json!({ ANSWER_KEY: null })).await;
        }
        for (branch, head) in [("feat/y", HEAD), (BRANCH, MOVED)] {
            let why = desk
                .ask_at(SEAT, SHORT, branch, head)
                .await
                .unwrap_err()
                .to_string();
            assert!(why.contains("already waits") && why.contains(HEAD), "{why}");
        }
        let result = result_of(&request, "passed", 0);
        let results = Map::from_iter([(RESULT_KEY.to_string(), result.clone())]);
        let asked = if created {
            tokio::join!(desk.ask(), desk.ends(&job, results)).0
        } else {
            tokio::join!(desk.ask(), desk.ran(&request, &result)).0
        };
        assert_eq!(asked.unwrap(), (request, result));
        assert!(desk.posts().is_empty(), "nothing was filed");
    }
}

/// A head that passed or failed is answered off the record. Anything that
/// judged nothing leaves the run free to ask again, and so does a result
/// for another head.
#[tokio::test(flavor = "multi_thread")]
async fn a_judged_head_is_not_asked_about_twice() {
    for (status, exit) in [("passed", 0), ("failed", 101)] {
        let desk = Desk::new().await;
        let request = desk.request(BRANCH, HEAD);
        desk.stands(&request).await;
        desk.ran(&request, &result_of(&request, status, exit)).await;
        let (again, result) = desk.ask().await.unwrap();
        assert_eq!(
            (again, &result["status"]),
            (request.clone(), &json!(status))
        );
        assert!(desk.posts().is_empty(), "{status}: nothing was filed");

        let (asked, answered) = tokio::join!(
            desk.ask_at(SEAT, SHORT, BRANCH, MOVED),
            desk.conducts(Some(request.id), "passed", 0)
        );
        assert_eq!(asked.unwrap().0, answered);
        assert_eq!(desk.posts().len(), 1, "{status}: a new head is a new check");
    }
    for over in ["not-judged", "refused", "overtaken", "unknown"] {
        let desk = Desk::new().await;
        let request = desk.request(BRANCH, HEAD);
        desk.stands(&request).await;
        let (job, why) = (request.job_name(), "gone".to_string());
        match over {
            "refused" => desk.answers(CheckOutcome::Refused { why }, None).await,
            "overtaken" => desk.answers(CheckOutcome::Overtaken { why }, None).await,
            "unknown" => desk.answers(CheckOutcome::Unknown { job, why }, None).await,
            _ => desk.ran(&request, &result_of(&request, over, 75)).await,
        }
        let (asked, answered) =
            tokio::join!(desk.ask(), desk.conducts(Some(request.id), "passed", 0));
        assert_eq!(asked.unwrap().0, answered, "{over}");
        assert_eq!(desk.posts().len(), 1, "{over}: asked again under a new id");
    }
}

/// Whoever may update the run can write a pass on it. It is not one.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_only_the_run_shows_is_no_result() {
    for through_the_conditional_door in [false, true] {
        let desk = Desk::new().await;
        let request = desk.request(BRANCH, HEAD);
        desk.stands(&request).await;
        let on = desk.metadata().await;
        let pass = json!({ RESULT_KEY: result_of(&request, "passed", 0) });
        let pass = pass.as_object().unwrap().clone();
        let command = check_request::end(&on, &request.job_name(), pass).unwrap();
        if through_the_conditional_door {
            desk.writes_as(SEAT, &command).await;
        } else {
            desk.merge(Value::Object(command.patch)).await;
        }
        let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
        let seat = Seat {
            api: &api,
            actor: SEAT,
            run: desk.run_id(),
            pace: SHORT,
        };
        let why = text(&seat.wait(&request).await.unwrap_err());
        assert!(why.contains("no record of"), "{why}");
    }

    // A pass written over a red the conductor did record: the red stands.
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let red = result_of(&request, "failed", 101);
    desk.ran(&request, &red).await;
    desk.merge(json!({ RESULT_KEY: result_of(&request, "passed", 0) }))
        .await;
    assert_eq!(desk.ask().await.unwrap().1, red);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_end_without_a_result_is_said_with_its_reason() {
    for (case, says) in [
        ("refused", "refused: the cluster said no"),
        ("overtaken", "overtaken: the build ended first"),
        ("unknown", "the Job is not there"),
        ("ended", "no result is on its record"),
    ] {
        let desk = Desk::new().await;
        let answered = async {
            while desk.metadata().await.get(KEY).is_none() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let request = Request::read(&desk.metadata().await[KEY]).unwrap();
            let job = request.job_name();
            let outcome = match case {
                "refused" => CheckOutcome::Refused {
                    why: "the cluster said no".into(),
                },
                "overtaken" => CheckOutcome::Overtaken {
                    why: "the build ended first".into(),
                },
                "unknown" => CheckOutcome::Unknown {
                    job,
                    why: "the Job is not there".into(),
                },
                _ => CheckOutcome::Ended { job },
            };
            desk.answers(outcome, None).await;
        };
        let (asked, ()) = tokio::join!(desk.ask(), answered);
        let why = text(&asked.unwrap_err());
        assert!(why.contains(says), "{case}: {why}");
    }

    // One withdrawn ends in its first answer, with what it says beside it.
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let withdrawn = result_of(&request, "not-judged", 75);
    let job = request.job_name();
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    desk.answers(CheckOutcome::Ended { job }, Some(withdrawn.clone()))
        .await;
    assert_eq!(seat.wait(&request).await.unwrap(), withdrawn);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_runs_out_is_unknown_and_its_request_still_stands() {
    let desk = Desk::new().await;
    let pace = Pace {
        longest: Duration::from_millis(60),
        ..SHORT
    };
    let why = text(&desk.ask_at(SEAT, pace, BRANCH, HEAD).await.unwrap_err());
    assert!(why.contains("is unknown"), "{why}");
    let standing = Request::read(&desk.metadata().await[KEY]).unwrap();
    assert!(why.contains(&standing.id.to_string()), "{why}");

    // One that cannot be read is given up on sooner, and a read that never
    // answers is one that was not read.
    let pace = Pace {
        call: Duration::from_millis(50),
        unread: Duration::from_millis(60),
        ..SHORT
    };
    for cut in [Cut::Lost, Cut::LandsAndHangs, Cut::LandsAnd502] {
        *desk.reads.lock().unwrap() = Some(cut);
        let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
        let seat = Seat {
            api: &api,
            actor: SEAT,
            run: desk.run_id(),
            pace,
        };
        let wait = tokio::time::timeout(Duration::from_secs(10), seat.wait(&standing));
        let why = text(&wait.await.expect("the wait is bounded").unwrap_err());
        assert!(why.contains("was not read for"), "{cut:?}: {why}");
        assert!(why.contains("is unknown"), "{cut:?}: {why}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_fails_once_does_not_end_the_wait() {
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    *desk.reads.lock().unwrap() = Some(Cut::Lost);
    let answered = async {
        while desk.calls.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        *desk.reads.lock().unwrap() = None;
        desk.ran(&request, &result_of(&request, "passed", 0)).await;
    };
    let (result, ()) = tokio::join!(seat.wait(&request), answered);
    assert_eq!(result.unwrap()["status"], "passed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_replaced_or_on_a_closed_run_has_no_answer() {
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    let mut closed = desk.store.get_job(&desk.run.id).await.unwrap().unwrap();
    closed.status = JobStatus::Closed;
    let now = boss_clock_client::wall_now();
    let stored = desk.store.update_job_at(&closed, JobStatus::Open, now, &[]);
    stored.await.unwrap();
    let why = text(&seat.wait(&request).await.unwrap_err());
    assert!(why.contains("no longer open"), "{why}");

    let desk = Desk::new().await;
    desk.stands(&desk.request("feat/y", HEAD)).await;
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    let why = text(&seat.wait(&request).await.unwrap_err());
    assert!(why.contains("another request"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answers_receipt_is_the_standing_requests_or_nothing_is_said() {
    let desk = Desk::new().await;
    let request = desk.request(BRANCH, HEAD);
    desk.stands(&request).await;
    let job = "check-lane-00000000000000000000000000000000".to_string();
    let answer = check_request::answer(&json!(request), CheckOutcome::Ended { job });
    let mut command = check_request::write(&answer, &desk.metadata().await).unwrap();
    let pass = result_of(&request, "passed", 0);
    command.patch.insert(RESULT_KEY.into(), pass);
    desk.writes_as(CONDUCTOR, &command).await;
    let api = async |method, path, body| desk.call(SEAT, method, path, body).await;
    let seat = Seat {
        api: &api,
        actor: SEAT,
        run: desk.run_id(),
        pace: SHORT,
    };
    let why = text(&seat.look(&request).await.unwrap_err());
    assert!(why.contains("of another write"), "{why}");
}

/// A pass and a red are the request's own Job at the head it asked for.
#[test]
fn a_result_is_a_pass_or_a_red_only_for_the_job_and_head_asked_for() {
    let request = Request {
        schema: SCHEMA,
        id: Uuid::from_u128(7),
        asked_by: SEAT.into(),
        run: Uuid::from_u128(8),
        branch: BRANCH.into(),
        head: HEAD.into(),
        check: Check::Tests,
    };
    assert!(judged(&result_of(&request, "passed", 0), &request).is_ok());
    let red = judged(&result_of(&request, "failed", 101), &request).unwrap_err();
    assert!(!red.is::<NotJudged>() && text(&red).contains("101"));

    let with = |status: &str, exit: i64, key: &str, value: Value| {
        let mut result = result_of(&request, status, exit);
        result[key] = value;
        result
    };
    let mut none = vec![
        json!({}),
        json!(null),
        result_of(&request, "passed", 1),
        result_of(&request, "failed", 0),
        result_of(&request, "refused", 78),
        with("not-judged", 75, "reason", json!("the lane went away")),
        with("passed", 0, "exit", json!(null)),
    ];
    for (status, exit) in [("passed", 0), ("failed", 101)] {
        none.push(with(status, exit, "head", json!(MOVED)));
        none.push(with(status, exit, "head", json!(null)));
        none.push(with(status, exit, "job", json!("check-lane-other")));
    }
    for result in none {
        let why = judged(&result, &request).unwrap_err();
        assert!(why.is::<NotJudged>(), "{result}: {why:#}");
        if let Some(reason) = result["reason"].as_str() {
            assert!(text(&why).contains(reason), "{why:#}");
        }
    }
}

#[test]
fn a_caller_is_the_one_row_the_whole_registry_names() {
    let row = |id: &str, alias: &str| json!({"id": id, "aliases": [alias]});
    let registry = |rows: Vec<Value>, total: u64| json!({"data": rows, "total": total});
    let whole = registry(
        vec![row("agent-codex", "codex@x.dev"), row("agent-b", "b@x.dev")],
        2,
    );
    for caller in ["codex@x.dev", "agent-codex"] {
        assert_eq!(registered(caller, &whole).unwrap(), "agent-codex");
    }
    assert!(registered("nobody@x.dev", &whole).is_err());
    let twice = registry(vec![row("agent-a", "one"), row("agent-b", "one")], 2);
    assert!(registered("one", &twice).is_err());
    let part = registry(vec![row("agent-codex", "codex@x.dev")], 2);
    assert!(registered("agent-codex", &part).is_err());
    assert!(registered("agent-codex", &json!({})).is_err());
}

/// The wait outlasts the longest a request can be owed its result: its age
/// limit, then the Job's own deadline.
#[test]
fn the_longest_wait_outlasts_the_request_and_its_job() {
    let deadline = format!("\n  activeDeadlineSeconds: {JOB_DEADLINE}\n");
    assert!(crate::check::TEMPLATE.contains(&deadline));
    let owed = Duration::from_secs(GOOD_FOR.num_seconds() as u64 + JOB_DEADLINE);
    assert!(PACE.longest > owed && PACE.longest < owed + Duration::from_secs(3600));
    assert!(PACE.call < PACE.unread && PACE.unread < PACE.longest);
}

/// A seat needs no key to the cluster to ask: nothing here reaches for one.
#[test]
fn asking_never_reaches_for_the_cluster() {
    let source = include_str!("../check_ask.rs").to_lowercase();
    for word in ["kubectl", "check_host", "check::create", "check::render"] {
        assert!(!source.contains(word), "check_ask.rs names {word}");
    }
}

/// A pass says what passed. A result of tests is no pre-flight, and one that
/// names no check, as an older lane leaves it, is of tests.
#[test]
fn a_result_is_never_read_as_another_check() {
    let desk = |check| Request {
        schema: SCHEMA,
        id: Uuid::from_u128(7),
        asked_by: SEAT.into(),
        run: Uuid::from_u128(8),
        branch: BRANCH.into(),
        head: HEAD.into(),
        check,
    };
    let of = |request: &Request, status: &str, exit: i64, check: Option<Value>| {
        let mut result = result_of(request, status, exit);
        if let Some(check) = check {
            result["check"] = check;
        }
        judged(&result, request)
    };
    let (tests, pre_flight) = (desk(Check::Tests), desk(Check::PreFlight));
    for named in [None, Some(json!("tests"))] {
        assert!(of(&tests, "passed", 0, named.clone()).is_ok());
        for (status, exit) in [("passed", 0), ("failed", 101)] {
            let why = of(&pre_flight, status, exit, named.clone()).unwrap_err();
            assert!(why.is::<NotJudged>(), "{named:?} {status}: {why:#}");
            assert!(text(&why).contains("pre-flight"), "{why:#}");
        }
    }
    let named = |name: &str| Some(json!(name));
    assert!(of(&pre_flight, "passed", 0, named("pre-flight")).is_ok());
    let red = of(&pre_flight, "failed", 1, named("pre-flight")).unwrap_err();
    assert!(!red.is::<NotJudged>(), "{red:#}");
    // Refused, lost, timed out or partial: none is a pass or a red.
    for (status, exit) in [("refused", 78), ("not-judged", 75), ("passed", 1)] {
        let why = of(&pre_flight, status, exit, named("pre-flight")).unwrap_err();
        assert!(why.is::<NotJudged>(), "{status}: {why:#}");
    }
    for (request, other) in [
        (&tests, json!("pre-flight")),
        (&tests, json!("clippy")),
        (&tests, json!(null)),
        (&pre_flight, json!("clippy")),
        (&pre_flight, json!(null)),
    ] {
        let why = of(request, "passed", 0, Some(other.clone())).unwrap_err();
        assert!(why.is::<NotJudged>(), "{other}: {why:#}");
    }
}

/// Two checks of one head are two requests. One still owed is not taken for
/// the other or written over, and a pass of one is no answer to the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_pre_flight_is_not_the_tests_of_the_same_head() {
    let desk = Desk::new().await;
    let tests = desk.request(BRANCH, HEAD);
    desk.stands(&tests).await;
    let pre_flight = || desk.ask_for(SEAT, SHORT, (BRANCH, HEAD, Check::PreFlight));
    let why = pre_flight().await.unwrap_err().to_string();
    assert!(
        why.contains("already waits") && why.contains("tests"),
        "{why}"
    );
    assert!(desk.posts().is_empty());

    desk.ran(&tests, &result_of(&tests, "passed", 0)).await;
    let answered = async {
        let request = loop {
            match Request::read(&desk.metadata().await[KEY]) {
                Ok(request) if request.id != tests.id => break request,
                _ => tokio::time::sleep(Duration::from_millis(2)).await,
            }
        };
        let mut result = result_of(&request, "passed", 0);
        result["check"] = json!("pre-flight");
        desk.ran(&request, &result).await;
        request
    };
    let (asked, request) = tokio::join!(pre_flight(), answered);
    let (asked, result) = asked.unwrap();
    assert_eq!((&asked, asked.check), (&request, Check::PreFlight));
    assert!(judged(&result, &asked).is_ok());
    assert_eq!(desk.posts().len(), 1);
    // Asked again it is answered off the record, as the tests are.
    assert_eq!(pre_flight().await.unwrap().0, request);
    assert!(desk.posts().is_empty());
}

/// A conductor built before the choice refuses the record, and the verb
/// says so and passes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_conductors_refusal_is_no_pre_flight() {
    let desk = Desk::new().await;
    let request = Request {
        check: Check::PreFlight,
        ..desk.request(BRANCH, HEAD)
    };
    desk.stands(&request).await;
    let why = "a check request names a branch, its head and its run, and nothing else: \
               unknown field `check`";
    let refused = CheckOutcome::Refused { why: why.into() };
    desk.answers(refused, None).await;
    let said = desk.look(&request).await;
    assert_eq!(said, Said::Nothing(format!("refused: {why}")));
}
