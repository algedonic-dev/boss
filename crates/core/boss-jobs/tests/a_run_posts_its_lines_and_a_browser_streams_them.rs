//! A run says what it is doing and a browser follows it, through the
//! real router (feedback a4e440f3, design 5763e2ca, slice 1). What the
//! board keeps is pinned beside it, in `agent_runs/progress.rs`; here are
//! who may send, who may read, and what an open stream is told.
//!
//! Time is tokio's paused clock, so a stream's five-second check comes as
//! soon as nothing else is left to run.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::agents::InMemoryAgents;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest, TestResponse};
use futures::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const AGENT: &str = "agent-claude-b";
const LOGIN: &str = "claude-b@algedonic.dev";
const OTHER: &str = "agent-codex";

struct Server {
    jobs: Arc<InMemoryJobs>,
    bus: Arc<RecordingEventBus>,
    app: axum::Router,
}

/// A server over `jobs`, with nothing on its board yet.
fn server(jobs: Arc<InMemoryJobs>, agents: Option<InMemoryAgents>) -> Server {
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .allow("narrow", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState {
        agents: agents.map(|agents| Arc::new(agents) as _),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    Server { jobs, bus, app }
}

fn registered() -> Option<InMemoryAgents> {
    Some(
        InMemoryAgents::new()
            .with_agent(AGENT, [LOGIN])
            .with_agent(OTHER, ["codex@algedonic.dev"]),
    )
}

fn fresh() -> Server {
    server(Arc::new(InMemoryJobs::new()), registered())
}

fn signed(id: &str, role: &str) -> String {
    json!({
        "id": id,
        "role": role,
        "access_tier": "user",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

fn agent() -> String {
    signed(AGENT, "platform-admin")
}

fn david() -> String {
    signed("emp-david", "platform-admin")
}

/// `seqs` as the run would send them.
fn lines(seqs: std::ops::RangeInclusive<u64>) -> Value {
    let lines: Vec<Value> = seqs
        .map(|n| json!({ "seq": n, "at": "2026-12-27T04:00:00Z", "kind": "tool", "line": format!("step {n}") }))
        .collect();
    json!({ "lines": lines })
}

impl Server {
    /// An agent run whose building step stands at `status`.
    async fn run_at(&self, kind: &str, status: StepStatus) -> (JobId, Step) {
        let mut run = Job::new(
            kind,
            Subject::new("custom", "watched-run"),
            "A run someone watches",
            "emp-david",
            Priority::Standard,
            chrono::Utc::now().date_naive(),
        );
        run.status = JobStatus::Open;
        run.opened_at = Some(chrono::Utc::now());
        run.metadata = json!({ "agent": LOGIN, "profile": "builder" });
        let mut building = Step::new(run.id, "task", "Building", 0);
        building.spec_slug = Some("building".into());
        building.assignee_id = Some(AGENT.into());
        building.status = status;
        self.jobs.create_job(&run).await.expect("the run");
        self.jobs.add_step(&building).await.expect("its step");
        (run.id, building)
    }

    async fn building(&self) -> (JobId, Step) {
        self.run_at("agent-run", StepStatus::Active).await
    }

    async fn finish(&self, mut building: Step) {
        building.status = StepStatus::Completed;
        self.jobs.update_step(&building).await.expect("it ends");
    }

    async fn post(&self, run: JobId, user: Option<String>, body: &Value) -> TestResponse {
        let mut ask = TestRequest::post(format!("/api/agent-runs/{run}/progress")).json(body);
        if let Some(user) = user {
            ask = ask.header("x-boss-user", user);
        }
        ask.send(&self.app).await
    }

    /// Posted by the run's own agent, and taken.
    async fn said(&self, run: JobId, seqs: std::ops::RangeInclusive<u64>) {
        let last = *seqs.end();
        let answer = self.post(run, Some(agent()), &lines(seqs)).await;
        answer.assert_status(StatusCode::OK);
        assert_eq!(answer.assert_json::<Value>(), json!({ "held": last }));
    }

    async fn ask(
        &self,
        run: JobId,
        user: Option<String>,
        from: Option<u64>,
    ) -> axum::response::Response {
        let mut ask = Request::get(format!("/api/agent-runs/{run}/stream"));
        if let Some(user) = user {
            ask = ask.header("x-boss-user", user);
        }
        if let Some(from) = from {
            ask = ask.header("last-event-id", from.to_string());
        }
        self.app
            .clone()
            .oneshot(ask.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn watch(&self, run: JobId, from: Option<u64>) -> Watching {
        self.watch_as(run, david(), from).await
    }

    async fn watch_as(&self, run: JobId, user: String, from: Option<u64>) -> Watching {
        let answer = self.ask(run, Some(user), from).await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert_eq!(answer.headers()["content-type"], "text/event-stream");
        Watching {
            body: answer.into_body().into_data_stream(),
            read: String::new(),
        }
    }

    /// The status and body a reader is refused with.
    async fn refused(&self, run: JobId, user: Option<String>) -> (StatusCode, String) {
        let answer = self.ask(run, user, None).await;
        let status = answer.status();
        assert_ne!(status, StatusCode::OK, "it was let in");
        let body = axum::body::to_bytes(answer.into_body(), 4096)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

struct Watching {
    body: BodyDataStream,
    read: String,
}

impl Watching {
    /// The next event, as `(name, id, data)`; `None` once the stream has
    /// ended. Keep-alive comments are passed over.
    async fn next(&mut self) -> Option<(String, Option<u64>, Value)> {
        let quiet = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(end) = self.read.find("\n\n") {
                let frame: String = self.read.drain(..end + 2).collect();
                let field = |name: &str| {
                    let value = frame.lines().find_map(|l| l.strip_prefix(name));
                    value.map(|v| v.trim_start().to_string())
                };
                let Some(event) = field("event:") else {
                    continue;
                };
                return Some((
                    event,
                    field("id:").map(|id| id.parse().unwrap()),
                    serde_json::from_str(&field("data:").unwrap()).unwrap(),
                ));
            }
            // A stream that says nothing more fails the test rather than
            // hanging it: under the paused clock its keep-alives would
            // come for ever.
            let left = quiet.saturating_duration_since(tokio::time::Instant::now());
            let bytes = tokio::time::timeout(left, self.body.next())
                .await
                .expect("the stream went quiet")?
                .expect("the stream reads");
            self.read.push_str(std::str::from_utf8(&bytes).unwrap());
        }
    }

    async fn expect(&mut self, name: &str, data: Value) {
        let (event, id, said) = self.next().await.expect("an event");
        assert_eq!((event.as_str(), id, said), (name, None, data));
    }

    async fn expect_lines(&mut self, seqs: std::ops::RangeInclusive<u64>) {
        for n in seqs {
            let (event, id, said) = self.next().await.expect("a line");
            assert_eq!((event.as_str(), id), ("line", Some(n)), "{said}");
            assert_eq!(said, lines(n..=n)["lines"][0]);
        }
    }

    /// Waiting, with nothing left to say. Shorter than a stream's check.
    async fn is_waiting(&mut self) {
        let quiet = tokio::time::timeout(Duration::from_secs(1), self.next()).await;
        assert!(quiet.is_err(), "it said {quiet:?}");
    }

    async fn expect_end(&mut self) {
        assert_eq!(self.next().await, None, "the stream closed");
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_reader_is_replayed_what_was_said_then_follows_to_the_end() {
    let s = fresh();
    let (run, building) = s.building().await;
    s.said(run, 1..=3).await;

    let mut first = s.watch(run, None).await;
    first
        .expect("open", json!({ "held": 3, "lines": "held" }))
        .await;
    first.expect_lines(1..=3).await;
    // A second device, and a reload that had seen two lines.
    let mut second = s.watch(run, Some(2)).await;
    second
        .expect("open", json!({ "held": 3, "lines": "held" }))
        .await;
    second.expect_lines(3..=3).await;

    // As it is said, not at the stream's next check.
    first.is_waiting().await;
    second.is_waiting().await;
    let said = tokio::time::Instant::now();
    s.said(run, 4..=5).await;
    first.expect_lines(4..=5).await;
    second.expect_lines(4..=5).await;
    assert!(said.elapsed() < Duration::from_secs(1));

    // The run ends with a line no reader has taken yet.
    s.said(run, 6..=6).await;
    s.finish(building).await;
    for reader in [&mut first, &mut second] {
        reader.expect_lines(6..=6).await;
        reader.expect("ended", json!({ "held": 6 })).await;
        reader.expect_end().await;
    }
    // One who comes after is told the same, at once.
    let mut after = s.watch(run, Some(5)).await;
    after
        .expect("open", json!({ "held": 6, "lines": "held" }))
        .await;
    after.expect_lines(6..=6).await;
    after.expect("ended", json!({ "held": 6 })).await;
    after.expect_end().await;
}

/// A post admitted as the run ends may reach the board after a stream has
/// seen the end, so the stream looks once more before it says so.
#[tokio::test(start_paused = true)]
async fn the_last_line_of_a_run_that_just_ended_is_not_lost() {
    let s = fresh();
    let (run, building) = s.building().await;
    let mut reader = s.watch(run, None).await;
    reader
        .expect("open", json!({ "held": 0, "lines": "none" }))
        .await;
    // Not building, by a step let go: unlike an ended one it can be taken
    // up again, which stands for the post admitted just before.
    let mut let_go = building.clone();
    let_go.status = StepStatus::Ready;
    s.jobs.update_step(&let_go).await.unwrap();
    // Six seconds on, the stream has checked once and seen the end.
    let waiting = tokio::time::timeout(Duration::from_secs(6), reader.next()).await;
    assert!(waiting.is_err(), "it said {waiting:?} on its first check");
    s.jobs.update_step(&building).await.unwrap();
    s.said(run, 1..=1).await;
    s.finish(building).await;
    reader.expect_lines(1..=1).await;
    reader.expect("ended", json!({ "held": 1 })).await;
}

#[tokio::test(start_paused = true)]
async fn a_restart_is_told_to_the_reader_and_costs_it_no_line() {
    let before = fresh();
    let (run, _) = before.building().await;
    before.said(run, 1..=5).await;
    let mut reader = before.watch(run, None).await;
    reader.next().await;
    reader.expect_lines(1..=5).await;

    let after = server(before.jobs.clone(), registered());
    // The browser reconnects with the last line it saw.
    let mut reader = after.watch(run, Some(5)).await;
    reader
        .expect("open", json!({ "held": 0, "lines": "unknown" }))
        .await;
    let answer = after.post(run, Some(agent()), &lines(6..=7)).await;
    answer.assert_status(StatusCode::CONFLICT);
    let told = answer.assert_json::<Value>();
    assert_eq!(told["code"], "lines-missing", "{told}");
    assert_eq!(told["held"], 0, "{told}");
    // The run sends again from there, and nothing is seen twice.
    after.said(run, 1..=7).await;
    reader.expect_lines(6..=7).await;

    // A run opened since then that has not spoken is known to be silent.
    let (quiet, _) = after.building().await;
    let mut reader = after.watch(quiet, None).await;
    reader
        .expect("open", json!({ "held": 0, "lines": "none" }))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_reading_is_told_what_it_missed() {
    let s = fresh();
    let (run, building) = s.building().await;
    s.said(run, 1..=2).await;
    let mut stuck = s.watch(run, None).await;
    stuck.next().await;
    stuck.expect_lines(1..=1).await;
    // Every post is answered while it reads nothing.
    for hundred in 0..12 {
        let first = 3 + hundred * 100;
        s.said(run, first..=first + 99).await;
    }
    // Three to 1202 were sent on, and the newest thousand are kept.
    stuck.expect_lines(2..=2).await;
    stuck
        .expect("missing", json!({ "from": 3, "to": 202 }))
        .await;
    stuck.expect_lines(203..=1202).await;
    s.finish(building).await;
    stuck.expect("ended", json!({ "held": 1202 })).await;
}

#[tokio::test]
async fn only_the_runs_own_agent_sends_and_only_while_it_builds() {
    let s = fresh();
    let (run, building) = s.building().await;
    let body = lines(1..=1);
    let refused = async |s: &Server, run: JobId, user: Option<String>, want: StatusCode| {
        let answer = s.post(run, user, &body).await;
        assert_eq!(answer.status, want, "{}", answer.body_text());
        answer.body_text()
    };

    for (who, why) in [
        (
            Some(signed(OTHER, "platform-admin")),
            "the caller is agent-codex",
        ),
        (Some(david()), "emp-david is no registered agent"),
        (Some(signed(AGENT, "guest")), "names no actor"),
        (None, "names no actor"),
        (Some(signed(AGENT, "narrow")), "policy-denied"),
    ] {
        let said = refused(&s, run, who, StatusCode::FORBIDDEN).await;
        assert!(said.contains(why), "{why}: {said}");
        assert!(!said.contains("step 1"), "it repeats the line: {said}");
    }
    let said = refused(&s, JobId::new(), Some(agent()), StatusCode::NOT_FOUND).await;
    assert_eq!(said, "job not found");
    // A packet that is no run, held by the same agent.
    let (item, _) = s.run_at("backlog-item", StepStatus::Active).await;
    refused(&s, item, Some(agent()), StatusCode::NOT_FOUND).await;
    // An unreadable registry vouches for nobody.
    let dark = server(s.jobs.clone(), None);
    let said = refused(&dark, run, Some(agent()), StatusCode::SERVICE_UNAVAILABLE).await;
    assert!(said.contains("so the lines were not judged"), "{said}");

    // A run whose build has not begun, has ended, or is on a closed packet.
    let (early, _) = s.run_at("agent-run", StepStatus::Ready).await;
    let (late, _) = s.run_at("agent-run", StepStatus::Completed).await;
    let (shut, _) = s.building().await;
    let mut job = s.jobs.get_job(&shut).await.unwrap().unwrap();
    job.status = JobStatus::Closed;
    s.jobs.update_job(&job).await.unwrap();
    for run in [early, late, shut] {
        let said = refused(&s, run, Some(agent()), StatusCode::CONFLICT).await;
        assert!(said.contains("run-not-building"), "{said}");
    }

    // None of it was kept, and the run's agent is heard by either name.
    let mut reader = s.watch(run, None).await;
    reader
        .expect("open", json!({ "held": 0, "lines": "none" }))
        .await;
    s.said(run, 1..=1).await;
    let login = signed(LOGIN, "platform-admin");
    s.post(run, Some(login), &lines(2..=2))
        .await
        .assert_status(StatusCode::OK);
    s.finish(building).await;
    refused(&s, run, Some(agent()), StatusCode::CONFLICT).await;
}

#[tokio::test]
async fn a_post_is_bounded_and_may_carry_nothing_but_lines() {
    let s = fresh();
    let (run, _) = s.building().await;
    let with = |key: &str, value: Value| {
        let mut body = lines(1..=2);
        body["lines"][1][key] = value;
        body
    };
    let refused = async |body: Value, want: StatusCode, why: &str| {
        let answer = s.post(run, Some(agent()), &body).await;
        let said = answer.body_text();
        assert_eq!(answer.status, want, "{said}");
        assert!(said.contains(why), "{why}: {said}");
    };
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let long = "x".repeat(201);
    refused(with("line", json!(long)), unprocessable, "201 characters").await;
    refused(with("line", json!("a\nb")), unprocessable, "\"seq\":2").await;
    refused(with("seq", json!(5)), unprocessable, "line-refused").await;
    refused(with("input", json!("ls")), unprocessable, "unknown field").await;
    refused(
        with("kind", json!("output")),
        unprocessable,
        "unknown variant",
    )
    .await;
    refused(lines(1..=101), unprocessable, "too-many-lines").await;
    let huge = with("line", json!("x".repeat(300_000)));
    refused(huge, StatusCode::PAYLOAD_TOO_LARGE, "").await;

    let mut reader = s.watch(run, None).await;
    reader
        .expect("open", json!({ "held": 0, "lines": "none" }))
        .await;
    // The longest post a run may send fits: every character an escape.
    let widest: Vec<Value> = (1..=100)
        .map(|n| json!({ "seq": n, "at": "2026-12-27T04:00:00.123456789Z", "kind": "text", "line": "👩".repeat(200) }))
        .collect();
    let widest = json!({ "lines": widest })
        .to_string()
        .replace("👩", "\\ud83d\\udc69");
    TestRequest::post(format!("/api/agent-runs/{run}/progress"))
        .header("x-boss-user", agent())
        .header("content-type", "application/json")
        .raw_body(widest)
        .send(&s.app)
        .await
        .assert_status(StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn only_a_reader_of_the_runs_packet_watches_it() {
    let s = fresh();
    let (run, _) = s.building().await;
    s.said(run, 1..=1).await;
    let nowhere = JobId::new();
    let (item, _) = s.run_at("backlog-item", StepStatus::Active).await;
    let guest = boss_core::roles::ANONYMOUS_VISITOR_IDS[0];

    for who in [
        // No identity, and a role policy grants no packet read.
        None,
        Some(signed("emp-x", "unknown")),
        // A role that reads its own packets, and this is not one.
        Some(signed("emp-x", "narrow")),
        // A visitor an install lets read every packet.
        Some(signed(guest, "platform-admin")),
    ] {
        let there = s.refused(run, who.clone()).await;
        assert!(!there.1.contains("step 1"), "{there:?}");
        assert_eq!(
            there,
            s.refused(nowhere, who.clone()).await,
            "{who:?} can tell a real run from none"
        );
    }
    assert_eq!(
        s.refused(item, Some(david())).await,
        s.refused(nowhere, Some(david())).await,
    );
    // The run's owner, by a role that reads only its own.
    let owner = signed("emp-david", "narrow");
    let mut reader = s.watch_as(run, owner, None).await;
    reader.next().await;
    reader.expect_lines(1..=1).await;
}

#[tokio::test(start_paused = true)]
async fn an_open_stream_ends_when_its_reader_may_no_longer_read() {
    let s = fresh();
    let (run, _) = s.building().await;
    let mut reader = s.watch_as(run, signed("emp-david", "narrow"), None).await;
    reader.next().await;

    // While the packet cannot be read, no line goes out.
    s.jobs.fail_job_read(&run);
    reader.expect("unavailable", json!({})).await;
    s.jobs.restore_job_read(&run);
    s.said(run, 1..=1).await;
    s.jobs.fail_job_read(&run);
    reader.expect("unavailable", json!({})).await;
    s.jobs.restore_job_read(&run);
    reader.expect("available", json!({})).await;
    reader.expect_lines(1..=1).await;

    // A run that says nothing meanwhile is still told of (review a5a7ba1d
    // F1), or its page would go on saying it cannot be read.
    s.jobs.fail_job_read(&run);
    reader.expect("unavailable", json!({})).await;
    s.jobs.restore_job_read(&run);
    reader.expect("available", json!({})).await;

    let mut job = s.jobs.get_job(&run).await.unwrap().unwrap();
    job.owner_id = "emp-someone-else".into();
    s.jobs.update_job(&job).await.unwrap();
    reader.expect("gone", json!({})).await;
    s.said(run, 2..=2).await;
    reader.expect_end().await;
}

/// The gateway judges a session only as a request comes in, so a stream
/// does not outlast a quarter of an hour (review 0faf5c06 A1). It says
/// nothing as it ends: a browser told `ended` or `gone` stays away.
#[tokio::test(start_paused = true)]
async fn an_open_stream_ends_after_a_while_and_the_browser_takes_it_up_again() {
    let s = fresh();
    let (run, _) = s.building().await;
    s.said(run, 1..=2).await;
    for path in [format!("agent-runs/{run}"), format!("jobs/{run}")] {
        let began = tokio::time::Instant::now();
        let request = Request::get(format!("/api/{path}/stream"))
            .header("x-boss-user", david())
            .body(Body::empty())
            .unwrap();
        let answer = s.app.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK, "{path}");
        let mut body = answer.into_body().into_data_stream();
        let mut read = String::new();
        while let Some(bytes) = body.next().await {
            read.push_str(std::str::from_utf8(&bytes.unwrap()).unwrap());
            assert!(began.elapsed() < Duration::from_secs(16 * 60), "{path}");
        }
        assert!(began.elapsed() >= Duration::from_secs(15 * 60), "{path}");
        for closing in ["event: ended", "event: gone", "event: error"] {
            assert!(!read.contains(closing), "{path}: {read}");
        }
    }

    // From the last line it was sent, with none lost and none twice.
    s.said(run, 3..=3).await;
    let mut again = s.watch(run, Some(2)).await;
    again
        .expect("open", json!({ "held": 3, "lines": "held" }))
        .await;
    again.expect_lines(3..=3).await;
}

#[tokio::test(start_paused = true)]
async fn one_readers_streams_are_bounded_and_a_closed_one_frees_its_place() {
    let s = fresh();
    let (run, _) = s.building().await;
    let mut open = Vec::new();
    for _ in 0..16 {
        open.push(s.watch(run, None).await);
    }
    let (status, said) = s.refused(run, Some(david())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(said.contains("too-many-streams"), "{said}");
    // Another reader still has a place, and so has this one's next tab
    // once it closes one, whether or not that stream was ever read.
    s.watch_as(run, signed("emp-x", "platform-admin"), None)
        .await;
    open[0].next().await;
    open.remove(0);
    open.remove(0);
    s.watch(run, None).await;
}

#[tokio::test]
async fn what_a_run_says_is_on_no_record() {
    let s = fresh();
    let (run, _) = s.building().await;
    let standing = async || {
        (
            s.jobs.get_job(&run).await.unwrap(),
            s.jobs.list_steps(&run).await.unwrap(),
            s.jobs.recorded_events().len(),
            s.bus.event_count(),
        )
    };
    let before = standing().await;
    s.said(run, 1..=3).await;
    s.post(run, Some(agent()), &lines(9..=9))
        .await
        .assert_status(StatusCode::CONFLICT);
    let mut reader = s.watch(run, None).await;
    reader.next().await;
    reader.expect_lines(1..=3).await;
    assert_eq!(standing().await, before);
}
