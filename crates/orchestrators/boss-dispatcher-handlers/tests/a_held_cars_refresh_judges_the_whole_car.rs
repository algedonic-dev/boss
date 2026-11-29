//! A GREEN RE-GATE JUDGES ITS CAR'S HOLD ON THE CAR READ WHOLE (backlog
//! 4a5630a3, measured 2026-11-29: cars 1d73da73 and f82e386f, eight
//! attempts each, every one refused over a hold that had not moved).
//!
//! The refresh found its car in the open-car list and judged the hold on
//! that row. A list row is SLIM — the jobs API leaves every step's
//! `metadata` out of it unless the read says `full=true` (ea80b5fd) — so
//! the judgement read no hold at all. Every unit test of the judgement
//! hands it a car with its metadata, which is why none of them saw it:
//! here the handler's own `invoke` is driven against the REAL jobs
//! router, and the car it refreshes is the one that router lists.

use std::sync::{Arc, Mutex};

use boss_core::job::{Job, JobId, JobStatus, Step, StepId, StepStatus, Subject};
use boss_dispatcher::rules::actor::dispatcher_actor_header;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_dispatcher_handlers::handlers::jobs_auto_park::JobsAutoPark;
use boss_jobs::{JobsRepository as _, car};
use serde_json::{Value, json};

const GATE_RUN: &str = "5e1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e4f";
const BRANCH: &str = "fix/a-held-car";
/// The head the car's hold was judged at, and the one the green tested.
const H1: &str = "299433653fb1";
const H2: &str = "df139b70aaaa";
const GATE_HOLD: &str = "trust-boundary car: waits for its adversarial review";
const REVIEW_HOLD: &str = "held for a review of 299433653fb1";

/// The gate the green came from: one that bound its hold to the head it
/// tested, one whose diff nothing read, one that placed no hold.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gate {
    Bound,
    Unread,
    Unheld,
}

/// What lands on the car after the router has answered `GET path`, and
/// before that answer reaches the handler: another door's write between
/// the refresh's read and its own.
#[derive(Clone, Debug)]
enum Landing {
    Merge(Value),
    Complete,
}

type Armed = Arc<Mutex<Option<(String, Landing)>>>;

struct Served {
    base: String,
    jobs: Arc<boss_jobs::InMemoryJobs>,
    car: JobId,
    review: StepId,
    armed: Armed,
    /// Every write the handler sent, as `METHOD /path`.
    writes: Arc<Mutex<Vec<String>>>,
}

/// A car at the dock carrying `review_md` on its review step, and a green
/// gate-run of its branch, behind the real jobs router.
async fn served(review: StepStatus, review_md: &Value, gate: Gate) -> Served {
    use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
    let job = |kind: &str, md: Value| {
        let mut job = Job::new(
            kind,
            Subject::new("custom", BRANCH),
            "a held car's re-gate",
            "emp-owner",
            boss_core::job::Priority::Standard,
            day,
        );
        job.status = JobStatus::Open;
        job.metadata = md;
        job
    };
    let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
    let car_job = job("ship-a-change", json!({ "branch": BRANCH }));
    jobs.create_job(&car_job).await.unwrap();
    let mut review_id = None;
    for (n, slug, title, status, md) in [
        (
            1,
            car::SCOPE_SLUG,
            car::SCOPE,
            StepStatus::Completed,
            json!({}),
        ),
        (
            2,
            car::BUILD_SLUG,
            car::BUILD,
            StepStatus::Completed,
            json!({}),
        ),
        (
            3,
            car::GATE_SLUG,
            car::GATE,
            StepStatus::Completed,
            json!({}),
        ),
        (4, car::REVIEW_SLUG, car::REVIEW, review, review_md.clone()),
    ] {
        let mut step = Step::new(car_job.id, "task", title, n);
        step.spec_slug = Some(slug.into());
        step.status = status;
        step.metadata = md;
        jobs.add_step(&step).await.unwrap();
        review_id = Some(step.id);
    }
    let mut md = json!({
        "branch": BRANCH, "sha": H2,
        "park_summary": "s", "park_excludes": "e", "park_test": "t", "park_verified": "v",
        "park_probe": "echo ok", "park_expect": "ok",
        "park_partial_item": "b8e75382-0000-0000-0000-000000000000",
    });
    if gate != Gate::Unheld {
        md["hold"] = json!(GATE_HOLD);
    }
    if gate == Gate::Unread {
        md[car::HOLD_UNBOUND] = json!(true);
    }
    let run =
        job("gate-run", md).with_id(JobId::from_uuid(uuid::Uuid::parse_str(GATE_RUN).unwrap()));
    jobs.create_job(&run).await.unwrap();

    let policy: Arc<dyn PolicyClient> = Arc::new(
        [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ]
        .into_iter()
        .fold(FakePolicyClient::builder(), |p, (action, resource)| {
            p.allow("platform-admin", action, resource, Scope::All)
        })
        .build(),
    );
    let bus = boss_testing::RecordingEventBus::new();
    let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
    let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
        jobs.clone(),
        bus,
        boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let review = review_id.expect("the car has its review step");
    let armed: Armed = Arc::default();
    let writes: Arc<Mutex<Vec<String>>> = Arc::default();
    let app = {
        let (armed, writes, jobs) = (armed.clone(), writes.clone(), jobs.clone());
        app.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let (armed, writes, jobs) = (armed.clone(), writes.clone(), jobs.clone());
                async move {
                    let path = request.uri().path().to_string();
                    let read = request.method() == axum::http::Method::GET;
                    if !read {
                        let sent = format!("{} {path}", request.method());
                        writes.lock().unwrap().push(sent);
                    }
                    let landing = {
                        let mut slot = armed.lock().unwrap();
                        if read && slot.as_ref().is_some_and(|(p, _)| *p == path) {
                            slot.take().map(|(_, landing)| landing)
                        } else {
                            None
                        }
                    };
                    let answer = next.run(request).await;
                    if let Some(landing) = landing {
                        land(&jobs, &review, &landing).await;
                    }
                    answer
                }
            },
        ))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Served {
        base,
        jobs,
        car: car_job.id,
        review,
        armed,
        writes,
    }
}

async fn land(jobs: &boss_jobs::InMemoryJobs, review: &StepId, landing: &Landing) {
    match landing {
        Landing::Merge(md) => {
            jobs.merge_step_metadata_at(
                review,
                md.as_object().unwrap(),
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::Automation("concurrent".into()),
                ),
            )
            .await
            .unwrap();
        }
        Landing::Complete => {
            let (mut step, read) = jobs.get_step_versioned(review).await.unwrap().unwrap();
            step.status = StepStatus::Completed;
            jobs.update_step_if_unchanged_at(&step, read, chrono::Utc::now(), &[])
                .await
                .unwrap();
        }
    }
}

impl Served {
    /// The green, through the handler's own `invoke`.
    async fn green(&self) -> Result<(), HandlerError> {
        let receipt = json!({"verdict": "green", "head": H2, "mode": "full", "fails": []});
        JobsAutoPark::new(
            self.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
        .invoke(
            &[],
            &InvocationContext {
                rule_name: "auto-park-on-gate-green".into(),
                triggering_event_id: "evt-green".into(),
                triggering_topic: "step.done.gate-verdict".into(),
                event_timestamp: Some(chrono::Utc::now()),
                event_payload: json!({
                    "job_id": GATE_RUN, "step_id": "verdict", "kind": "gate-verdict",
                    "metadata": {"verdict": "green", "receipt": receipt.to_string()},
                }),
            },
        )
        .await
    }

    fn arm(&self, path: String, landing: Landing) {
        *self.armed.lock().unwrap() = Some((path, landing));
    }

    fn car_path(&self) -> String {
        format!("/api/jobs/{}", self.car)
    }

    async fn review_md(&self) -> Value {
        let step = self.jobs.get_step(&self.review).await.unwrap().unwrap();
        step.metadata
    }

    async fn car_md(&self) -> Value {
        self.jobs
            .get_job(&self.car)
            .await
            .unwrap()
            .unwrap()
            .metadata
    }

    /// The refresh landed: the car carries the green's receipt.
    async fn refreshed(&self) -> bool {
        self.car_md().await["regate_receipt"]
            .as_str()
            .is_some_and(|r| r.contains(H2))
    }

    /// Nothing was written to the car: its row carries no receipt.
    async fn assert_not_refreshed(&self, case: &str) {
        assert_eq!(self.car_md().await, json!({ "branch": BRANCH }), "{case}");
    }
}

fn md_with(md: &Value, over: &Value) -> Value {
    let mut out = md.clone();
    let m = out.as_object_mut().unwrap();
    m.extend(over.as_object().unwrap().clone());
    m.retain(|_, v| !v.is_null());
    out
}

fn review_held() -> Value {
    json!({ "hold": REVIEW_HOLD, car::HOLD_SHA: H1 })
}

/// THE CONTROL the whole file rests on: the row the handler finds its car
/// in carries no step metadata, so a hold judged on it is no hold.
#[tokio::test]
async fn the_open_list_serves_the_held_cars_steps_without_their_metadata() {
    let s = served(StepStatus::Active, &review_held(), Gate::Bound).await;
    let url = format!("{}/api/jobs?kind=ship-a-change&status=open", s.base);
    let page: Value = reqwest::Client::new()
        .get(url)
        .header(
            "x-boss-user",
            dispatcher_actor_header("auto-park-on-gate-green"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = &page["data"][0];
    let review = car::find_step(row, car::REVIEW_SLUG, car::REVIEW)
        .unwrap_or_else(|| panic!("the car is listed: {page}"));
    assert!(review.get("metadata").is_none(), "{review}");
    assert_eq!(review[boss_core::job::SLIM_STEP_MARKER], json!(true));
}

/// The defect: a held car's re-gate moves the hold to the green's head
/// and the car carries its receipt — with its review ready or already
/// claimed, whichever gate it came from.
#[tokio::test]
async fn a_review_hold_moves_to_the_greens_head_and_the_car_is_refreshed() {
    for review in [StepStatus::Ready, StepStatus::Active] {
        for (gate, reason) in [
            (Gate::Bound, GATE_HOLD),
            (Gate::Unread, GATE_HOLD),
            (Gate::Unheld, REVIEW_HOLD),
        ] {
            let before = md_with(
                &review_held(),
                &json!({ "agent_run": "run-r", car::RELEASE: { "sha": "2b1591c1", "review": "r" } }),
            );
            let s = served(review, &before, gate).await;
            s.green().await.unwrap_or_else(|e| panic!("{gate:?}: {e}"));
            assert_eq!(
                s.review_md().await,
                md_with(&before, &json!({ "hold": reason, car::HOLD_SHA: H2 })),
                "{gate:?}"
            );
            assert!(s.refreshed().await, "{gate:?}");
        }
    }
}

/// A hold that names no head is nobody's review: a STOP, a person's hold,
/// a red train's, an unread diff's and a reserved release. Its words, its
/// marker and who its release waits on stand under every green. A bound
/// green records its review head beside them (949438f1) and nothing else;
/// an unread or unheld one writes nothing to the step at all.
#[tokio::test]
async fn an_unbound_hold_is_kept_exactly_under_every_green() {
    let red = car::judged_red_hold_head("34ee0219");
    for before in [
        json!({ "hold": "STOP: David reads this one first", car::OPERATOR_STOP: true }),
        json!({ "hold": "STOP: David reads this one first", car::OPERATOR_STOP: true,
                car::RELEASER: "emp-david" }),
        json!({ "hold": "David reads this one first" }),
        json!({ "hold": red }),
        json!({ "hold": "nothing read this diff: waits for a person" }),
        json!({ "hold": "waits for quiescence evidence", car::RELEASER: "agent-codex" }),
    ] {
        for gate in [Gate::Bound, Gate::Unread, Gate::Unheld] {
            let case = format!("{gate:?} over {before}");
            let s = served(StepStatus::Active, &before, gate).await;
            s.green().await.unwrap_or_else(|e| panic!("{case}: {e}"));
            let after = match gate {
                Gate::Bound => md_with(&before, &json!({ car::HOLD_SHA: H2 })),
                Gate::Unread | Gate::Unheld => before.clone(),
            };
            assert_eq!(s.review_md().await, after, "{case}");
            assert!(s.refreshed().await, "{case}");
        }
    }
}

/// A STOP placed over a live review hold keeps that hold's head
/// (8bd1bcf5), as the hold door writes it today. Its words, its marker
/// and its releaser stand; the head its review owes follows the green.
#[tokio::test]
async fn a_stop_over_a_review_hold_keeps_its_words_and_moves_only_the_review_head() {
    let before = json!({ "hold": "STOP: David reads this one first", car::OPERATOR_STOP: true,
                         car::RELEASER: "emp-david", car::HOLD_SHA: H1 });
    for gate in [Gate::Bound, Gate::Unread, Gate::Unheld] {
        let s = served(StepStatus::Ready, &before, gate).await;
        s.green().await.unwrap_or_else(|e| panic!("{gate:?}: {e}"));
        assert_eq!(
            s.review_md().await,
            md_with(&before, &json!({ car::HOLD_SHA: H2 })),
            "{gate:?}"
        );
        assert!(s.refreshed().await, "{gate:?}");
    }
}

/// A reservation beside a review hold with no STOP marker, as a hand hold
/// before 8bd1bcf5 left three live cars (2026-11-29): whom the release
/// waits on stands under every green. The hold's words are the gate's,
/// as `hold_write` has them for every review hold.
#[tokio::test]
async fn a_reserved_release_beside_a_review_hold_stays_reserved() {
    let before = md_with(&review_held(), &json!({ car::RELEASER: "agent-codex" }));
    for gate in [Gate::Bound, Gate::Unread, Gate::Unheld] {
        let s = served(StepStatus::Active, &before, gate).await;
        s.green().await.unwrap_or_else(|e| panic!("{gate:?}: {e}"));
        let after = s.review_md().await;
        assert_eq!(after[car::RELEASER], "agent-codex", "{gate:?}");
        assert_eq!(after[car::HOLD_SHA], H2, "{gate:?}");
        assert!(after["hold"].is_string(), "{gate:?}");
    }
}

/// THE GUARD STANDS (cd1f68c6, 949438f1). A hold that really moved
/// between the read that judged it and the write is refused, retryably;
/// what landed is kept and the car is not refreshed.
#[tokio::test]
async fn a_hold_that_moved_after_the_whole_read_is_still_refused() {
    for gate in [Gate::Bound, Gate::Unread, Gate::Unheld] {
        for landed in [
            json!({ "hold": "STOP", car::OPERATOR_STOP: true, car::RELEASER: "emp-david" }),
            json!({ "hold": null, car::RELEASE: { "sha": H1, "review": "7cb2438c" } }),
            json!({ "hold": car::judged_red_hold_head("34ee0219"), car::HOLD_SHA: null }),
        ] {
            let case = format!("{gate:?}, then {landed}");
            let s = served(StepStatus::Active, &review_held(), gate).await;
            s.arm(s.car_path(), Landing::Merge(landed.clone()));
            let Err(refused) = s.green().await else {
                panic!("{case}: the refresh landed over a hold it did not judge");
            };
            assert!(!refused.is_permanent(), "{case}: {refused}");
            assert!(
                refused.to_string().contains("nothing was written"),
                "{case}: {refused}"
            );
            assert!(
                s.armed.lock().unwrap().is_none(),
                "{case}: the write landed"
            );
            assert_eq!(
                s.review_md().await,
                md_with(&review_held(), &landed),
                "{case}"
            );
            s.assert_not_refreshed(&case).await;
        }
    }
}

/// A hold that moved between the LIST and the whole read is the hold the
/// refresh judges: a STOP placed there is kept, not refused.
#[tokio::test]
async fn a_stop_placed_after_the_list_is_the_hold_that_is_judged() {
    let stop = json!({ "hold": "STOP: wait", car::OPERATOR_STOP: true });
    for gate in [Gate::Bound, Gate::Unread, Gate::Unheld] {
        let s = served(StepStatus::Active, &review_held(), gate).await;
        s.arm("/api/jobs".into(), Landing::Merge(stop.clone()));
        s.green().await.unwrap_or_else(|e| panic!("{gate:?}: {e}"));
        assert_eq!(
            s.review_md().await,
            md_with(
                &md_with(&review_held(), &stop),
                &json!({ car::HOLD_SHA: H2 })
            ),
            "{gate:?}"
        );
    }
}

/// A held green over a car whose review completed is refused before it
/// writes anything: there is no open review left to carry the hold.
#[tokio::test]
async fn a_held_green_over_a_completed_review_is_refused_and_writes_nothing() {
    for gate in [Gate::Bound, Gate::Unread] {
        let s = served(StepStatus::Active, &review_held(), gate).await;
        s.arm("/api/jobs".into(), Landing::Complete);
        let refused = s
            .green()
            .await
            .expect_err("a completed review takes no hold");
        assert!(refused.is_permanent(), "{gate:?}: {refused}");
        assert!(
            refused.to_string().contains("no open review step"),
            "{gate:?}: {refused}"
        );
        assert_eq!(s.review_md().await, review_held(), "{gate:?}");
        s.assert_not_refreshed(&format!("{gate:?}")).await;
        assert_eq!(*s.writes.lock().unwrap(), Vec::<String>::new(), "{gate:?}");
    }
}
