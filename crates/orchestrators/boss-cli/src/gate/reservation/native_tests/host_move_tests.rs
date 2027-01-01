//! The one move of a waiting gate request (design ba7d80d1, backlog
//! 7fe00359), through whole resident passes and the real doors.
use super::*;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_jobs::gate_move::{self, HostMove};

/// The writes of one whole move, as the jobs API sees them.
const WRITES: usize = 6;

/// A request accepted for w-1 under a source run, with a hold and a park
/// intent. After it, w-1's three places fill and w-4's two stand empty.
struct FullHost {
    fixture: Fixture,
    client: crate::machine_http::MachineClient,
    checkout: PathBuf,
    head: String,
    run: String,
    first: String,
    accepted: Receipt,
}

impl FullHost {
    /// `bound`: the minutes the gates row declares; `extra`: source keys
    /// the request carries beside its own.
    async fn new(bound: Option<u32>, extra: Value) -> Self {
        let fixture = Fixture::configured_moving(None, false, false, &["w-1", "w-4"], bound).await;
        let (checkout, head) = fixture.forge_clone();
        let (run, _) = fixture.source_claim("").await;
        let client =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let first = fixture.input.packet.clone();
        owe_a_verdict(&fixture, &first).await;
        let mut patch = json!({"agent_run": run, "hold": "waits for its review",
            "park_summary": "what it does", "park_partial_item": Uuid::new_v4()});
        for (key, value) in extra.as_object().unwrap() {
            patch[key] = value.clone();
        }
        let accepted = submit(&fixture, &client, &first, &head, patch).await;
        for name in ["a", "b", "c"] {
            fixture
                .native
                .jobs
                .lock()
                .await
                .insert(name.into(), gate_job_on(name, name, "w-1"));
        }
        fixture.native.writes.lock().await.clear();
        Self {
            fixture,
            client,
            checkout,
            head,
            run,
            first,
            accepted,
        }
    }

    /// Another request of the same branch, accepted after the first.
    async fn another(&self) -> String {
        self.other(JobId::new()).await
    }

    async fn other(&self, id: JobId) -> String {
        self.filed(id, json!({})).await
    }

    /// A request whose packet was filed with `marks` beside its own keys.
    async fn filed(&self, id: JobId, marks: Value) -> String {
        let mut row = self.job(&self.first).await.unwrap();
        row.id = id;
        row.status = JobStatus::Open;
        row.metadata = json!({"branch": "fixture", "sha": self.head,
            "worktree": "fixture-original-checkout"});
        for (key, value) in marks.as_object().unwrap() {
            row.metadata[key] = value.clone();
        }
        self.fixture.repo.create_job(&row).await.unwrap();
        let packet = row.id.to_string();
        owe_a_verdict(&self.fixture, &packet).await;
        // Accepted while w-1 still had room, as the first was.
        let held = std::mem::take(&mut *self.fixture.native.jobs.lock().await);
        submit(&self.fixture, &self.client, &packet, &self.head, json!({})).await;
        *self.fixture.native.jobs.lock().await = held;
        self.fixture.native.writes.lock().await.clear();
        packet
    }

    /// The first request's move, dead after its claim.
    async fn begun(&self) {
        self.begun_to(1).await;
    }

    fn resident(&self) -> Doors<'_> {
        let mut input = self.fixture.input.clone();
        input.operation = "supervise".into();
        qualification_doors(&self.client, &input)
    }

    /// One resident pass, `minutes` after the first request's acceptance.
    /// A move that fails never fails it.
    async fn pass(&self, minutes: i64) -> Value {
        let now = self.accepted.applied_at + chrono::Duration::minutes(minutes);
        let report = supervisor::pass_on(&self.resident(), &self.checkout, "fixture", 4, now)
            .await
            .expect("a move never fails the pass");
        serde_json::to_value(report).unwrap()
    }

    /// The move alone, as the pass runs it after a line that left nothing.
    async fn move_only(&self, minutes: i64) -> Value {
        let now = self.accepted.applied_at + chrono::Duration::minutes(minutes);
        let doors = self.resident();
        let mut report = supervisor::Report::default();
        let gates = supervisor::pages(&doors, "kind=gate-run&status=open", &mut report)
            .await
            .unwrap();
        let line = host_move::Line::default();
        host_move::pass(&doors, "fixture", now, &gates, line, &mut report).await;
        serde_json::to_value(report).unwrap()
    }

    fn successor(&self) -> String {
        gate_move::successor_of(Uuid::parse_str(&self.first).unwrap()).to_string()
    }

    async fn job(&self, packet: &str) -> Option<Job> {
        let id = JobId::from_uuid(Uuid::parse_str(packet).unwrap());
        self.fixture.repo.get_job(&id).await.unwrap()
    }

    /// The move the first request's claim records.
    async fn departed(&self) -> Option<HostMove> {
        gate_move::departed(&self.job(&self.first).await.unwrap()).unwrap()
    }

    /// How many of the writes so far were `write`.
    async fn wrote(&self, write: &str) -> usize {
        let writes = self.fixture.native.writes.lock().await;
        writes.iter().filter(|made| *made == write).count()
    }

    /// The packets whose gates were made, with the node each was bound to.
    async fn gates_made(&self) -> Vec<(String, String)> {
        let jobs = self.fixture.native.jobs.lock().await;
        jobs.values()
            .filter(|job| {
                job["metadata"]["name"]
                    .as_str()
                    .unwrap()
                    .starts_with("gate-")
            })
            .map(|job| {
                (
                    job["metadata"]["labels"]["boss.dev/packet"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                    crate::gate::node_binding::bound_node(job).unwrap(),
                )
            })
            .collect()
    }

    /// Nothing was moved: no claim, no second packet, no error.
    async fn stayed(&self, report: &Value, why: &str) {
        assert_eq!(report["moved"], json!([]), "{why}: {report}");
        assert_eq!(self.departed().await, None, "{why}");
        assert!(self.job(&self.successor()).await.is_none(), "{why}");
        assert_eq!(self.wrote("POST /api/jobs").await, 0, "{why}");
    }

    async fn close(&self, packet: &str) {
        let mut row = self.job(packet).await.unwrap();
        row.status = JobStatus::Closed;
        self.fixture.repo.update_job(&row).await.unwrap();
    }

    /// The packet the source run works for.
    async fn parent(&self) -> String {
        let run = self.job(&self.run).await.unwrap();
        run.metadata["packet"].as_str().unwrap().to_owned()
    }

    /// The first request's move, dead after `writes` of its writes: two
    /// file the successor, a third renews its place in line.
    async fn begun_to(&self, writes: usize) {
        self.cut(writes, 30).await;
        assert!(self.departed().await.is_some());
        let next = self.job(&self.successor()).await;
        assert_eq!(next.is_some(), writes > 1);
        if let Some(next) = next {
            assert!(next.metadata.get(model::SUBMISSION).is_none());
        }
    }

    /// One pass that dies after `writes` writes; none for a whole one.
    async fn cut(&self, writes: usize, minutes: i64) -> Value {
        let native = &self.fixture.native;
        native.writes.lock().await.clear();
        native.cut_after.store(writes, Ordering::SeqCst);
        let report = self.pass(minutes).await;
        native.dark.store(false, Ordering::SeqCst);
        native.cut_after.store(0, Ordering::SeqCst);
        report
    }

    /// The next read but `before` of `path` answers `code` and `body`.
    async fn fault(&self, path: &str, before: usize, code: u16, body: &str) {
        *self.fixture.native.read_fault.lock().await =
            Some((path.into(), before, code, body.into()));
    }

    async fn fault_job(&self, packet: &str, before: usize, code: u16, body: &str) {
        let path = format!("/api/jobs/{packet}");
        self.fault(&path, before, code, body).await;
    }

    /// The pass says why the move is not finished, and settled nothing.
    async fn owed(&self, why: &str, report: &Value) -> String {
        let error = report["moved"][0]["error"].as_str();
        let error = error.unwrap_or_else(|| panic!("{why}: no error: {report}"));
        let original = self.job(&self.first).await.unwrap();
        assert_eq!(original.status, JobStatus::Open, "{why}");
        let step = verdict_step(&self.fixture).await;
        assert!(step["metadata"].get("verdict").is_none(), "{why}: {step}");
        if let Some(next) = self.job(&self.successor()).await {
            assert_eq!(next.status, JobStatus::Open, "{why}");
            assert!(next.metadata.get("gate_orphan_claim").is_none(), "{why}");
        }
        error.to_owned()
    }

    /// The original closed withdrawn, saying no successor was submitted;
    /// a successor that was filed closed the same way, for the same reason.
    async fn ended(&self, why: &str) -> Value {
        let mut receipts = Vec::new();
        for packet in [&self.first, &self.successor()] {
            let Some(row) = self.job(packet).await else {
                continue;
            };
            let read = read_on(&self.resident(), packet).await.unwrap();
            // The dispatcher completes the outcome a filed gate-run's
            // verdict made ready, and that closes it; none runs here.
            let outcome = crate::train::find_step(&read, "withdrawn", "");
            assert!(
                row.status == JobStatus::Closed
                    || outcome.is_some_and(|step| step["status"] == "ready"),
                "{why}: {packet} is left open: {read}"
            );
            let step = crate::train::find_step(&read, "record-verdict", "").unwrap();
            assert_eq!(step["status"], "completed", "{why}: {packet}");
            assert_eq!(step["metadata"]["verdict"], "withdrawn", "{why}: {step}");
            let receipt = step["metadata"]["receipt"].as_str().unwrap();
            let receipt: Value = serde_json::from_str(receipt).unwrap();
            assert!(receipt[gate_move::NOT_SUBMITTED].is_string(), "{why}");
            for key in ["withdrawn_because", gate_move::NOT_SUBMITTED] {
                let first = receipts.first().unwrap_or(&receipt);
                assert_eq!(first[key], receipt[key], "{why}: {key}");
            }
            receipts.push(receipt);
        }
        // What the dispatcher reads to end the run (jobs_complete_linked_step).
        let original = read_on(&self.resident(), &self.first).await.unwrap();
        let moved = self.departed().await.unwrap();
        assert!(gate_move::ended_unsent(&moved, &original), "{why}");
        assert_eq!(self.gates_made().await, [], "{why}");
        receipts.swap_remove(0)
    }

    /// An open car on `branch` whose gate step reads `status`, held by
    /// `gate_run`.
    async fn car(&self, branch: &str, status: StepStatus, gate_run: Option<&str>) -> String {
        let mut car = Job::new(
            "ship-a-change",
            Subject::new("custom", "fixture"),
            "A car",
            "agent-test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 26).unwrap(),
        );
        car.status = JobStatus::Open;
        car.metadata = json!({"branch": branch});
        self.fixture.repo.create_job(&car).await.unwrap();
        let mut gate = Step::new(car.id, "task", boss_jobs::car::GATE, 0);
        gate.spec_slug = Some(boss_jobs::car::GATE_SLUG.into());
        gate.status = status;
        gate.metadata = gate_run.map_or(json!({}), |id| json!({boss_jobs::car::GATE_RUN: id}));
        self.fixture.repo.add_step(&gate).await.unwrap();
        car.id.to_string()
    }

    /// The car of the first request, as `boss gate` leaves one filed
    /// early: its gate step claimed by the builder and held by the
    /// request, which carries the edge to it.
    async fn car_at_its_gate(&self) -> String {
        let car = self
            .car("fixture", StepStatus::Active, Some(&self.first))
            .await;
        let mut gate = self.gate_step(&car).await;
        gate.metadata["gated_head"] = json!(self.head);
        gate.assignee_id = Some("agent-test".into());
        self.write_step(&gate).await;
        let read = read_on(&self.resident(), &car).await.unwrap();
        let edge = boss_jobs::car::gate_edge(&read, &self.first).unwrap();
        self.put_edge(edge.patch()).await;
        car
    }

    /// The gate-run the car's gate step names.
    async fn holder(&self, car: &str) -> Value {
        self.gate_step(car).await.metadata[boss_jobs::car::GATE_RUN].clone()
    }

    /// How many writes `gate_run`'s withdrawal makes to hand the car's
    /// gate step back: two when it holds the active step, none otherwise.
    async fn hands_back(&self, car: &str, gate_run: &str) -> usize {
        let read = read_on(&self.resident(), car).await.unwrap();
        boss_jobs::car::gate_return(&read, gate_run, "withdrawn").len()
    }

    /// `packet` withdrawn by hand before it launched.
    async fn withdraw(&self, packet: &str) {
        let doors = self.resident();
        let receipt = withdrawal_receipt("no longer wanted", None);
        settlement::claim_on(&doors, packet, "fixture", &receipt, chrono::Utc::now())
            .await
            .unwrap();
        let row = read_on(&doors, packet).await.unwrap();
        let step = crate::train::find_step(&row, "record-verdict", "").unwrap();
        for (method, path, body) in
            verdict_writes(packet, step["id"].as_str().unwrap(), &receipt).unwrap()
        {
            api(&doors, method, &path, Some(body)).await.unwrap();
        }
        self.fixture.native.writes.lock().await.clear();
    }

    async fn put_edge(&self, edge: Value) {
        let path = format!("/api/jobs/{}/metadata", self.first);
        api(&self.resident(), reqwest::Method::PATCH, &path, Some(edge))
            .await
            .unwrap();
        self.fixture.native.writes.lock().await.clear();
    }

    async fn write_step(&self, step: &Step) {
        let repo = &self.fixture.repo;
        let (_, read) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
        repo.update_step_if_unchanged_at(step, read, chrono::Utc::now(), &[])
            .await
            .unwrap();
    }

    async fn gate_step(&self, car: &str) -> Step {
        let id = JobId::from_uuid(Uuid::parse_str(car).unwrap());
        let mut steps = self.fixture.repo.list_steps(&id).await.unwrap();
        steps.retain(|step| step.spec_slug.as_deref() == Some(boss_jobs::car::GATE_SLUG));
        steps.pop().unwrap()
    }
}

/// THE CAR GOES ALONG (backlog 7fe00359 point 4). A change whose car was
/// filed early moves whole, wherever the pass died: the car's gate step is
/// the successor's, still active and still the builder's, the successor
/// carries the edge, and the original's withdrawal hands nothing back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_request_takes_its_cars_gate_step_along() {
    // The step's new holder. The edge after it is a packet annotation,
    // which the fixture does not count: a death at the holder comes before
    // it, and one at the verdict after.
    const WITH_A_CAR: usize = WRITES + 1;
    for cut in 0..=WITH_A_CAR {
        let host = FullHost::new(Some(10), json!({})).await;
        let car = host.car_at_its_gate().await;
        let to = host.successor();
        let report = host.cut(cut, 30).await;
        let original = host.job(&host.first).await.unwrap();
        let whole = cut == 0 || cut == WITH_A_CAR;
        let closed = original.status == JobStatus::Closed;
        assert_eq!(closed, whole, "{cut}: {report}");
        // While the original is open the step is one of the two's.
        let holder = host.gate_step(&car).await.metadata[boss_jobs::car::GATE_RUN].clone();
        assert!(holder == json!(host.first) || holder == json!(to), "{cut}");
        if whole {
            assert_eq!(host.wrote("POST /api/jobs").await, 1, "{cut}");
        }
        for _ in 0..3 {
            let owed = host.job(&host.first).await.unwrap().status == JobStatus::Open;
            let report = host.pass(31).await;
            // The pass that finds the move unfinished finishes it, and
            // leaves the successor to the next one.
            if owed {
                assert_eq!(report["launched"], json!([]), "{cut}: {report}");
                assert_eq!(host.gates_made().await, [], "{cut}: {report}");
            }
        }
        let original = host.job(&host.first).await.unwrap();
        assert_eq!(original.status, JobStatus::Closed, "{cut}");
        assert_eq!(host.gates_made().await, [(to.clone(), "w-4".into())]);
        let step = host.gate_step(&car).await;
        assert_eq!(step.status, StepStatus::Active, "{cut}");
        assert_eq!(step.assignee_id.as_deref(), Some("agent-test"), "{cut}");
        assert_eq!(
            step.metadata,
            json!({boss_jobs::car::GATE_RUN: to, "gated_head": host.head}),
            "{cut}: only the holder changed"
        );
        let read = read_on(&host.resident(), &car).await.unwrap();
        let next = host.job(&to).await.unwrap();
        let edge = boss_jobs::fulfils::of(&next.metadata).unwrap().unwrap();
        assert_eq!(boss_jobs::car::gate_edge(&read, &to), Some(edge.clone()));
        let back = |from: &str| {
            boss_jobs::car::edge_return(&read, &edge, from, "withdrawn")
                .unwrap()
                .len()
        };
        assert_eq!((back(&host.first), back(&to)), (0, 2), "{cut}");
    }
}

/// The writes of a move up to its successor's submission.
const SUBMITTED: usize = 4;

/// THE LINE SETTLES NO SUCCESSOR BEFORE ITS MOVE IS WHOLE (review ba2585de
/// F1). The source run ends after the successor was submitted, so it can
/// never launch. Wherever the pass had died, the car's gate step is the
/// successor's before the line withdraws it, so its verdict hands it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_successor_that_never_launches_is_settled_holding_its_car() {
    for cut in SUBMITTED..=WRITES {
        let host = FullHost::new(Some(10), json!({})).await;
        let car = host.car_at_its_gate().await;
        let to = host.successor();
        host.cut(cut, 30).await;
        host.end(End::Run).await;
        let report = host.pass(31).await;
        assert_eq!(report["settled"], json!([]), "{cut}: {report}");
        assert!(report["moved"][0].get("error").is_none(), "{cut}: {report}");
        let original = host.job(&host.first).await.unwrap();
        assert_eq!(original.status, JobStatus::Closed, "{cut}");
        assert_eq!(host.holder(&car).await, json!(to), "{cut}");

        let report = host.pass(32).await;
        assert_eq!(report["settled"][0]["packet"], json!(to), "{cut}: {report}");
        assert_eq!(host.gates_made().await, [], "{cut}");
        assert_eq!(host.hands_back(&car, &to).await, 2, "{cut}");
    }
}

/// When a successor is withdrawn by hand while its move is unfinished.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Withdrawn {
    /// Before it was given the car.
    Before,
    /// Between the two reads around the giving.
    Meanwhile,
    /// After it was given the car, in a pass that died there; its verdict
    /// has not been handled.
    After,
    /// As the last, and its verdict has handed the step back.
    HandedBack,
}

/// A SUCCESSOR THAT ENDED IS GIVEN NO CAR. Withdrawn by a person before
/// the move is whole, it holds no active gate step once the original is
/// closed: the original holds it, says why, and its own withdrawal hands
/// it back. A step already handed back stays so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_successor_that_ended_is_given_no_car() {
    for when in [
        Withdrawn::Before,
        Withdrawn::Meanwhile,
        Withdrawn::After,
        Withdrawn::HandedBack,
    ] {
        let host = FullHost::new(Some(10), json!({})).await;
        let car = host.car_at_its_gate().await;
        let to = host.successor();
        let given = matches!(when, Withdrawn::After | Withdrawn::HandedBack);
        host.cut(SUBMITTED + usize::from(given), 30).await;
        let holder = if given { &to } else { &host.first };
        assert_eq!(host.holder(&car).await, json!(holder), "{when:?}");
        if when == Withdrawn::Meanwhile {
            let mut ended = read_on(&host.resident(), &to).await.unwrap();
            ended["status"] = json!("closed");
            // The move reads its successor three times before it gives it
            // the car, and once after.
            host.fault_job(&to, 3, 200, &ended.to_string()).await;
        } else {
            host.withdraw(&to).await;
        }
        if when == Withdrawn::HandedBack {
            let mut gate = host.gate_step(&car).await;
            gate.status = StepStatus::Ready;
            host.write_step(&gate).await;
        }
        let id = host.gate_step(&car).await.id;
        let version = || async {
            let read = host.fixture.repo.get_step_versioned(&id).await;
            read.unwrap().unwrap().1
        };
        let before = version().await;
        let report = host.move_only(31).await;
        assert!(
            report["moved"][0].get("error").is_none(),
            "{when:?}: {report}"
        );
        // Not even for a moment: the step of a car that stays is not written.
        let stays = matches!(when, Withdrawn::Before | Withdrawn::HandedBack);
        assert_eq!(version().await == before, stays, "{when:?}");
        let original = host.job(&host.first).await.unwrap();
        assert_eq!(original.status, JobStatus::Closed, "{when:?}");
        let step = verdict_step(&host.fixture).await;
        let receipt: Value =
            serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
        let why = receipt[host_move::CAR_NOT_GIVEN].as_str().unwrap();
        assert!(why.contains(&to), "{when:?}: {why}");
        if when == Withdrawn::HandedBack {
            assert_eq!(host.holder(&car).await, json!(to), "{when:?}");
            assert_eq!(host.gate_step(&car).await.status, StepStatus::Ready);
        } else {
            assert_eq!(host.holder(&car).await, json!(host.first), "{when:?}");
            assert_eq!(host.hands_back(&car, &host.first).await, 2, "{when:?}");
        }
    }
}

/// A CAR ANOTHER LAUNCH TOOK STAYS THAT LAUNCH'S. The move goes on without
/// it, and its successor carries no edge to a step it does not hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_car_restamped_during_the_move_is_left_to_its_new_holder() {
    let host = FullHost::new(Some(10), json!({})).await;
    let car = host.car_at_its_gate().await;
    host.begun().await;
    let newer = Uuid::new_v4().to_string();
    let mut gate = host.gate_step(&car).await;
    gate.metadata[boss_jobs::car::GATE_RUN] = json!(newer);
    host.write_step(&gate).await;
    let report = host.pass(31).await;
    assert!(report["moved"][0].get("error").is_none(), "{report}");
    let original = host.job(&host.first).await.unwrap();
    assert_eq!(original.status, JobStatus::Closed);
    let held = host.gate_step(&car).await.metadata;
    assert_eq!(held[boss_jobs::car::GATE_RUN], json!(newer));
    let next = host.job(&host.successor()).await.unwrap();
    assert!(next.metadata.get(boss_jobs::fulfils::KEY).is_none());
}

/// A HALF-MADE HAND-OVER IS NOT TAKEN: a car stamped before the request
/// carries its edge, an edge to another step, or one that answers a
/// Testing frame. Each keeps the request where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_whose_car_is_not_wholly_handed_over_stays() {
    for why in ["no edge", "another step", "a Testing frame"] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.car_at_its_gate().await;
        let row = host.job(&host.first).await.unwrap();
        let mut edge = row.metadata[boss_jobs::fulfils::KEY].clone();
        match why {
            "no edge" => edge = Value::Null,
            "another step" => edge["step"] = json!(Uuid::new_v4()),
            // As `testing_frame::open_edge` spells it.
            _ => edge["answers"] = json!(boss_jobs::testing_frame::TEST),
        }
        host.put_edge(json!({boss_jobs::fulfils::KEY: edge})).await;
        let report = host.pass(30).await;
        refused_by_w1(&report, &host.first);
        host.stayed(&report, why).await;
    }
}

/// The verdict step a filed gate-run carries, ready.
async fn owe_a_verdict(fixture: &Fixture, packet: &str) {
    let id = JobId::from_uuid(Uuid::parse_str(packet).unwrap());
    let mut verdict = Step::new(id, "gate-verdict", "Record the receipt", 1);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Ready;
    fixture.repo.add_step(&verdict).await.unwrap();
}

/// `packet`'s request, accepted from its builder.
async fn submit(
    fixture: &Fixture,
    client: &crate::machine_http::MachineClient,
    packet: &str,
    head: &str,
    patch: Value,
) -> Receipt {
    let builder = qualification_doors(client, &fixture.input);
    let at = format!("/api/jobs/{packet}/metadata");
    api(
        &builder,
        reqwest::Method::PATCH,
        &at,
        Some(json!({"sha": head})),
    )
    .await
    .unwrap();
    renew_on(&builder, packet, chrono::Utc::now())
        .await
        .unwrap();
    let manifest = fixture_manifest(packet, "");
    let (intent, _) = prepare_on(&builder, packet, "fixture", head, "full", &manifest)
        .await
        .unwrap();
    submission::submit_on(&builder, &intent, &patch)
        .await
        .unwrap()
}

/// A WAITING REQUEST MOVES ONCE, WHOLE, WHEREVER THE PASS DIED. Cut after
/// each of the move's writes (and, at zero, never), the open original says
/// what is owed, nothing has launched, and the passes after it finish the
/// same move: one successor, one submission, one gate, on w-4.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_request_moves_once_and_a_death_after_any_write_is_finished() {
    for cut in 0..=WRITES {
        let host = FullHost::new(Some(10), json!({})).await;
        let native = &host.fixture.native;
        native.cut_after.store(cut, Ordering::SeqCst);
        let to = host.successor();
        let report = host.pass(30).await;
        let original = host.job(&host.first).await.unwrap();
        let moved = host.departed().await.expect("the claim is the first write");
        assert_eq!(moved.to.to_string(), to, "{cut}");
        assert_eq!(moved.accepted_at, host.accepted.applied_at, "{cut}");
        assert_eq!(
            (moved.from_node.as_str(), moved.to_node.as_str()),
            ("w-1", "w-4")
        );
        assert_eq!(host.gates_made().await, [], "{cut}: {report}");
        let whole = cut == 0 || cut == WRITES;
        assert_eq!(
            original.status == JobStatus::Closed,
            whole,
            "{cut}: {report}"
        );
        assert_eq!(report["moved"][0].get("error").is_none(), whole, "{report}");
        assert_eq!(host.job(&to).await.is_some(), cut != 1, "{cut}");

        native.dark.store(false, Ordering::SeqCst);
        native.cut_after.store(0, Ordering::SeqCst);
        // The bytes a request submitted afresh for w-4 would be made of.
        let fresh = if cut == 3 {
            let manifest = fixture_manifest(&to, "");
            let doors = qualification_doors(&host.client, &host.fixture.input);
            let made = prepare_on(&doors, &to, "fixture", &host.head, "full", &manifest).await;
            Some(made.unwrap().1)
        } else {
            None
        };
        for _ in 0..3 {
            host.pass(31).await;
        }
        assert_eq!(
            host.gates_made().await,
            [(to.clone(), "w-4".into())],
            "{cut}"
        );
        assert_eq!(native.accepted.load(Ordering::SeqCst), 1, "{cut}");
        assert_eq!(host.wrote("POST /api/jobs").await, 1, "{cut}");
        let claims = format!("POST /api/jobs/{}/metadata/conditional", host.first);
        assert_eq!(host.wrote(&claims).await, 1, "{cut}: claimed once");
        assert_eq!(host.departed().await, Some(moved.clone()), "{cut}");
        let step = verdict_step(&host.fixture).await;
        assert_eq!(step["metadata"]["verdict"], "withdrawn", "{cut}");
        let original = host.job(&host.first).await.unwrap();
        assert_eq!(original.status, JobStatus::Closed, "{cut}");

        let (was, _) = submission::original_on(&host.resident(), &host.first)
            .await
            .unwrap();
        let (is, _) = submission::original_on(&host.resident(), &to)
            .await
            .unwrap();
        assert_eq!(gate_move::arrived(&is).unwrap(), Some(moved), "{cut}");
        for key in was.source.keys().chain(is.source.keys()) {
            if !source_claim::MADE_AFRESH.contains(&key.as_str()) {
                assert_eq!(was.source.get(key), is.source.get(key), "{cut}: {key}");
            }
        }
        let row = host.job(&to).await.unwrap();
        assert_eq!(row.metadata["hold"], "waits for its review", "{cut}");
        assert_eq!(row.metadata["park_summary"], "what it does", "{cut}");
        assert_eq!(row.metadata["agent_run"], json!(host.run), "{cut}");
        if let Some(fresh) = fresh {
            let bytes = request_bytes(&host.resident(), &is.intent).await.unwrap();
            assert_eq!(bytes, fresh, "the moved request is a fresh one for w-4");
        }
    }
}

/// IDLE WITHOUT A BOUND. The shipped gates row declares none: the pass
/// writes nothing for a move and makes the reads it made before the move
/// existed, counted. With a bound not yet reached it is the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_reads_and_writes_nothing_more_while_no_bound_is_declared() {
    for (bound, minutes) in [(None, 600), (Some(60), 30)] {
        let host = FullHost::new(bound, json!({})).await;
        host.fixture.native.jobs_requests.lock().await.clear();
        host.fixture.native.requests.lock().await.clear();
        let report = host.pass(minutes).await;
        let counted = (
            host.fixture.native.jobs_requests.lock().await.len(),
            host.fixture.native.requests.lock().await.len(),
        );
        assert_eq!(counted, IDLE_READS, "{bound:?}: {report}");
        assert_eq!(*host.fixture.native.writes.lock().await, [""; 0]);
        assert_eq!(host.departed().await, None);
        assert!(host.job(&host.successor()).await.is_none());
    }
}
/// What a pass over one request refused by its host asks of the jobs API
/// and of the cluster, measured on main before the move existed: 33 and 6
/// then, and one more of the jobs API since the bay order reads the lent
/// ranks (backlog 95c4b516).
const IDLE_READS: (usize, usize) = (34, 6);

/// LEFT ALONE: a train gate, what a move does not know how to carry, and
/// a change whose car was filed early, by its hold on the gate-run or by
/// its branch. Each is refused by w-1 alone, as the control is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_a_move_cannot_carry_stays_on_its_host() {
    for (extra, why) in [
        (
            json!({"train": Uuid::new_v4(), "train_gate": true}),
            "a train gate",
        ),
        (json!({"main_gate": true}), "main's own gate"),
        (json!({"a_key_added_later": 1}), "an unknown key"),
    ] {
        let host = FullHost::new(Some(10), extra).await;
        let report = host.pass(30).await;
        refused_by_w1(&report, &host.first);
        host.stayed(&report, why).await;
    }
    let held = |packet: &str| Some(packet.to_owned());
    for (branch, status, names, moves) in [
        ("another", StepStatus::Active, true, false),
        ("fixture", StepStatus::Ready, false, false),
        ("another", StepStatus::Active, false, true),
    ] {
        let host = FullHost::new(Some(10), json!({})).await;
        let holder = names.then(|| held(&host.first)).flatten();
        let car = host.car(branch, status, holder.as_deref()).await;
        let read = read_on(&host.resident(), &car).await.unwrap();
        // Why the first stays: closed withdrawn, the original would hand
        // the car's gate step back to ready while its successor runs.
        let back = boss_jobs::car::gate_return(&read, &host.first, "withdrawn");
        assert_eq!(!back.is_empty(), names, "{back:?}");
        let report = host.pass(30).await;
        refused_by_w1(&report, &host.first);
        if moves {
            assert!(host.departed().await.is_some(), "{report}");
        } else {
            host.stayed(&report, branch).await;
        }
    }
}

fn refused_by_w1(report: &Value, packet: &str) {
    let kept = report["retained"].as_array().unwrap();
    assert!(
        kept.iter().any(|kept| kept["packet"] == *packet
            && kept["reason"].as_str().unwrap().contains(": 3 of 3 ")),
        "{report}"
    );
}

/// A REQUEST MOVES ONCE. Its successor waits past the bound on w-4, now
/// busy, while w-1 stands empty: it stays, and no third packet is filed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_request_never_moves_again() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.pass(30).await;
    {
        let mut jobs = host.fixture.native.jobs.lock().await;
        jobs.clear();
        for name in ["d", "e"] {
            jobs.insert(name.into(), gate_job_on(name, name, "w-4"));
        }
    }
    let report = host.pass(300).await;
    let kept = &report["retained"][0];
    assert_eq!(kept["packet"], json!(host.successor()), "{report}");
    assert!(
        kept["reason"].as_str().unwrap().contains(": 2 of 2 "),
        "{report}"
    );
    assert_eq!(report["moved"], json!([]), "{report}");
    let moved = host.job(&host.successor()).await.unwrap();
    assert_eq!(gate_move::departed(&moved).unwrap(), None);
    assert_eq!(host.wrote("POST /api/jobs").await, 1);
}

/// ONE MOVE A PASS, A BEGUN ONE FIRST, AND THE LINE GOES ON. Two requests
/// wait past the bound. The first's move dies after its claim and then
/// cannot be finished; the second launches on the place that frees, and is
/// itself moved only once nothing begun is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_begun_move_is_finished_first_and_never_stalls_the_line() {
    let claimed = |job: Option<Job>| gate_move::departed(&job.unwrap()).unwrap().is_some();
    // Whole: one of the two moved, the other waits its turn.
    let host = FullHost::new(Some(10), json!({})).await;
    let second = host.another().await;
    host.pass(30).await;
    assert!(claimed(host.job(&host.first).await));
    assert!(!claimed(host.job(&second).await), "one move a pass");

    let host = FullHost::new(Some(10), json!({})).await;
    let second = host.another().await;
    let native = &host.fixture.native;
    native.filing_refused.store(1, Ordering::SeqCst);
    for _ in 0..2 {
        let report = host.pass(30).await;
        let error = report["moved"][0]["error"].as_str().unwrap();
        assert!(error.contains("FilingRefused"), "{report}");
        assert!(claimed(host.job(&host.first).await));
        assert!(!claimed(host.job(&second).await), "the begun one is owed");
    }
    native.jobs.lock().await.remove("c");
    let report = host.pass(30).await;
    assert_eq!(report["launched"], json!([second]), "the line goes on");
    native.filing_refused.store(0, Ordering::SeqCst);
    host.pass(31).await;
    host.pass(32).await;
    let mut gates = host.gates_made().await;
    gates.sort();
    let mut wanted = [
        (second, "w-1".to_owned()),
        (host.successor(), "w-4".to_owned()),
    ];
    wanted.sort();
    assert_eq!(gates, wanted);
}

/// THE CLAIM LANDS ONLY ON THE REQUEST AS IT WAS JUDGED. Between the
/// judgement and the claim the original takes a place that freed, is
/// withdrawn, gains the edge of its car, or changes: it is not moved, no
/// successor exists, and what the other writer did stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_original_that_changed_since_the_read_is_not_moved() {
    for rival in ["launched", "withdrawn", "edge", "changed"] {
        let host = FullHost::new(Some(10), json!({})).await;
        let native = &host.fixture.native;
        native.negative_barrier.store(1, Ordering::SeqCst);
        let resident = host.resident();
        let now = host.accepted.applied_at + chrono::Duration::minutes(30);
        let meanwhile = async {
            native.reached.notified().await;
            match rival {
                "launched" => {
                    native.jobs.lock().await.remove("c");
                    submission::launch_on(&resident, &host.first, now)
                        .await
                        .unwrap();
                }
                "withdrawn" => {
                    let receipt = withdrawal_receipt("no longer wanted", None);
                    settlement::claim_on(&resident, &host.first, "fixture", &receipt, now)
                        .await
                        .unwrap();
                }
                other => {
                    let body = match other {
                        "edge" => json!({boss_jobs::fulfils::KEY: {"job": "a car"}}),
                        _ => json!({"queue_heartbeat_at": "2026-12-26T00:00:00Z"}),
                    };
                    let path = format!("/api/jobs/{}/metadata", host.first);
                    api(&resident, reqwest::Method::PATCH, &path, Some(body))
                        .await
                        .unwrap();
                }
            }
            native.release.notify_one();
        };
        let (report, ()) = tokio::time::timeout(WORKER_BACKSTOP, async {
            tokio::join!(host.pass(30), meanwhile)
        })
        .await
        .expect("the claim is reached");
        assert!(report["moved"][0]["error"].is_string(), "{rival}: {report}");
        assert_eq!(host.departed().await, None, "{rival}");
        assert!(host.job(&host.successor()).await.is_none(), "{rival}");
        let launched = usize::from(rival == "launched");
        assert_eq!(native.accepted.load(Ordering::SeqCst), launched, "{rival}");
    }
}

/// A STALE JUDGEMENT CLAIMS NOTHING. A key that changed since the caller
/// read the packet refuses the claim, and a move is not begun for a source
/// run that has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_stands_on_the_packet_as_it_was_judged() {
    let host = FullHost::new(Some(10), json!({})).await;
    let resident = host.resident();
    let now = host.accepted.applied_at + chrono::Duration::minutes(30);
    let judged = read_on(&resident, &host.first).await.unwrap();
    let beat = json!({"queue_heartbeat_at": "2026-12-26T00:00:00Z"});
    let path = format!("/api/jobs/{}/metadata", host.first);
    api(&resident, reqwest::Method::PATCH, &path, Some(beat))
        .await
        .unwrap();
    let receipt = withdrawal_receipt("moved", None);
    settlement::claim_row_on(
        &resident,
        &host.first,
        "fixture",
        &judged,
        &receipt,
        now,
        &[],
    )
    .await
    .unwrap_err();

    host.close(&host.run).await;
    let (_, hosts) = capacity::bound_on(&resident).await.unwrap();
    let to = hosts.iter().find(|to| to.node == "w-4").unwrap();
    let error = host_move::begin(&resident, "fixture", now, &hosts, &host.first, to)
        .await
        .unwrap_err();
    assert!(error.is::<source_claim::SourceRunEnded>(), "{error:#}");
    let original = host.job(&host.first).await.unwrap();
    assert!(original.metadata.get("gate_orphan_claim").is_none());
}

/// FINISHED ONLY AS IT WAS BEGUN. A claim another actor made, or one of
/// another acceptance, files nothing; and a packet under the successor's id
/// that this move did not submit closes no original.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_begun_move_that_is_not_the_recorded_one_is_not_finished() {
    for foreign in [true, false] {
        let host = FullHost::new(Some(10), json!({})).await;
        let original = host.job(&host.first).await.unwrap();
        let mut moved = HostMove::of(&original, &host.accepted, "w-1", "w-4").unwrap();
        let resident = host.resident();
        let builder = qualification_doors(&host.client, &host.fixture.input);
        if !foreign {
            moved.accepted_at -= chrono::Duration::minutes(1);
        }
        let doors = if foreign { &builder } else { &resident };
        let mut receipt = withdrawal_receipt("moved", None);
        receipt[gate_move::MOVED_TO] = json!(moved);
        let now = chrono::Utc::now();
        settlement::claim_on(doors, &host.first, "fixture", &receipt, now)
            .await
            .unwrap();
        let report = host.pass(31).await;
        let error = report["moved"][0]["error"].as_str().unwrap();
        assert!(error.contains("not this supervisor's move"), "{report}");
        assert!(host.job(&host.successor()).await.is_none(), "{foreign}");
    }

    let host = FullHost::new(Some(10), json!({})).await;
    host.begun().await;
    let successor = Uuid::parse_str(&host.successor()).unwrap();
    host.other(JobId::from_uuid(successor)).await;
    let report = host.pass(31).await;
    let error = report["moved"][0]["error"].as_str().unwrap();
    assert!(error.contains("was not submitted by this move"), "{report}");
    let original = host.job(&host.first).await.unwrap();
    assert_eq!(original.status, JobStatus::Open);
}

/// A SUCCESSOR THAT COULD NOT LAUNCH IS NEVER FILED (review df01ef90 A2).
/// The source run ends after the claim: no packet is filed, and the
/// original closes withdrawn, saying none was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_whose_source_run_ended_files_no_successor() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.begun().await;
    host.close(&host.run).await;
    let report = host.pass(31).await;
    assert!(report["moved"][0]["error"].is_null(), "{report}");
    assert!(host.job(&host.successor()).await.is_none());
    let step = verdict_step(&host.fixture).await;
    let receipt = step["metadata"]["receipt"].as_str().unwrap();
    assert!(receipt.contains("successor_not_submitted"), "{step}");
    let original = host.job(&host.first).await.unwrap();
    assert_eq!(original.status, JobStatus::Closed);
}

/// A closed source parent cannot reopen. The original's negative claim
/// stays, no successor is submitted, and the next request may move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_whose_source_parent_ended_leaves_no_successor_owed() {
    let host = FullHost::new(Some(10), json!({})).await;
    let second = host.another().await;
    host.begun().await;
    let negative_claim = host.departed().await.unwrap();
    let run = host.job(&host.run).await.unwrap();
    let parent = run.metadata["packet"].as_str().unwrap();
    host.close(parent).await;

    let report = host.pass(31).await;
    assert!(report["moved"][0]["error"].is_null(), "{report}");
    assert_eq!(
        report["moved"][0]["successor_not_submitted"],
        json!(format!("original source parent {parent} is closed"))
    );
    let step = verdict_step(&host.fixture).await;
    let receipt: Value =
        serde_json::from_str(step["metadata"]["receipt"].as_str().unwrap()).unwrap();
    assert_eq!(
        receipt["successor_not_submitted_evidence"]["packet"],
        parent
    );
    assert_eq!(
        receipt["successor_not_submitted_evidence"]["status"],
        "closed"
    );
    assert!(
        receipt["withdrawn_because"]
            .as_str()
            .unwrap()
            .contains("ended before gate-run")
    );
    assert_eq!(
        host.job(&host.first).await.unwrap().status,
        JobStatus::Closed
    );
    assert_eq!(host.departed().await, Some(negative_claim));
    assert!(host.job(&host.successor()).await.is_none());
    assert_eq!(host.job(&host.run).await.unwrap().status, JobStatus::Open);
    assert_eq!(host.wrote("POST /api/jobs").await, 0);

    host.pass(32).await;
    let second_move = gate_move::departed(&host.job(&second).await.unwrap()).unwrap();
    assert!(second_move.is_some(), "the next request may move");
    assert!(host.job(&host.successor()).await.is_none());
}

/// What can end a begun move that is not finished.
#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Parent,
    Run,
    Host,
}

impl FullHost {
    async fn end(&self, end: End) {
        match end {
            End::Parent => self.close(&self.parent().await).await,
            End::Run => self.close(&self.run).await,
            End::Host => *self.fixture.native.gates_without.lock().await = vec!["w-4"],
        }
    }
}

/// A MOVE THAT CANNOT BE FINISHED ENDS WHOLE, WHEREVER THE PASS DIED.
/// The run, its parent or the new host goes after the successor was filed
/// and before it was submitted. Both packets close withdrawn for one
/// reason, once, and the next request may move. The pass that ends it is
/// cut after each of its writes, and the host is back before the next: the
/// successor's own claim is the decision, so the move is not taken up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_that_cannot_be_finished_ends_its_filed_successor_too() {
    for (end, filed, why) in [
        (End::Parent, 2, "original source parent"),
        (End::Parent, 3, "original source parent"),
        (End::Run, 2, "is not the exact open agent-run"),
        (End::Host, 3, "w-4 is no longer a gate host"),
    ] {
        // A claim and two verdict writes on the successor, two on the first.
        for cut in 0..=5 {
            let host = FullHost::new(Some(10), json!({})).await;
            let second = match cut {
                0 => Some(host.another().await),
                _ => None,
            };
            host.begun_to(filed).await;
            host.end(end).await;
            let at = format!("{end:?} after {filed}, cut {cut}");
            let report = host.cut(cut, 31).await;
            let whole = cut == 0 || cut == 5;
            assert_eq!(
                report["moved"][0].get("error").is_none(),
                whole,
                "{at}: {report}"
            );
            if end == End::Host {
                host.fixture.native.gates_without.lock().await.clear();
            }
            if !whole {
                host.pass(32).await;
            }
            let receipt = host.ended(&at).await;
            let said = receipt[gate_move::NOT_SUBMITTED].as_str().unwrap();
            assert!(said.contains(why), "{at}: {said}");
            let because = receipt["withdrawn_because"].as_str().unwrap();
            assert!(because.contains(said), "{at}: {because}");
            assert!(
                receipt["successor_not_submitted_evidence"].is_object(),
                "{at}"
            );
            for (write, times) in [
                (
                    format!("POST /api/jobs/{}/metadata/conditional", host.successor()),
                    1,
                ),
                (
                    format!("POST /api/jobs/{}/metadata/conditional", host.first),
                    0,
                ),
                ("POST /api/jobs".to_owned(), 0),
            ] {
                assert_eq!(host.wrote(&write).await, times, "{at}: {write}");
            }
            let made = host.fixture.native.writes.lock().await.len();
            let report = host.pass(33).await;
            match second {
                Some(second) => {
                    let second = host.job(&second).await.unwrap();
                    let next = gate_move::departed(&second).unwrap();
                    assert!(next.is_some(), "{at}: the next request may move: {report}");
                }
                None => {
                    assert_eq!(report["moved"], json!([]), "{at}");
                    let writes = host.fixture.native.writes.lock().await.len();
                    assert_eq!(writes, made, "{at}: a further pass writes nothing");
                }
            }
        }
    }
}

/// THE NEW HOST IS GONE BEFORE ANYTHING WAS FILED. The successor is filed
/// and withdrawn in one pass, so its id is taken and no gate-run is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_to_a_host_that_is_gone_leaves_no_packet_open() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.begun().await;
    host.end(End::Host).await;
    let report = host.pass(31).await;
    assert!(report["moved"][0]["error"].is_null(), "{report}");
    let receipt = host.ended("host gone").await;
    let evidence = &receipt["successor_not_submitted_evidence"];
    assert_eq!(*evidence, json!({"node": "w-4", "gate_hosts": ["w-1"]}));
    assert!(host.job(&host.successor()).await.is_some());
    assert_eq!(host.job(&host.run).await.unwrap().status, JobStatus::Open);
}

/// A HOST IS GONE ONLY WHEN THE GATES ROW, READ AGAIN, SAYS SO: not when
/// it cannot be read, not when it names no host at all, and not when only
/// the earlier reading lacked it. The move is then finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_is_not_gone_on_an_unread_empty_or_older_gates_row() {
    let path = crate::gate::gates_versions_path();
    for why in ["unread", "missing", "empty", "older"] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.begun_to(2).await;
        let builder = qualification_doors(&host.client, &host.fixture.input);
        let row = api(&builder, reqwest::Method::GET, &path, None).await;
        let row = row.unwrap().unwrap();
        host.end(End::Host).await;
        match why {
            "unread" => host.fault(&path, 1, 503, "dark").await,
            "missing" => host.fault(&path, 1, 404, "{}").await,
            "empty" => {
                let none = gates_less(row, &["w-1", "w-4"]);
                host.fault(&path, 1, 200, &none.to_string()).await;
            }
            _ => {
                host.fixture.native.gates_without.lock().await.clear();
                let older = gates_less(row, &["w-4"]);
                host.fault(&path, 0, 200, &older.to_string()).await;
            }
        }
        let report = host.pass(31).await;
        host.owed(why, &report).await;
        assert!(
            host.fixture.native.read_fault.lock().await.is_none(),
            "{why}"
        );
        host.fixture.native.gates_without.lock().await.clear();
        host.pass(32).await;
        host.pass(33).await;
        let made = host.gates_made().await;
        assert_eq!(made, [(host.successor(), "w-4".to_owned())], "{why}");
    }
}

/// A SUCCESSOR SUBMITTED FIRST KEEPS ITS PLACE. The pass read it before
/// that submission, the parent has closed since, and nothing is withdrawn
/// in its name: the next pass reads the submission and ends the original
/// as moved. A packet this move did not file is not withdrawn either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_unsubmitted_packet_this_move_filed_is_withdrawn() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.begun_to(2).await;
    let to = host.successor();
    let before = read_on(&host.resident(), &to).await.unwrap();
    host.cut(2, 31).await;
    let next = host.job(&to).await.unwrap();
    assert!(next.metadata.get(model::SUBMISSION).is_some());
    host.end(End::Parent).await;
    host.fault_job(&to, 0, 200, &before.to_string()).await;
    let report = host.move_only(32).await;
    let error = host.owed("submitted first", &report).await;
    assert!(error.contains("was submitted while"), "{error}");
    let report = host.move_only(33).await;
    assert!(report["moved"][0]["error"].is_null(), "{report}");
    assert!(report["moved"][0][gate_move::NOT_SUBMITTED].is_null());
    assert_eq!(
        host.job(&host.first).await.unwrap().status,
        JobStatus::Closed
    );

    let host = FullHost::new(Some(10), json!({})).await;
    host.begun().await;
    let mut other = host.job(&host.first).await.unwrap();
    other.id = JobId::from_uuid(Uuid::parse_str(&host.successor()).unwrap());
    other.metadata = json!({"branch": "another", "sha": host.head});
    host.fixture.repo.create_job(&other).await.unwrap();
    owe_a_verdict(&host.fixture, &host.successor()).await;
    host.end(End::Parent).await;
    let report = host.pass(31).await;
    let error = host.owed("another's packet", &report).await;
    assert!(error.contains("not the packet this move filed"), "{error}");
}

/// A SUCCESSOR ANOTHER HAND CLOSED CAN NEVER BE SUBMITTED, so the move
/// ends though its run, parent and host all stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_successor_closed_unsubmitted_ends_the_move() {
    for verdict in [false, true] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.begun_to(3).await;
        let to = host.successor();
        if verdict {
            let row = read_on(&host.resident(), &to).await.unwrap();
            let step = verdict_step_id(&row);
            for (method, path, body) in
                verdict_writes(&to, &step, &json!({"verdict": "lost"})).unwrap()
            {
                api(&host.resident(), method, &path, Some(body))
                    .await
                    .unwrap();
            }
        } else {
            host.close(&to).await;
        }
        let report = host.pass(31).await;
        assert!(report["moved"][0]["error"].is_null(), "{report}");
        let first = host.job(&host.first).await.unwrap();
        assert_eq!(first.status, JobStatus::Closed);
        let next = host.job(&to).await.unwrap();
        assert!(next.metadata.get("gate_orphan_claim").is_none());
        let step = verdict_step(&host.fixture).await;
        let receipt = step["metadata"]["receipt"].as_str().unwrap();
        assert!(receipt.contains("had never been submitted"), "{step}");
        assert_eq!(host.gates_made().await, []);
    }
}

fn verdict_step_id(row: &Value) -> String {
    let step = crate::train::find_step(row, "record-verdict", "").unwrap();
    step["id"].as_str().unwrap().to_owned()
}

/// AN UNREAD SUCCESSOR IS NEVER AN ABSENT ONE (reviews 8b1683e6 A1 and
/// f9ba86f5 A2), at either of the two reads. Only the jobs API's own 404
/// is; the next pass, which reads it, ends the move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unread_successor_settles_nothing() {
    for before in [0, 1] {
        for (code, body) in [
            (503, "dark".to_owned()),
            (403, "denied".into()),
            (200, String::new()),
            (200, "null".into()),
            (200, "<html>login</html>".into()),
            (
                200,
                json!({"id": Uuid::new_v4(), "kind": "gate-run"}).to_string(),
            ),
            (200, json!({"error": "not found"}).to_string()),
            (502, "upstream GET /api/jobs/TO -> 404 Not Found".into()),
        ] {
            let host = FullHost::new(Some(10), json!({})).await;
            host.begun().await;
            host.end(End::Parent).await;
            let to = host.successor();
            let why = format!("read {before}: {code} {body}");
            host.fault_job(&to, before, code, &body.replace("TO", &to))
                .await;
            let report = host.pass(31).await;
            host.owed(&why, &report).await;
            host.pass(32).await;
            host.ended(&why).await;
            assert!(host.job(&to).await.is_none(), "{why}");
        }
    }
}

/// THE SUCCESSOR IS READ AGAIN AFTER THE FACT THAT ENDED THE MOVE. The
/// first read is from before its filing landed: the second finds it, and
/// it is withdrawn with the original, not left open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_successor_filed_between_the_two_reads_is_withdrawn_too() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.begun_to(2).await;
    host.end(End::Parent).await;
    host.fault_job(&host.successor(), 0, 404, "{}").await;
    host.pass(31).await;
    host.ended("filed between").await;
    assert!(host.job(&host.successor()).await.is_some());
}

/// ONLY THE ENDED PARENT THE REQUEST IS BOUND TO PROVES ANYTHING: not one
/// that is unread, missing or a draft, and not another closed packet its
/// run was pointed at since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_unread_not_terminal_or_not_bound_settles_nothing() {
    for (code, body) in [(503, "dark"), (404, "{}"), (403, "denied"), (200, "{}")] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.begun_to(2).await;
        host.fault_job(&host.parent().await, 0, code, body).await;
        let report = host.pass(31).await;
        host.owed(&format!("{code}"), &report).await;
    }
    for repointed in [false, true] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.begun_to(2).await;
        let mut parent = host.job(&host.parent().await).await.unwrap();
        if repointed {
            parent.id = JobId::new();
            parent.status = JobStatus::Closed;
            host.fixture.repo.create_job(&parent).await.unwrap();
            let mut run = host.job(&host.run).await.unwrap();
            run.metadata["packet"] = json!(parent.id);
            host.fixture.repo.update_job(&run).await.unwrap();
        } else {
            parent.status = JobStatus::Draft;
            host.fixture.repo.update_job(&parent).await.unwrap();
        }
        let report = host.pass(31).await;
        host.owed(&format!("repointed {repointed}"), &report).await;
    }
    let host = FullHost::new(Some(10), json!({})).await;
    host.begun().await;
    let mut parent = host.job(&host.parent().await).await.unwrap();
    parent.status = JobStatus::Cancelled;
    host.fixture.repo.update_job(&parent).await.unwrap();
    host.pass(31).await;
    let receipt = host.ended("cancelled").await;
    let status = &receipt["successor_not_submitted_evidence"]["status"];
    assert_eq!(status, "cancelled");
}

/// TWO MOVERS END IT ONCE, with a successor filed and with none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_movers_end_a_move_once() {
    for filed in [1, 2] {
        let host = FullHost::new(Some(10), json!({})).await;
        host.begun_to(filed).await;
        host.end(End::Parent).await;
        host.fixture.native.writes.lock().await.clear();
        tokio::join!(host.pass(31), host.pass(31));
        // One may have lost a guarded write to the other and stopped.
        host.pass(32).await;
        host.ended("two movers").await;
        assert_eq!(host.wrote("POST /api/jobs").await, 0, "{filed}");
        let claim = format!("POST /api/jobs/{}/metadata/conditional", host.successor());
        assert_eq!(host.wrote(&claim).await, filed - 1, "{filed}");
    }
}

/// ONLY WANT OF A PLACE MAKES A CANDIDATE. A request its own full host
/// never got to refuse, because its source no longer stands, is retained
/// for that and is not taken for one that could run elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_refused_for_anything_but_a_place_is_not_moved() {
    let host = FullHost::new(Some(10), json!({})).await;
    host.end(End::Parent).await;
    let report = host.pass(30).await;
    let kept = &report["retained"][0];
    assert_eq!(kept["packet"], json!(host.first), "{report}");
    let reason = kept["reason"].as_str().unwrap();
    assert!(
        reason.contains("source parent is no longer open"),
        "{report}"
    );
    host.stayed(&report, "its parent closed").await;
}

/// THE TOTAL IS COUNTED AGAIN AT THE CHOICE. The line may have launched
/// others since it was read: with every gate the bound allows in place, a
/// free place on the other host is not one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_moves_while_every_gate_the_bound_allows_is_taken() {
    let host = FullHost::new(Some(10), json!({})).await;
    let doors = host.resident();
    let (_, hosts) = capacity::bound_on(&doors).await.unwrap();
    let now = host.accepted.applied_at + chrono::Duration::minutes(30);
    let waited = [(host.first.clone(), host.accepted.applied_at)];
    let bound = chrono::Duration::minutes(10);
    for (max, moves) in [(4, true), (3, false)] {
        let mut report = supervisor::Report::default();
        let chosen = host_move::choose(
            &doors,
            "fixture",
            max,
            now,
            &hosts,
            &waited,
            bound,
            &mut report,
        )
        .await
        .unwrap();
        let to = chosen.map(|(packet, to)| (packet, to.node));
        let wanted = moves.then(|| (host.first.clone(), "w-4".to_owned()));
        assert_eq!(to, wanted, "{max}");
    }
}

/// `boss gate` files every request with the marker that asks for its head's
/// fence, and nothing took it off, so no ordinary request could ever move
/// (backlog f73cd43d). Its submission takes it off, from the packet and
/// from the source a successor would carry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_filed_under_the_admission_claim_still_moves() {
    let host = FullHost::new(Some(10), json!({})).await;
    let marker = boss_jobs::gate_admission::FILING_PENDING;
    // One open request a head: the marker is what makes the server ask.
    host.close(&host.first).await;
    let packet = host.filed(JobId::new(), json!({marker: true})).await;
    let row = host.job(&packet).await.unwrap();
    assert!(row.metadata.get(marker).is_none(), "{}", row.metadata);
    let source = &row.metadata[model::SUBMISSION]["source"];
    assert!(
        source.is_object() && source.get(marker).is_none(),
        "{source}"
    );
    let report = host.pass(30).await;
    let moved = gate_move::departed(&host.job(&packet).await.unwrap()).unwrap();
    assert!(moved.is_some(), "it never moved: {report}");
}
