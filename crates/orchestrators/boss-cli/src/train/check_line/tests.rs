//! The pass against the real jobs router over an in-memory store, with a
//! stand-in kubectl that writes down every call, and against real git.

use super::*;
use boss_core::job::{JobStatus, Priority, StepStatus, Subject};
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::check_request::Check;
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{FakePolicyClient, Scope, controls};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const SEAT: &str = "agent-codex";
const BRANCH: &str = "feat/x";
const HEAD: &str = "14be611b5b7f262e11b19a053c111fd20885add9";
const MOVED: &str = "90ef364069fe304d367a766b89728979f19e169d";
const OTHER_RUN: &str = "2e9ddee9-16b8-46fd-89c8-16fe1225cbc5";

/// The stand-in: it answers from files of `dir`, and a file that is not
/// there is a read the cluster refused.
const KUBECTL: &str = r#"#!/bin/sh
cd '@DIR@' || exit 9
echo "$*" >> calls
case "$*" in
  *" get jobs "*) cat jobs.json ;;
  *" create "*)
    cat > sent.yaml
    if [ -f refuse ]; then
      echo 'Error from server (Forbidden): jobs.batch is forbidden' >&2
      exit 1
    fi
    if [ -f unsure ]; then
      echo 'Error from server (Timeout): the server did not answer' >&2
      exit 1
    fi
    if [ -f taken ]; then
      echo 'Error from server (AlreadyExists): jobs.batch exists' >&2
      exit 1
    fi
    echo job.batch/made ;;
  *" delete "*)
    cat > deleted.json
    if [ -f keep ]; then
      echo 'Error from server (Conflict): the uid is another' >&2
      exit 1
    fi ;;
  *" get job "*) cat job.json ;;
  *" get pods "*) cat pods.json ;;
  *" logs "*) cat log ;;
esac
"#;

type Sourced = std::result::Result<Option<Source>, String>;

/// What becomes of a conditional write that sets one named key.
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// It fails and nothing is written.
    Fails,
    /// It is written, and its answer never arrives: a pass that waits for
    /// it is one that stopped there.
    LandsUnheard,
    /// It never arrives, and neither does an answer.
    Hangs,
    /// It is answered with the receipt of another sender's.
    Anothers,
}

/// The key a create is on record under before it is sent.
const SENT: &str = check_request::ATTEMPT_KEY;

struct World {
    http: crate::machine_http::MachineClient,
    base: String,
    store: Arc<InMemoryJobs>,
    dir: PathBuf,
    kubectl: Kubectl,
    source: Mutex<Sourced>,
    /// Each jobs-API call and each branch read, in order.
    asked: Mutex<Vec<String>>,
    /// A row the list holds that is not a run.
    odd_row: Mutex<Option<Value>>,
    /// What the list of requests answers instead of what is there.
    page: Mutex<Option<fn(&mut Value)>>,
    /// What a read of one run by its id answers instead.
    run_read: Mutex<Option<fn(Value) -> Result<Value>>>,
    /// What each next look at the lane's host answers: `Err` is a host not
    /// shown to have room. With none left it has.
    looks: Mutex<VecDeque<std::result::Result<(), &'static str>>>,
    /// The host the `checks` row gives the lane.
    lane: Mutex<&'static str>,
    /// What the door answers of the instance's edit level; `Null` is a read
    /// that fails.
    level: Mutex<Value>,
    /// The key whose writes are cut, and how.
    cut: Mutex<Option<(&'static str, Cut)>>,
    /// What this process holds from one pass to the next.
    refusals: tokio::sync::Mutex<Refusals>,
    /// Told each time a pass comes to wait there for good.
    at_cut: tokio::sync::Notify,
}

#[async_trait]
impl Doors for World {
    /// The wire and the error text of `Conductor::api_once`.
    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>> {
        self.asked.lock().unwrap().push(format!("{method} {path}"));
        if path == "/api/stations/checks/versions" {
            let host = format!("host:{}", self.lane.lock().unwrap());
            return Ok(Some(json!({"data": [{"name": "checks", "version": 1,
                "status": "active", "allocation": {host: "5"}}]})));
        }
        if path == crate::dispatch::EDIT_LEVEL_PATH {
            let level = self.level.lock().unwrap().clone();
            return match level {
                Value::Null => bail!("{method} {path}: HTTP 503: rolling"),
                level => Ok(Some(level)),
            };
        }
        let cut = *self.cut.lock().unwrap();
        let cut = cut.and_then(|(key, how)| body.as_ref()?["patch"].get(key).map(|_| how));
        match cut {
            Some(Cut::Fails) => bail!("{method} {path}: HTTP 503: the write was cut"),
            Some(Cut::Hangs) => self.waits_at_the_cut().await,
            Some(Cut::LandsUnheard | Cut::Anothers) | None => {}
        }
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .header("x-boss-user", boss_user());
        if let Some(body) = &body {
            request = request.json(body);
        }
        let answer = request.send().await?;
        let status = answer.status();
        let text = answer.text().await?;
        if !status.is_success() {
            bail!("{method} {path}: HTTP {status}: {text}");
        }
        if matches!(cut, Some(Cut::LandsUnheard)) {
            self.waits_at_the_cut().await;
        }
        let mut value: Value = serde_json::from_str(&text)?;
        if matches!(cut, Some(Cut::Anothers)) {
            value["command"]["patch"][SENT]["sender"] = json!(uuid::Uuid::new_v4());
        }
        if let Some(row) = self.odd_row.lock().unwrap().clone()
            && path.starts_with("/api/jobs?")
        {
            value["data"].as_array_mut().unwrap().insert(0, row);
            value["total"] = json!(value["data"].as_array().unwrap().len());
        }
        if let Some(edit) = *self.page.lock().unwrap()
            && path.starts_with("/api/jobs?")
        {
            edit(&mut value);
        }
        if let Some(read) = *self.run_read.lock().unwrap()
            && path
                .strip_prefix("/api/jobs/")
                .is_some_and(|id| !id.contains('/'))
        {
            value = read(value)?;
        }
        Ok(Some(value))
    }

    async fn source(&self, branch: &str) -> Result<Option<Source>> {
        self.asked.lock().unwrap().push(format!("branch {branch}"));
        self.source
            .lock()
            .unwrap()
            .clone()
            .map_err(|why| anyhow!(why))
    }

    async fn host(&self, lane: &check::Lane) -> Result<check_host::Settled> {
        let mut asked = self.asked.lock().unwrap();
        asked.push(format!("host {}", lane.node));
        match self.looks.lock().unwrap().pop_front() {
            Some(Err(why)) => bail!(why),
            Some(Ok(())) | None => Ok(check_host::Settled::assumed()),
        }
    }

    fn cluster(&self) -> &Kubectl {
        &self.kubectl
    }
}

fn source_at(head: &str) -> Source {
    Source {
        head: head.into(),
        changed: vec!["crates/core/boss-jobs/src/lib.rs".into()],
        manifests: ["crates/core/boss-jobs/Cargo.toml".to_string()].into(),
    }
}

fn now() -> DateTime<Utc> {
    "2026-12-17T10:01:00Z".parse().unwrap()
}

impl World {
    async fn new(name: &str) -> Arc<Self> {
        let store = Arc::new(InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let allow = [controls::READ_JOB, controls::UPDATE_JOB];
        let policy = allow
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
        let dir = boss_testing::scratch_dir(&format!("check-line-{name}"));
        let program = dir.join("kubectl");
        boss_testing::write_exec(
            &program,
            &KUBECTL.replace("@DIR@", &dir.display().to_string()),
        );
        let world = Self {
            http: crate::machine_http::MachineClient::unstamped(
                reqwest::Client::builder().no_proxy(),
            )
            .unwrap(),
            base,
            store,
            dir,
            kubectl: Kubectl {
                program: program.display().to_string(),
                ..Kubectl::default()
            },
            source: Mutex::new(Ok(Some(source_at(HEAD)))),
            asked: Mutex::default(),
            odd_row: Mutex::default(),
            page: Mutex::default(),
            run_read: Mutex::default(),
            looks: Mutex::default(),
            lane: Mutex::new("w-4"),
            level: Mutex::new(json!({"edit_level": "da'ta"})),
            cut: Mutex::default(),
            refusals: Default::default(),
            at_cut: Default::default(),
        };
        world.lists(&[]);
        Arc::new(world)
    }

    fn put(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }

    fn lists(&self, jobs: &[Value]) {
        self.put("jobs.json", &json!({ "items": jobs }).to_string());
    }

    /// The request's Job has ended `kind`, and its one pod left `log`.
    fn ends(&self, request: &Request, kind: &str, log: &str) {
        let job = job_of(request, Some(kind));
        self.put("job.json", &job.to_string());
        self.put("pods.json", &json!({"items": [pod_of(&job)]}).to_string());
        self.put("log", log);
        self.lists(&[job]);
    }

    fn sourced(&self, source: Sourced) {
        *self.source.lock().unwrap() = source;
    }

    /// A run the seat is building.
    async fn run(&self) -> Job {
        let mut run = Job::new(
            boss_jobs::agent_budget::RUN_KIND,
            Subject::new("custom", "bosspipeline"),
            "run",
            "emp-david",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(),
        );
        run.status = JobStatus::Open;
        run.metadata = json!({"agent": SEAT});
        self.store.create_job(&run).await.unwrap();
        let mut step = Step::new(run.id, "task", "Building", 2).with_assignee(SEAT);
        step.spec_slug = Some("building".into());
        step.status = StepStatus::Active;
        self.store.add_step(&step).await.unwrap();
        run
    }

    async fn metadata(&self, run: &Job) -> Value {
        self.store.get_job(&run.id).await.unwrap().unwrap().metadata
    }

    /// The seat files a request at `minute` past ten, as itself.
    async fn files(&self, run: &Job, minute: u32) -> Request {
        self.files_for(run, minute, Check::Tests).await
    }

    async fn files_for(&self, run: &Job, minute: u32, check: Check) -> Request {
        let request = Request {
            schema: check_request::SCHEMA,
            id: uuid::Uuid::new_v4(),
            asked_by: SEAT.into(),
            run: run.id.to_string().parse().unwrap(),
            branch: BRANCH.into(),
            head: HEAD.into(),
            check,
        };
        let command = check_request::file(&request, &self.metadata(run).await).unwrap();
        let mut stamp = EventStamp::new("jobs", SEAT.parse().unwrap());
        stamp.timestamp = now() - chrono::TimeDelta::minutes(30 - i64::from(minute));
        self.store
            .conditional_job_metadata_at(&run.id, &command, None, &stamp)
            .await
            .unwrap();
        request
    }

    /// Anyone who may update the run, through the plain merge door.
    async fn merge(&self, run: &Job, patch: Value) {
        let stamp = EventStamp::new("jobs", SEAT.parse().unwrap());
        self.store
            .merge_job_metadata_at(&run.id, patch.as_object().unwrap(), None, &stamp)
            .await
            .unwrap();
    }

    /// Someone writes a final answer to `request` over the run's copy.
    async fn writes_over(&self, run: &Job, outcome: &str, request: &Request) {
        let outcome = match outcome {
            "refused" => CheckOutcome::Refused {
                why: "by hand".into(),
            },
            _ => CheckOutcome::Ended {
                job: request.job_name(),
            },
        };
        let answer = check_request::answer(&self.metadata(run).await[KEY], outcome);
        self.merge(run, json!({ ANSWER_KEY: answer })).await;
    }

    async fn pass(&self) -> Vec<String> {
        self.pass_at(now()).await
    }

    async fn pass_at(&self, now: DateTime<Utc>) -> Vec<String> {
        pass(self, now, &mut *self.refusals.lock().await)
            .await
            .unwrap()
    }

    /// A pass a quarter of an hour from now by the clock the jobs API
    /// stamps with, when any create sent before it has settled.
    async fn later_pass(&self) -> Vec<String> {
        let later = boss_clock_client::wall_now() + chrono::TimeDelta::minutes(15);
        self.pass_at(later).await
    }

    async fn waits_at_the_cut(&self) {
        self.at_cut.notify_one();
        std::future::pending().await
    }

    fn cuts(&self, cut: Option<(&'static str, Cut)>) {
        *self.cut.lock().unwrap() = cut;
    }

    /// A pass ended while it waits at the cut, by its limit or a panic. The
    /// process goes on, and so does what it holds.
    async fn ended_pass(&self, key: &'static str, how: Cut) {
        self.cuts(Some((key, how)));
        tokio::select! {
            said = self.pass() => panic!("the pass never came to the cut: {said:?}"),
            () = self.at_cut.notified() => {}
        }
        self.cuts(None);
    }

    /// The same, and the process ends there: the next one has only what is
    /// on record.
    async fn stopped_pass(&self, key: &'static str, how: Cut) {
        self.ended_pass(key, how).await;
        self.refusals.lock().await.clear();
    }

    /// How many refusals this process holds.
    async fn held(&self) -> usize {
        self.refusals.lock().await.len()
    }

    /// A run whose create the cluster refused, and whose answer could not be
    /// written: the refusal is held. Answers still fail when this returns.
    async fn refused_unwritten(&self) -> Job {
        let run = self.run().await;
        self.files(&run, 0).await;
        self.put("refuse", "");
        self.cuts(Some((ANSWER_KEY, Cut::Fails)));
        let before = self.held().await;
        let said = self.pass().await.join("\n");
        assert!(said.contains("has no answer yet"), "{said}");
        assert_eq!((self.creates(), self.held().await), (1, before + 1));
        run
    }

    /// Newer runs whose requests have their answer, as many as one read
    /// takes: no older run is on the page.
    async fn newer_runs(&self) -> Vec<Job> {
        let mut newer = Vec::new();
        for _ in 0..RUNS_READ {
            let run = self.run().await;
            let request = self.files(&run, 0).await;
            self.writes_over(&run, "refused", &request).await;
            newer.push(run);
        }
        newer
    }

    /// The creates the cluster was sent since the last look.
    fn creates(&self) -> usize {
        self.calls().matches(" create ").count()
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    /// What the cluster was asked since the last look.
    fn calls(&self) -> String {
        let calls = fs::read_to_string(self.dir.join("calls")).unwrap_or_default();
        let _ = fs::remove_file(self.dir.join("calls"));
        calls
    }

    /// What the next looks at the host answer, in order.
    fn looks(&self, answers: &[std::result::Result<(), &'static str>]) {
        *self.looks.lock().unwrap() = answers.iter().copied().collect();
    }

    /// The looks at the host since the last call, by the host each was at.
    fn looked(&self) -> Vec<String> {
        let asked = self.asked().into_iter();
        asked
            .filter_map(|call| call.strip_prefix("host ").map(str::to_string))
            .collect()
    }

    /// The UID each Job was deleted under since the last call.
    fn withdrew(&self) -> Option<String> {
        let sent = fs::read_to_string(self.dir.join("deleted.json")).ok()?;
        fs::remove_file(self.dir.join("deleted.json")).unwrap();
        let sent: Value = serde_json::from_str(&sent).unwrap();
        Some(sent["preconditions"]["uid"].as_str()?.to_string())
    }

    /// `request` has its end: its Job was withdrawn, which judged nothing
    /// and refused nothing, and no later pass creates another.
    async fn ended_withdrawn(&self, run: &Job, why: &str, case: &str) {
        let (outcome, result) = (self.outcome(run).await, self.result(run).await);
        assert_eq!(outcome, "ended", "{case}: {result}");
        assert_eq!(
            (&result["status"], &result["exit"], &result["cause"]),
            (&json!("not-judged"), &json!(75), &json!("WITHDRAWN")),
            "{case}: {result}"
        );
        let said = result["reason"].as_str().unwrap();
        assert!(
            said.contains(why) && said.contains("ask again"),
            "{case}: {said}"
        );
        self.calls();
        self.lists(&[]);
        self.pass().await;
        assert!(self.later_pass().await.is_empty(), "{case}: it is final");
        assert_eq!((self.creates(), self.withdrew()), (0, None), "{case}");
        assert_eq!(self.outcome(run).await, "ended", "{case}");
    }

    async fn outcome(&self, run: &Job) -> Value {
        self.metadata(run).await[ANSWER_KEY]["outcome"].clone()
    }

    async fn result(&self, run: &Job) -> Value {
        self.metadata(run).await[check_request::RESULT_KEY].clone()
    }
}

/// The request's Job as the cluster shows it: running, or ended so.
fn job_of(request: &Request, ended: Option<&str>) -> Value {
    let status = match ended {
        None => json!({"active": 1}),
        Some(kind) => json!({"conditions": [{"type": kind, "status": "True"}]}),
    };
    json!({"metadata": {"name": request.job_name(), "uid": format!("uid-{}", request.id),
        "annotations": {"boss.dev/agent-run": request.run.to_string(),
        "boss.dev/check-branch": request.branch}}, "spec": pinned("w-4"), "status": status})
}

/// The part of a check Job that names the one host its pod may stand on.
fn pinned(host: &str) -> Value {
    json!({"template": {"spec": {"affinity": {"nodeAffinity": {
        "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
            {"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In",
                "values": [host]}]}]}}}}}})
}

/// The one pod of an ended `job`, as the Job controller made it.
fn pod_of(job: &Value) -> Value {
    let phase = match job.pointer("/status/conditions/0/type") {
        Some(kind) if kind == "Complete" => "Succeeded",
        _ => "Failed",
    };
    json!({"metadata": {"name": "its-pod", "ownerReferences": [
        {"kind": "Job", "controller": true, "uid": job["metadata"]["uid"]}]},
        "status": {"phase": phase}})
}

fn receipt_at(head: &str) -> String {
    let receipt = json!({"head": head, "base": "b", "seed": "none", "seconds": 9,
        "tests": {"passed": 3, "failed": 0, "ignored": 0}, "exit": 0, "status": "passed"});
    format!("compiling\ncheck-lane: receipt {receipt}\n")
}

/// The line as it stands on the day it lands: runs are open and none of
/// them asks. One read, and no cluster, forge or second call. Once every
/// request there is was refused, the pass adds one read each, of the
/// server's receipt of that answer, and asks the cluster and forge nothing.
#[tokio::test(flavor = "multi_thread")]
async fn with_no_request_on_record_a_pass_is_one_bounded_read() {
    let world = World::new("idle").await;
    let run = world.run().await;
    world.run().await;
    assert!(world.pass().await.is_empty());
    let one_read = [format!("GET {}", asking())];
    assert_eq!(world.asked(), one_read);
    assert!(asking().contains("&limit=20") && asking().contains("&pick="));
    assert_eq!(world.calls(), "", "the cluster was not asked");

    world.files(&run, 0).await;
    world.sourced(Ok(None));
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "refused");
    world.asked();
    world.calls();
    assert!(world.pass().await.is_empty());
    let [listed, kept] = world.asked().try_into().unwrap();
    assert_eq!([listed], one_read);
    let answer = check_request::answer_id(&world.metadata(&run).await[KEY]);
    let receipt = format!("GET /api/jobs/{}/metadata/conditional/{answer}?", run.id);
    assert!(kept.starts_with(&receipt), "{kept}");
    assert_eq!(world.calls(), "");
}

/// The whole of one request: made from this binary's own manifest for the
/// crates the branch changed, answered, left alone while it runs, and its
/// result put on the run once.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_created_answered_and_collected_once() {
    let world = World::new("whole").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    let job = request.job_name();

    let said = world.pass().await;
    assert!(said[0].ends_with(&format!("has Job {job}")), "{said:?}");
    let sent: Value =
        yaml_serde::from_str(&fs::read_to_string(world.dir.join("sent.yaml")).unwrap()).unwrap();
    assert_eq!(sent["metadata"]["name"], json!(job));
    let seen = seen_job(&sent).unwrap();
    assert_eq!(
        (seen.run, seen.branch),
        (request.run.to_string(), BRANCH.into())
    );
    assert!(
        sent.to_string()
            .contains(r#"{"name":"CHECK_CRATES","value":"boss-jobs"}"#)
    );
    assert_eq!(world.outcome(&run).await, "created");
    assert_eq!(world.calls().matches(" create ").count(), 1);

    // It runs. Nothing is waited for and nothing more is asked of it.
    world.lists(&[job_of(&request, None)]);
    assert!(world.pass().await.is_empty());
    assert!(
        !world.calls().contains("logs"),
        "a running Job is not followed"
    );
    assert_eq!(world.result(&run).await, Value::Null);

    world.ends(&request, "Complete", &receipt_at(HEAD));
    let said = world.pass().await;
    assert!(said[0].contains("ended \"passed\""), "{said:?}");
    let result = world.result(&run).await;
    assert_eq!(
        (&result["status"], &result["head"]),
        (&json!("passed"), &json!(HEAD))
    );
    assert_eq!(result["job"], json!(job));
    assert_eq!(world.outcome(&run).await, "ended");

    // Once collected it is not written again, whatever stands there since.
    world
        .merge(
            &run,
            json!({ check_request::RESULT_KEY: {"job": "a later one"} }),
        )
        .await;
    world.asked();
    world.calls();
    assert!(world.pass().await.is_empty());
    assert_eq!(world.calls(), "");
    assert_eq!(world.result(&run).await["job"], "a later one");
}

/// A request that is no request, one whose asker no receipt can be read
/// for, a row that is not a run and a branch that cannot be read: each is
/// its own line, and the sound request beside them is created.
#[tokio::test(flavor = "multi_thread")]
async fn one_bad_request_costs_the_others_nothing() {
    let world = World::new("bad").await;
    let (good, garbage, long) = (world.run().await, world.run().await, world.run().await);
    world.files(&good, 5).await;
    world
        .merge(&garbage, json!({ KEY: ["not", "a", "request"] }))
        .await;
    let forged = json!({"schema": 1, "id": uuid::Uuid::new_v4(), "asked_by": "a".repeat(300),
        "run": long.id.to_string(), "branch": BRANCH, "head": HEAD});
    world.merge(&long, json!({ KEY: forged })).await;
    *world.odd_row.lock().unwrap() = Some(json!({"id": "a-row-of-nothing"}));

    let said = world.pass().await.join("\n");
    assert!(said.contains("run a-row-of cannot be read"), "{said}");
    assert_eq!(world.outcome(&garbage).await, "refused");
    assert_eq!(world.outcome(&long).await, "refused");
    assert_eq!(world.outcome(&good).await, "created", "{said}");

    // A branch that cannot be read is said, and asked again.
    let later = world.run().await;
    world.files(&later, 6).await;
    world.sourced(Err("the forge did not answer".into()));
    let said = world.pass().await.join("\n");
    assert!(said.contains("the forge did not answer"), "{said}");
    assert_eq!(world.outcome(&later).await, Value::Null);
    world.sourced(Ok(Some(source_at(HEAD))));
    world.pass().await;
    assert_eq!(world.outcome(&later).await, "created");
}

/// The lane's Jobs unread, or read in part, create nothing and refuse
/// nothing; and a taken lane costs no read of the branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_jobs_that_is_not_whole_creates_nothing() {
    let cut = |metadata: Value| json!({"metadata": metadata, "items": []});
    assert_eq!(seen_jobs(&json!({"items": []})), Ok(vec![]), "the control");
    for (list, says) in [
        (cut(json!({"continue": "abc"})), "cut short"),
        (cut(json!({"remainingItemCount": 3})), "cut short"),
        (json!({"kind": "JobList"}), "no `items`"),
        (json!({"items": [{"metadata": {}}]}), "has no name"),
    ] {
        assert!(seen_jobs(&list).unwrap_err().contains(says), "{list}");
    }

    let world = World::new("cut").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.put("jobs.json", &cut(json!({"continue": "abc"})).to_string());
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("waits") && said.contains("cut short"),
        "{said}"
    );
    let observed = world.metadata(&run).await[check_request::WAIT_KEY].clone();
    assert!(observed["why"].as_str().unwrap().contains("cut short"));
    fs::remove_file(world.dir.join("jobs.json")).unwrap();
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("waits: the check Jobs were not read"),
        "{said}"
    );
    assert!(!world.calls().contains(" create "));
    assert_eq!(world.outcome(&run).await, Value::Null);
    assert_eq!(
        world.metadata(&run).await[check_request::WAIT_KEY],
        observed
    );

    let mut other = job_of(&world.files(&run, 1).await, None);
    other["metadata"]["name"] = json!("check-lane-a-builders");
    world.lists(&[other]);
    world.asked();
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("check-lane-a-builders for feat/x has the lane"),
        "{said}"
    );
    assert!(!world.asked().iter().any(|call| call.starts_with("branch")));
}

/// The create answers that the name is taken. The Job is read by that name
/// and is the answer only when it is this run's and this branch's. One that
/// could not be read is neither, and the next pass judges the listed one.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_already_taken_is_read_before_it_is_believed() {
    for (name, run_of_it, outcome) in [
        ("ours", None, "created"),
        ("theirs", Some(OTHER_RUN), "refused"),
    ] {
        for read_at_once in [true, false] {
            let world = World::new(&format!("taken-{name}-{read_at_once}")).await;
            let run = world.run().await;
            let request = world.files(&run, 0).await;
            world.put("taken", "");
            let mut there = job_of(&request, None);
            if let Some(other) = run_of_it {
                there["metadata"]["annotations"]["boss.dev/agent-run"] = json!(other);
            }
            if read_at_once {
                world.put("job.json", &there.to_string());
            }
            let said = world.pass().await.join("\n");
            if !read_at_once {
                assert!(
                    said.contains("has no answer yet"),
                    "unread, it is neither: {said}"
                );
                assert_eq!(world.outcome(&run).await, Value::Null);
                world.lists(&[there]);
                world.pass().await;
            }
            assert_eq!(world.outcome(&run).await, outcome, "{name}: {said}");
            assert_eq!(world.creates(), 1, "{name}");
        }
    }
}

/// THE TWO CONTRACTS OF A CREATE, TOGETHER (review 6921fe8e F3). The host
/// is read before the create is put on record, so one that is not ready is
/// a wait: only a diagnostic is recorded. The next pass checks readiness
/// again before it may send a create.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_not_ready_puts_no_create_on_record() {
    let world = World::new("host-not-ready").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.looks(&[Err("not yet: w-4 is full"), Err("not yet: w-4 is full")]);
    let mut observed = None;
    for pass_number in 0..2 {
        world.asked();
        let said = world.pass().await.join("\n");
        assert!(said.contains("has no answer yet: not yet"), "{said}");
        let metadata = world.metadata(&run).await;
        assert_eq!((world.creates(), &metadata[SENT]), (0, &Value::Null));
        assert_eq!(metadata[ANSWER_KEY], Value::Null);
        let wait = &metadata[check_request::WAIT_KEY];
        assert_eq!(wait["why"], "not yet: w-4 is full");
        assert_eq!(
            wait["request_sha256"],
            check_request::answer(&metadata[KEY], CheckOutcome::Refused { why: String::new() })
                .request_sha256
        );
        if let Some(first) = &observed {
            assert_eq!(wait, first);
        }
        observed = Some(wait.clone());
        let writes = world
            .asked()
            .iter()
            .filter(|call| call.starts_with("POST "))
            .count();
        assert_eq!(writes, [1, 0][pass_number]);
    }
    world.looked();
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
    assert_eq!(world.looked(), ["w-4", "w-4"], "before it and after it");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
}

/// A build that goes to its gate while its request waits (a35c0906): the
/// request ends once, with why it waited, and no Job is made for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_still_waiting_when_its_build_ends_is_overtaken_once() {
    let world = World::new("overtaken").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.looks(&[Err("not yet: w-4 is full")]);
    world.pass().await;
    assert_eq!(world.outcome(&run).await, Value::Null);

    let mut steps = world.store.list_steps_versioned(&run.id).await.unwrap();
    let (mut step, read) = steps.remove(0);
    step.status = StepStatus::Completed;
    step.completed_at = Some(now());
    let store = &world.store;
    store
        .update_step_if_unchanged_at(&step, read, now(), &[])
        .await
        .unwrap();
    let said = world.pass().await.join("\n");
    assert!(said.contains("overtaken: "), "{said}");
    assert!(said.contains("not yet: w-4 is full"), "{said}");
    assert_eq!(world.outcome(&run).await, "overtaken");

    world.asked();
    world.pass().await;
    let writes = world.asked();
    assert!(
        !writes.iter().any(|call| call.starts_with("POST ")),
        "{writes:?}"
    );
    assert_eq!(world.creates(), 0);
}

/// A create that made its Job, or met the request's own already there, is
/// answered only once the host was read again with that Job standing. A
/// host that is not the Job's any more, or not shown to have its room, has
/// the Job withdrawn under its own uid. That is the request's end: nothing
/// was judged, nothing refused, and no second check is made.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_host_does_not_hold_is_withdrawn_and_never_made_again() {
    const FULL: &str = "not yet: a worker took its room";
    for (case, taken, on, looks, why) in [
        ("made", false, "w-4", 2, FULL),
        ("there", true, "w-4", 2, FULL),
        // The row's host was read, and this Job is on another.
        ("there-elsewhere", true, "w-1", 1, "not on w-4"),
    ] {
        let world = World::new(&format!("withdrawn-{case}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        if taken {
            world.put("taken", "");
        }
        let mut there = job_of(&request, None);
        there["spec"] = pinned(on);
        world.put("job.json", &there.to_string());
        world.looks(&[Ok(()), Err(FULL)]);
        let said = world.pass().await.join("\n");
        assert!(said.contains("withdrawn"), "{case}: {said}");
        assert_eq!(world.looked().len(), looks, "{case}");
        let uid = there["metadata"]["uid"].as_str().unwrap().to_string();
        assert_eq!((world.creates(), world.withdrew()), (1, Some(uid)));
        world.ended_withdrawn(&run, why, case).await;
        // The control: the seat asks again, and that is another request.
        let _ = fs::remove_file(world.dir.join("taken"));
        world.looks(&[]);
        world.files(&run, 20).await;
        world.pass().await;
        assert_eq!(world.outcome(&run).await, "created", "{case}");
    }
}

/// Someone else's Job by the request's name is refused as it always was. It
/// is never deleted, wherever it is and whatever the host has room for.
#[tokio::test(flavor = "multi_thread")]
async fn another_runs_job_is_never_withdrawn() {
    for on in ["w-4", "w-1"] {
        let world = World::new(&format!("theirs-on-{on}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        let mut there = job_of(&request, None);
        there["metadata"]["annotations"]["boss.dev/agent-run"] = json!(OTHER_RUN);
        there["spec"] = pinned(on);
        world.put("taken", "");
        world.put("job.json", &there.to_string());
        world.looks(&[Ok(()), Err("not yet")]);
        world.pass().await;
        assert_eq!(world.outcome(&run).await, "refused", "{on}");
        assert_eq!((world.creates(), world.withdrew()), (1, None), "{on}");
    }

    // Nor one made again by its name and for the same request: the uid that
    // was found is not the one read back.
    let world = World::new("made-again-read-back").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
    let mut there = job_of(&request, None);
    world.lists(std::slice::from_ref(&there));
    there["metadata"]["uid"] = json!("uid-other");
    world.put("job.json", &there.to_string());
    world.looks(&[Err("not yet")]);
    let said = world.pass().await.join("\n");
    assert!(said.contains("may still stand"), "{said}");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
    assert_eq!(world.outcome(&run).await, Value::Null);

    // Nor when it took the name after this request's own was made: what is
    // read back is not this request's, so nothing is deleted or answered.
    let world = World::new("theirs-read-back").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    let mut there = job_of(&request, None);
    there["metadata"]["annotations"]["boss.dev/agent-run"] = json!(OTHER_RUN);
    world.put("job.json", &there.to_string());
    world.looks(&[Ok(()), Err("not yet")]);
    let said = world.pass().await.join("\n");
    assert!(said.contains("may still stand"), "{said}");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
    assert_eq!(world.outcome(&run).await, Value::Null);
}

/// The conductor stopped between its create and the answer, so nobody read
/// the host with the Job standing. The next one does before it answers, and
/// by the row as it is then. An ended Job takes no room, so it is answered
/// and collected wherever it ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_found_unanswered_is_kept_only_on_a_host_read_again() {
    for (case, moved, look, outcome) in [
        ("holds", false, Ok(()), "created"),
        ("full", false, Err("not yet: w-4 is full"), "ended"),
        ("row-moved", true, Ok(()), "ended"),
    ] {
        let world = World::new(&format!("found-{case}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
        assert_eq!(world.creates(), 1);
        let there = job_of(&request, None);
        world.lists(std::slice::from_ref(&there));
        world.put("job.json", &there.to_string());
        world.looked();
        world.looks(&[look]);
        if moved {
            *world.lane.lock().unwrap() = "w-1";
        }
        let said = world.pass().await.join("\n");
        assert_eq!(world.outcome(&run).await, outcome, "{case}: {said}");
        assert_eq!(world.creates(), 0, "{case}");
        match outcome {
            "created" => assert_eq!((world.looked().len(), world.withdrew()), (1, None)),
            _ => {
                assert!(world.withdrew().is_some(), "{case}");
                let why = if moved { "not on w-1" } else { "w-4 is full" };
                world.ended_withdrawn(&run, why, case).await;
            }
        }
    }

    for met in [false, true] {
        let world = World::new(&format!("found-ended-{met}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        *world.lane.lock().unwrap() = "w-1";
        if met {
            // There by its name, and not in the list the pass began with.
            world.put("taken", "");
            let ended = job_of(&request, Some("Complete"));
            world.put("job.json", &ended.to_string());
            world.looks(&[Ok(()), Err("not yet")]);
        } else {
            world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
            world.ends(&request, "Complete", &receipt_at(HEAD));
            world.looks(&[Err("not yet")]);
        }
        world.pass().await;
        assert_eq!(world.outcome(&run).await, "created", "met {met}");
        world.ends(&request, "Complete", &receipt_at(HEAD));
        world.pass().await;
        assert_eq!(world.result(&run).await["status"], "passed", "met {met}");
        assert_eq!((world.creates(), world.withdrew()), (1, None), "met {met}");
    }
}

/// A withdrawal is held until it is written, so at the bound of what is
/// held a found Job waits too, and is not withdrawn unheld.
#[tokio::test(flavor = "multi_thread")]
async fn no_found_job_is_withdrawn_while_too_many_answers_are_unwritten() {
    let world = World::new("found-at-the-bound").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
    assert_eq!(world.creates(), 1);
    // Held for runs that cannot be read, so none of them is let go.
    let refused = CheckOutcome::Refused { why: "no".into() };
    let reply = Reply::from(check_request::answer(&Value::Null, refused));
    for _ in 0..REFUSALS_HELD {
        let run = JobId::new();
        let reply = reply.clone();
        let held = Refusal { run, reply };
        let id = uuid::Uuid::new_v4();
        world.refusals.lock().await.insert(id, held);
    }
    let there = job_of(&request, None);
    world.lists(std::slice::from_ref(&there));
    world.put("job.json", &there.to_string());
    world.looks(&[Err("not yet: full")]);
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("waits: 20 refusals are not written yet"),
        "{said}"
    );
    assert_eq!((world.withdrew(), world.held().await), (None, 20));
    // One place is free, and the Job is judged.
    world.refusals.lock().await.pop_first();
    world.pass().await;
    assert!(world.withdrew().is_some());
    assert_eq!(world.outcome(&run).await, "ended");
}

/// A Job that was answered for was read with its host. The row may move
/// while it runs: it is left to end where it is, and its result is its own.
#[tokio::test(flavor = "multi_thread")]
async fn an_answered_job_runs_on_when_the_row_moves() {
    let world = World::new("answered-moved").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
    *world.lane.lock().unwrap() = "w-1";
    world.looks(&[Err("not yet"), Err("not yet")]);
    world.lists(&[job_of(&request, None)]);
    assert!(world.pass().await.is_empty(), "it runs, and is left alone");
    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.pass().await;
    assert_eq!(world.result(&run).await["status"], "passed");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
}

/// A withdrawal that failed is no end: the Job may stand, so nothing is
/// answered, and the next pass reads its host again and keeps it or tries
/// again. One already being deleted is waited out, and never kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_could_not_be_withdrawn_is_judged_again() {
    for holds in [true, false] {
        let world = World::new(&format!("kept-{holds}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        let there = job_of(&request, None);
        world.put("job.json", &there.to_string());
        world.put("keep", "");
        world.looks(&[Ok(()), Err("not yet: full")]);
        let said = world.pass().await.join("\n");
        for part in ["may still stand", "not yet: full", "Conflict"] {
            assert!(said.contains(part), "{part:?} missing: {said}");
        }
        assert_eq!(world.outcome(&run).await, Value::Null);
        assert_eq!((world.creates(), world.held().await), (1, 0));

        world.withdrew();
        fs::remove_file(world.dir.join("keep")).unwrap();
        world.lists(std::slice::from_ref(&there));
        if holds {
            world.pass().await;
            assert_eq!(world.outcome(&run).await, "created");
            assert_eq!((world.creates(), world.withdrew()), (0, None));
        } else {
            world.looks(&[Err("not yet: still full")]);
            world.pass().await;
            assert!(world.withdrew().is_some());
            world.ended_withdrawn(&run, "still full", "again").await;
        }
    }

    let world = World::new("being-deleted").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
    let mut there = job_of(&request, None);
    there["metadata"]["deletionTimestamp"] = json!("2026-12-17T10:01:00Z");
    world.lists(&[there]);
    let said = world.pass().await.join("\n");
    assert!(said.contains("is being deleted"), "{said}");
    assert_eq!(world.outcome(&run).await, Value::Null);
    world.lists(&[]);
    world.later_pass().await;
    assert_eq!(world.outcome(&run).await, "unknown");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
}

/// The Job ended between the read that found it running and the withdrawal:
/// it is not deleted, and its result is collected.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ended_meanwhile_is_collected_and_not_withdrawn() {
    let world = World::new("ended-meanwhile").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.lists(&[job_of(&request, None)]);
    world.looks(&[Err("not yet")]);
    let said = world.pass().await.join("\n");
    assert!(said.contains("it ended meanwhile"), "{said}");
    assert_eq!((world.creates(), world.withdrew()), (1, None));
    assert_eq!(world.outcome(&run).await, Value::Null);

    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.pass().await;
    world.pass().await;
    assert_eq!(world.result(&run).await["status"], "passed");
}

/// A withdrawal is told once like a refusal is: one that could not be
/// written is held and written later, on a run that is off the page too.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_that_was_not_written_is_written_later() {
    let world = World::new("withdrawal-unwritten").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    let there = job_of(&request, None);
    world.put("job.json", &there.to_string());
    world.looks(&[Ok(()), Err("not yet: full")]);
    world.cuts(Some((ANSWER_KEY, Cut::Fails)));
    world.pass().await;
    assert_eq!((world.creates(), world.held().await), (1, 1));
    // The cluster may show it for a while. It is not judged again.
    world.lists(&[there]);
    world.withdrew();
    world.pass().await;
    assert_eq!((world.withdrew(), world.held().await), (None, 1));
    world.cuts(None);
    world.pass().await;
    assert_eq!(world.held().await, 0);
    world.ended_withdrawn(&run, "full", "held").await;
}

/// Review b675eeba F4: a request's result may be written long after it was
/// read, and the run's own `boss check` may have recorded a newer one in
/// between. Neither a withdrawal held over a failed write nor a collected
/// result replaces it, and the request still has its own end.
#[tokio::test(flavor = "multi_thread")]
async fn a_requests_result_never_replaces_the_runs_own_later_check() {
    let own = json!({"job": "check-lane-own", "status": "passed"});
    let world = World::new("own-check").await;
    let direct = async |run: &Job| {
        world.merge(run, json!({ check::RECEIPT_KEY: own })).await;
    };

    let withdrawn = world.run().await;
    let request = world.files(&withdrawn, 0).await;
    world.put("job.json", &job_of(&request, None).to_string());
    world.looks(&[Ok(()), Err("not yet: full")]);
    world.cuts(Some((ANSWER_KEY, Cut::Fails)));
    world.pass().await;
    assert_eq!(world.held().await, 1, "the withdrawal is not written yet");
    direct(&withdrawn).await;
    world.cuts(None);
    world.withdrew();
    world.pass().await;
    assert_eq!(world.held().await, 0, "and is written now");
    assert_eq!(world.outcome(&withdrawn).await, "ended");
    assert_eq!(world.metadata(&withdrawn).await[check::RECEIPT_KEY], own);

    let collected = world.run().await;
    let request = world.files(&collected, 0).await;
    world.lists(&[]);
    world.pass().await;
    direct(&collected).await;
    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.pass().await;
    assert_eq!(world.outcome(&collected).await, "ended");
    assert_eq!(world.metadata(&collected).await[check::RECEIPT_KEY], own);
}

/// The lane fetches the branch's tip when it starts, so a pass may be of
/// another commit. It is written as judging nothing, and names both.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_for_another_head_judges_nothing() {
    let world = World::new("moved").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    world.ends(&request, "Complete", &receipt_at(MOVED));
    world.pass().await;
    let result = world.result(&run).await;
    assert_eq!(
        (&result["status"], &result["exit"]),
        (&json!("not-judged"), &json!(75))
    );
    let why = result["reason"].as_str().unwrap();
    assert!(why.contains(MOVED) && why.contains(HEAD), "{why}");
}

/// A result that cannot be read is left for the next pass and holds back
/// no other request. One that can no longer be read is said to be lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_not_read_is_tried_again_and_a_lost_one_is_said() {
    let world = World::new("unread").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    world.lists(&[job_of(&request, Some("Complete"))]);
    world.put("job.json", "not json");
    let next = world.run().await;
    world.files(&next, 1).await;
    let said = world.pass().await.join("\n");
    assert!(said.contains("has no result yet"), "{said}");
    assert_eq!(world.outcome(&next).await, "created", "{said}");
    assert_eq!(world.result(&run).await, Value::Null);
    assert_eq!(world.outcome(&run).await, "created", "still owed");

    world.put("jobs.json", "");
    world.pass().await;
    assert_eq!(
        world.outcome(&run).await,
        "created",
        "an unread list loses nothing"
    );
    world.lists(&[]);
    world.pass().await;
    assert_eq!(world.result(&run).await["cause"], "JOB GONE");
    assert_eq!(world.outcome(&run).await, "ended");
}

/// ac55aba2, through the door the conductor uses: a refusal taken off the
/// run is still the request's answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_taken_off_the_run_creates_nothing() {
    let world = World::new("final").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.sourced(Ok(Some(source_at(MOVED))));
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "refused");
    world.merge(&run, json!({ ANSWER_KEY: null })).await;
    world.sourced(Ok(Some(source_at(HEAD))));
    assert!(world.pass().await.is_empty());
    assert!(!world.calls().contains(" create "));
    // The control: the seat asks again, and that is another request.
    world.files(&run, 1).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
}

/// The server's receipt of the conductor's answer to the request standing
/// on `run`, read through the door the pass reads it by.
async fn kept_answer(world: &World, run: &Job, id: uuid::Uuid) -> Option<Value> {
    let run = world.store.get_job(&run.id).await.unwrap().unwrap();
    receipt(world, &run, &crate::identity::conductor(), id)
        .await
        .unwrap()
        .map(|kept| kept.command.patch[ANSWER_KEY].clone())
}

/// Review 3a36bbc6 F1: the cluster judged the create and said no, so
/// nothing was made. That is the request's answer, written once through
/// the conditional door, and no later pass asks the cluster again, also
/// once the run's copy of the answer is taken off it.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_the_cluster_refuses_is_answered_once() {
    let world = World::new("create-refused").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.put("refuse", "");
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("refused: the cluster refused the check Job"),
        "{said}"
    );
    assert_eq!(world.outcome(&run).await, "refused");
    for _ in 0..2 {
        world.pass().await;
    }
    world.merge(&run, json!({ ANSWER_KEY: null })).await;
    assert!(world.pass().await.is_empty());
    assert_eq!(world.calls().matches(" create ").count(), 1);
    let stored = world.metadata(&run).await[KEY].clone();
    let kept = kept_answer(&world, &run, check_request::answer_id(&stored)).await;
    let kept = kept.expect("the refusal's receipt is the server's");
    assert_eq!(kept["outcome"], "refused");
    assert!(
        kept["why"].as_str().unwrap().contains("(Forbidden)"),
        "{kept}"
    );
}

/// Review d196f135 F1: the cluster refused the create, and the refusal
/// could not be written. The create is not sent again: the answer that is
/// known is written when it can be, with the cluster's own words.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_was_not_written_is_written_later_and_never_sent_again() {
    let world = World::new("refusal-unwritten").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.put("refuse", "");
    world.cuts(Some((ANSWER_KEY, Cut::Fails)));
    for _ in 0..3 {
        let said = world.pass().await.join("\n");
        assert!(said.contains("has no answer yet"), "{said}");
    }
    assert_eq!(world.outcome(&run).await, Value::Null);
    assert_eq!(world.creates(), 1, "refused once, and asked once");

    // The cluster would take it now. The refusal is still the answer.
    fs::remove_file(world.dir.join("refuse")).unwrap();
    world.cuts(None);
    world.pass().await;
    let answer = world.metadata(&run).await[ANSWER_KEY].clone();
    assert_eq!(answer["outcome"], "refused", "{answer}");
    assert!(answer["why"].as_str().unwrap().contains("(Forbidden)"));
    world.later_pass().await;
    assert_eq!(world.creates(), 0);
}

/// Review f43e056c F2: a page takes [`RUNS_READ`] runs and says when there
/// are more. A request that is not on it is not gone, and the refusal held
/// for it is still its answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_truncated_request_page_keeps_an_observed_refusal() {
    let world = World::new("refusal-off-first-page").await;
    let run = world.refused_unwritten().await;
    let newer_runs = world.newer_runs().await;
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("21 runs carry a request and 20 were read"),
        "{said}"
    );
    assert_eq!(world.creates(), 0);

    for newer in newer_runs {
        world.merge(&newer, json!({ KEY: null })).await;
    }
    world.cuts(None);
    world.later_pass().await;
    assert_eq!(world.creates(), 0);
    assert_eq!(world.outcome(&run).await, "refused");
}

/// The same, and the page stays full: the refusal is written on the first
/// pass that can write it, and is held no longer.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_held_for_a_run_off_the_page_is_written_without_the_page() {
    let world = World::new("refusal-off-every-page").await;
    let run = world.refused_unwritten().await;
    world.newer_runs().await;
    world.cuts(None);
    let said = world.pass().await.join("\n");
    assert!(said.contains("20 were read"), "{said}");
    let answer = world.metadata(&run).await[ANSWER_KEY].clone();
    assert_eq!(answer["outcome"], "refused", "{answer}");
    assert!(answer["why"].as_str().unwrap().contains("(Forbidden)"));
    assert_eq!((world.creates(), world.held().await), (0, 0));
}

/// Nor is a page that looks whole any evidence: one a denied read answers
/// with nothing in it, and one whose row cannot be read. A read of the run
/// itself that fails, is denied or answers with another run says nothing of
/// it either, and the request is not judged without the refusal meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_without_the_request_lets_go_of_no_refusal() {
    type Page = fn(&mut Value);
    type RunRead = fn(Value) -> Result<Value>;
    let cut: RunRead = |_| bail!("GET: HTTP 503: the read was cut");
    let denied: RunRead = |_| bail!("GET: HTTP 404: job not found");
    let anothers: RunRead = |mut run| {
        run["id"] = json!(OTHER_RUN);
        run["metadata"] = json!({});
        Ok(run)
    };
    let empty: Page = |page| *page = json!({"data": [], "total": 0});
    let unread_row: Page = |page| page["data"][0]["steps"] = Value::Null;
    let whole: Page = |_| ();
    for (name, page, run_read) in [
        ("denied", empty, denied),
        ("unread-row", unread_row, cut),
        ("unread-run", whole, cut),
        ("anothers-run", whole, anothers),
    ] {
        let world = World::new(&format!("refusal-read-{name}")).await;
        let run = world.refused_unwritten().await;
        *world.page.lock().unwrap() = Some(page);
        *world.run_read.lock().unwrap() = Some(run_read);
        world.cuts(None);
        let said = world.later_pass().await.join("\n");
        assert_eq!(world.held().await, 1, "{name}: {said}");
        assert!(said.contains("has no answer yet"), "{name}: {said}");
        assert_eq!(world.outcome(&run).await, Value::Null, "{name}");

        *world.page.lock().unwrap() = None;
        *world.run_read.lock().unwrap() = None;
        world.later_pass().await;
        assert_eq!(world.outcome(&run).await, "refused", "{name}");
        assert_eq!((world.creates(), world.held().await), (0, 0), "{name}");
    }
}

/// What does let go of it is the run's own word that the request is closed,
/// withdrawn or replaced, or the server's receipt of its answer. Answers
/// still fail throughout, so none of these is a write that got through.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_let_go_on_evidence_about_its_own_request() {
    for how in ["closed", "cancelled", "withdrawn", "replaced"] {
        let world = World::new(&format!("refusal-{how}")).await;
        let run = world.refused_unwritten().await;
        // Nothing new is created meanwhile, so nothing new is held.
        world.sourced(Err("the forge is down".into()));
        match how {
            "withdrawn" => world.merge(&run, json!({ KEY: null })).await,
            "replaced" => drop(world.files(&run, 1).await),
            _ => {
                let mut ended = world.store.get_job(&run.id).await.unwrap().unwrap();
                ended.status = match how {
                    "closed" => JobStatus::Closed,
                    _ => JobStatus::Cancelled,
                };
                world.store.update_job(&ended).await.unwrap();
            }
        }
        world.pass().await;
        assert_eq!((world.creates(), world.held().await), (0, 0), "{how}");
        assert_eq!(world.outcome(&run).await, Value::Null, "{how}");
    }

    // Written, and the pass ended before it heard so.
    let world = World::new("refusal-answered").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.put("refuse", "");
    world.ended_pass(ANSWER_KEY, Cut::LandsUnheard).await;
    assert_eq!((world.creates(), world.held().await), (1, 1));
    world.merge(&run, json!({ ANSWER_KEY: null })).await;
    world.cuts(Some((ANSWER_KEY, Cut::Fails)));
    assert!(world.pass().await.is_empty(), "it has its answer");
    assert_eq!((world.creates(), world.held().await), (0, 0));
}

/// What is held has a bound and drops nothing at it: with as many refusals
/// unwritten as one read takes runs, no other create is sent or put on
/// record until one of them is written.
#[tokio::test(flavor = "multi_thread")]
async fn no_create_is_sent_while_too_many_refusals_are_unwritten() {
    let world = World::new("refusals-bound").await;
    let mut runs = Vec::new();
    for _ in 0..REFUSALS_HELD {
        runs.push(world.refused_unwritten().await);
    }
    let one_more = world.run().await;
    world.files(&one_more, 0).await;
    let said = world.pass().await.join("\n");
    assert!(
        said.contains("waits: 20 refusals are not written yet"),
        "{said}"
    );
    assert_eq!((world.creates(), world.held().await), (0, REFUSALS_HELD));
    assert_eq!(world.metadata(&one_more).await[SENT], Value::Null);

    world.cuts(None);
    world.pass().await;
    runs.push(one_more);
    for run in &runs {
        assert_eq!(world.outcome(run).await, "refused");
    }
    assert_eq!((world.creates(), world.held().await), (1, 0));
}

/// The same, and the conductor stops between the refusal and its write. No
/// one knows the refusal any more, so none is claimed: the create is on
/// record as sent, its Job is looked for and, once it can no longer appear,
/// the answer is that its outcome is unknown. That is final.
#[tokio::test(flavor = "multi_thread")]
async fn a_conductor_stopped_before_the_answer_never_sends_the_create_again() {
    let world = World::new("refusal-stopped").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.put("refuse", "");
    world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
    assert_eq!(world.creates(), 1);
    fs::remove_file(world.dir.join("refuse")).unwrap();

    // Too soon to say: the create may still be on its way.
    let said = world.pass().await.join("\n");
    assert!(said.contains("waits"), "{said}");
    assert_eq!(world.outcome(&run).await, Value::Null);

    world.later_pass().await;
    let answer = world.metadata(&run).await[ANSWER_KEY].clone();
    assert_eq!(answer["outcome"], "unknown", "{answer}");
    assert_eq!(answer["job"], json!(request.job_name()));
    assert!(!answer.to_string().contains("refused"), "{answer}");

    world
        .merge(&run, json!({ ANSWER_KEY: null, SENT: null }))
        .await;
    assert!(world.later_pass().await.is_empty(), "it is final");
    assert_eq!(world.creates(), 0);
    // The control: the seat asks again, and that is another request.
    world.files(&run, 20).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
}

/// The create was made and its answer was lost. The Job is found by the
/// request's name, is the answer, and its result is collected; also when a
/// final answer was written over the run's copy by hand meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_whose_answer_was_lost_is_found_by_its_job() {
    for (name, by_hand) in [("alone", None), ("written-over", Some("refused"))] {
        let world = World::new(&format!("created-lost-{name}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        world.stopped_pass(ANSWER_KEY, Cut::Hangs).await;
        assert_eq!(world.creates(), 1);
        if let Some(outcome) = by_hand {
            world.writes_over(&run, outcome, &request).await;
        }
        world.ends(&request, "Complete", &receipt_at(HEAD));
        world.pass().await;
        assert_eq!(world.outcome(&run).await, "created", "{name}");
        world.pass().await;
        assert_eq!(world.result(&run).await["status"], "passed", "{name}");
        assert_eq!(world.creates(), 0, "{name}");
    }
}

/// A failed create that says nothing of whether the Job was made is not
/// sent again either, however long the conductor stays up.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_of_unknown_outcome_is_not_sent_again() {
    let world = World::new("create-unsure").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.put("unsure", "");
    for _ in 0..3 {
        world.pass().await;
    }
    assert_eq!(world.creates(), 1);
    assert_eq!(world.outcome(&run).await, Value::Null, "not said yet");
    world.later_pass().await;
    assert_eq!(world.outcome(&run).await, "unknown");
    assert_eq!(world.creates(), 0);
}

/// Nothing is sent that is not on record first. A record that did not land
/// sends nothing and is made again; one that landed unheard, or whose
/// conductor stopped before it sent, is taken for sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_is_on_record_before_it_is_sent() {
    let world = World::new("record-first").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.cuts(Some((SENT, Cut::Fails)));
    for _ in 0..2 {
        let said = world.pass().await.join("\n");
        assert!(said.contains("has no answer yet"), "{said}");
    }
    assert_eq!(world.creates(), 0, "no record, no create");
    world.cuts(None);
    world.pass().await;
    assert_eq!(world.creates(), 1);
    assert_eq!(world.outcome(&run).await, "created");
    // The run's next request is another create, over the old record.
    assert!(world.metadata(&run).await[SENT].is_object());
    world.files(&run, 20).await;
    world.pass().await;
    assert_eq!(world.creates(), 1);
    assert_eq!(world.outcome(&run).await, "created");

    let world = World::new("record-anothers").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.cuts(Some((SENT, Cut::Anothers)));
    let said = world.pass().await.join("\n");
    assert!(said.contains("the one on record is another's"), "{said}");
    assert_eq!(world.creates(), 0, "its sender sends it, and no one else");

    let world = World::new("record-unheard").await;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.stopped_pass(SENT, Cut::LandsUnheard).await;
    assert_eq!(world.metadata(&run).await[ANSWER_KEY], Value::Null);
    world.pass().await;
    world.later_pass().await;
    assert_eq!(world.creates(), 0);
    assert_eq!(world.outcome(&run).await, "unknown");
}

/// Review 3a36bbc6 F2: the run's answer is a copy anyone who may update
/// the run can take off it, and the server's receipt of it is the record.
/// A request whose Created answer is gone from the run still has its Job's
/// result collected, once; and once collected, nothing more is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_created_answer_taken_off_the_run_is_still_collected() {
    let world = World::new("created-kept").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
    world.merge(&run, json!({ ANSWER_KEY: null })).await;

    world.lists(&[job_of(&request, None)]);
    assert!(world.pass().await.is_empty(), "it runs, and is left alone");
    assert_eq!(world.outcome(&run).await, Value::Null);

    world.ends(&request, "Complete", &receipt_at(HEAD));
    let said = world.pass().await.join("\n");
    assert!(said.contains("ended \"passed\""), "{said}");
    assert_eq!(world.result(&run).await["status"], "passed");
    assert_eq!(world.outcome(&run).await, "ended");
    assert_eq!(world.calls().matches(" create ").count(), 1);

    // Ended on the server's word too: taken off again, it is not read
    // again, nothing is asked of the cluster, and a later result stands.
    world
        .merge(
            &run,
            json!({ ANSWER_KEY: null, check_request::RESULT_KEY: {"job": "a later one"} }),
        )
        .await;
    assert!(world.pass().await.is_empty());
    assert_eq!(world.calls(), "", "nothing asked of the cluster");
    assert_eq!(world.result(&run).await["job"], "a later one");
}

/// Both halves (item 7bfa8db1 point 1b): `boss check --ask` files over the
/// wire as the seat, this line creates the one Job and collects it, and the
/// verb answers what the line recorded.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_verb_asks_for_this_line_answers() {
    for (kind, exit) in [("Complete", 0), ("Failed", 101)] {
        let world = World::new(&format!("asked-{exit}")).await;
        let run = world.run().await;
        let line = async {
            while world.metadata(&run).await.get(KEY).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let request = Request::read(&world.metadata(&run).await[KEY]).unwrap();
            world.pass().await;
            assert_eq!(world.outcome(&run).await, "created");
            let mut log = receipt_at(HEAD);
            if exit != 0 {
                log = log
                    .replace("\"exit\":0", &format!("\"exit\":{exit}"))
                    .replace("\"status\":\"passed\"", "\"status\":\"failed\"");
            }
            world.ends(&request, kind, &log);
            world.pass().await;
            request
        };
        let id = run.id.to_string().parse().unwrap();
        let asked = crate::check_ask::tests::ask_over(
            &world.http,
            &world.base,
            (SEAT, id),
            (BRANCH, HEAD, Check::Tests),
        );
        let (asked, request) = tokio::join!(asked, line);
        assert_eq!(request.asked_by, SEAT);
        assert_eq!(world.calls().matches(" create ").count(), 1);
        match asked {
            Ok(result) if exit == 0 => assert_eq!(result, world.result(&run).await),
            Err(red) if exit == 101 => {
                assert!(!red.is::<check::NotJudged>(), "{red:#}");
                assert!(red.to_string().contains("101"), "{red:#}");
            }
            other => panic!("{kind}: {other:?}"),
        }
    }
}

/// The durable Refused control beside F2: a refusal taken off the run is
/// neither created nor collected.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_taken_off_the_run_is_not_collected() {
    let world = World::new("refused-kept").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.sourced(Ok(Some(source_at(MOVED))));
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "refused");
    world.merge(&run, json!({ ANSWER_KEY: null })).await;
    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.calls();
    assert!(world.pass().await.is_empty());
    assert_eq!(world.calls(), "", "nothing asked of the cluster");
    assert_eq!(world.result(&run).await, Value::Null);
}

/// A Job by the request's name that another run or branch is annotated
/// with is not this request's, and its result is not taken as one.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_is_not_the_requests_is_not_collected_as_its_result() {
    let world = World::new("not-its-job").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
    let other = "2e9ddee9-16b8-46fd-89c8-16fe1225cbc5";
    world.ends(&request, "Complete", &receipt_at(HEAD));
    let mut there = job_of(&request, Some("Complete"));
    there["metadata"]["annotations"]["boss.dev/agent-run"] = json!(other);
    world.lists(std::slice::from_ref(&there));
    world.put("job.json", &there.to_string());
    world.calls();
    world.pass().await;
    let result = world.result(&run).await;
    assert_eq!(
        (&result["status"], &result["exit"]),
        (&json!("not-judged"), &json!(75)),
        "{result}"
    );
    assert!(
        result["reason"].as_str().unwrap().contains(other),
        "{result}"
    );
    assert!(!world.calls().contains("logs"), "its log is not read");
    assert_eq!(world.outcome(&run).await, "ended");
}

/// Review aed2a70c, its F1: the list shows the request's own Job ended,
/// and the read of that name answers with another. Nothing the second one
/// says is the request's result, a passing receipt for the very head asked
/// for included, and its log is not read. A Job made again under the same
/// annotations is another Job: only its UID says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_is_the_listed_jobs_or_judges_nothing() {
    for (name, passes, change) in [
        ("itself", true, (|_| {}) as fn(&mut Value)),
        ("another-runs", false, |job| {
            job["metadata"]["uid"] = json!("uid-other");
            job["metadata"]["annotations"]["boss.dev/agent-run"] = json!(OTHER_RUN);
        }),
        ("made-again", false, |job| {
            job["metadata"]["uid"] = json!("uid-other");
        }),
        ("made-again-and-running", false, |job| {
            job["metadata"]["uid"] = json!("uid-other");
            job["status"] = json!({"active": 1});
        }),
        ("without-a-uid", false, |job| {
            job["metadata"].as_object_mut().unwrap().remove("uid");
        }),
        ("for-another-branch", false, |job| {
            job["metadata"]["annotations"]["boss.dev/check-branch"] = json!("feat/y");
        }),
        ("without-its-run", false, |job| {
            let noted = job["metadata"]["annotations"].as_object_mut().unwrap();
            noted.remove("boss.dev/agent-run");
        }),
    ] {
        let world = World::new(&format!("read-{name}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        world.pass().await;
        world.ends(&request, "Complete", &receipt_at(HEAD));
        let mut read = job_of(&request, Some("Complete"));
        change(&mut read);
        world.put("job.json", &read.to_string());
        world.put("pods.json", &json!({"items": [pod_of(&read)]}).to_string());
        world.calls();
        let said = world.pass().await;
        let result = world.result(&run).await;
        let logs = world.calls().contains(" logs ");
        if passes {
            assert_eq!(result["status"], "passed", "{name}, the control: {said:?}");
            assert!(logs);
            continue;
        }
        assert_eq!(
            (&result["status"], &result["exit"], &result["cause"]),
            (&json!("not-judged"), &json!(75), &json!("NOT ITS JOB")),
            "{name}: {result} {said:?}"
        );
        assert!(!logs, "{name}: its log is not read");
        assert_eq!(world.outcome(&run).await, "ended", "{name}");
    }
}

/// The same of the pod: a log is read off a pod the listed Job owns by its
/// UID, and never by the Job's name when there is none. A list of pods that
/// cannot be read, or was cut short, says neither, and is read again.
#[tokio::test(flavor = "multi_thread")]
async fn a_log_is_read_off_a_pod_the_listed_job_owns() {
    for kind in ["Complete", "Failed"] {
        let theirs = json!({"metadata": {"uid": "uid-other"},
            "status": {"conditions": [{"type": kind, "status": "True"}]}});
        for (name, pods) in [("theirs", json!([pod_of(&theirs)])), ("gone", json!([]))] {
            let world = World::new(&format!("pod-{name}-{kind}")).await;
            let run = world.run().await;
            let request = world.files(&run, 0).await;
            world.pass().await;
            world.ends(&request, kind, &receipt_at(HEAD));
            world.put("pods.json", &json!({ "items": pods }).to_string());
            world.calls();
            world.pass().await;
            let result = world.result(&run).await;
            assert_eq!(
                (&result["status"], &result["cause"]),
                (&json!("not-judged"), &json!("NO POD")),
                "{name} {kind}: {result}"
            );
            assert!(!world.calls().contains(" logs "), "{name} {kind}");
        }
    }

    let world = World::new("pods-unread").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    world.ends(&request, "Complete", &receipt_at(HEAD));
    let cut = r#"{"metadata": {"continue": "more"}, "items": []}"#;
    for unread in ["not json", "{}", cut] {
        world.put("pods.json", unread);
        world.calls();
        let said = world.pass().await.join("\n");
        assert!(said.contains("has no result yet"), "{unread}: {said}");
        assert!(!world.calls().contains(" logs "));
        assert_eq!(world.outcome(&run).await, "created", "still owed");
    }
    world.ends(&request, "Complete", &receipt_at(HEAD));
    world.pass().await;
    assert_eq!(world.result(&run).await["status"], "passed");
}

/// A listed Job that names no UID binds no later read to it, so none is
/// made and nothing is judged.
#[tokio::test(flavor = "multi_thread")]
async fn a_listed_job_without_a_uid_is_not_read_by_its_name() {
    let world = World::new("listed-without-uid").await;
    let run = world.run().await;
    let request = world.files(&run, 0).await;
    world.pass().await;
    world.ends(&request, "Complete", &receipt_at(HEAD));
    let mut listed = job_of(&request, Some("Complete"));
    listed["metadata"].as_object_mut().unwrap().remove("uid");
    world.lists(&[listed]);
    world.calls();
    world.pass().await;
    let result = world.result(&run).await;
    assert_eq!(
        (&result["status"], &result["cause"]),
        (&json!("not-judged"), &json!("NOT ITS JOB")),
        "{result}"
    );
    let calls = world.calls();
    assert!(!calls.contains(" get job ") && !calls.contains(" logs "));
}

/// Review aed2a70c, prior F2: the run's copy of an answer can be written
/// over, not only taken off. A refusal or an end written there by hand for
/// this very request does not stand before the server's receipt that its
/// Job was created: the result is still collected, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_final_answer_written_over_a_created_one_stops_no_collection() {
    for name in ["refused", "ended"] {
        let world = World::new(&format!("written-over-{name}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        world.pass().await;
        assert_eq!(world.outcome(&run).await, "created");
        world.writes_over(&run, name, &request).await;

        world.lists(&[job_of(&request, None)]);
        assert!(world.pass().await.is_empty(), "it runs, and is left alone");
        assert_eq!(world.result(&run).await, Value::Null);

        world.ends(&request, "Complete", &receipt_at(HEAD));
        let said = world.pass().await.join("\n");
        assert!(said.contains("ended \"passed\""), "{name}: {said}");
        assert_eq!(world.result(&run).await["status"], "passed");
        assert_eq!(world.outcome(&run).await, "ended");
        assert_eq!(world.calls().matches(" create ").count(), 1);

        // Its end is on the record now, whatever is written there next.
        world.writes_over(&run, "refused", &request).await;
        world
            .merge(
                &run,
                json!({ check_request::RESULT_KEY: {"job": "a later one"} }),
            )
            .await;
        assert!(world.pass().await.is_empty());
        assert_eq!(world.calls(), "", "nothing asked of the cluster");
        assert_eq!(world.result(&run).await["job"], "a later one");
    }
}

/// The control beside it: with no Created answer on the server's record, a
/// refusal or an end written by hand stops its request as it always did.
#[tokio::test(flavor = "multi_thread")]
async fn a_final_answer_with_no_created_one_behind_it_still_stops_the_request() {
    for name in ["refused", "ended"] {
        let world = World::new(&format!("display-only-{name}")).await;
        let run = world.run().await;
        let request = world.files(&run, 0).await;
        world.writes_over(&run, name, &request).await;
        world.ends(&request, "Complete", &receipt_at(HEAD));
        assert!(world.pass().await.is_empty(), "{name}");
        assert_eq!(world.calls(), "", "{name}: nothing asked of the cluster");
        assert!(!world.asked().iter().any(|call| call.starts_with("branch")));
        assert_eq!(world.result(&run).await, Value::Null, "{name}");
        assert_eq!(world.outcome(&run).await, name);
    }
}

/// A door that hangs, panics or fails, by turns.
struct Broken(Mutex<u32>, Kubectl);

#[async_trait]
impl Doors for Broken {
    async fn api(&self, _: Method, _: &str, _: Option<Value>) -> Result<Option<Value>> {
        let turn = {
            let mut turn = self.0.lock().unwrap();
            *turn += 1;
            *turn
        };
        match turn {
            1 => std::future::pending().await,
            2 => panic!("a pass that panics"),
            _ => bail!("the jobs API did not answer"),
        }
    }
    async fn source(&self, _: &str) -> Result<Option<Source>> {
        bail!("not exercised")
    }
    async fn host(&self, _: &check::Lane) -> Result<check_host::Settled> {
        bail!("not exercised")
    }
    fn cluster(&self) -> &Kubectl {
        &self.1
    }
}

/// Whatever a pass does, the line goes on, and says one trouble once.
#[tokio::test(start_paused = true)]
async fn a_pass_that_hangs_panics_or_fails_ends_nothing_but_itself() {
    let door = Broken(Mutex::new(0), Kubectl::default());
    let said = Mutex::new(Vec::new());
    tokio::select! {
        () = answer_requests(&door, |line| said.lock().unwrap().push(line.to_string())) => {}
        () = tokio::time::sleep(PASS_LIMIT + EVERY * 6) => {}
    }
    assert!(*door.0.lock().unwrap() > 5, "it goes on asking");
    let said = said.into_inner().unwrap();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[0].contains("ended after 240s"), "{said:?}");
    assert!(said[1].contains("panic"), "{said:?}");
    assert!(said[2].contains("did not answer"), "{said:?}");
}

/// The line is started beside the gate line and by nothing else: no verb
/// that moves a train calls it or waits for it.
#[test]
fn no_verb_waits_for_the_check_line() {
    let train = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/train");
    let mut named = Vec::new();
    for entry in fs::read_dir(&train).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "rs")
            && !path.ends_with("check_line.rs")
            && fs::read_to_string(&path).unwrap().contains("check_line")
        {
            named.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    named.sort();
    assert_eq!(named, ["gate_watch.rs", "mod.rs"]);
    let watch = fs::read_to_string(train.join("gate_watch.rs")).unwrap();
    assert!(watch.contains("    check_line::start_check_line();"));
}

/// The branch's own changes off real git, against the main it left, from a
/// forge that has moved on since the conductor last fetched; and nothing in
/// the conductor's clone moved to learn them.
#[tokio::test]
async fn the_branch_is_read_without_moving_a_ref_of_the_clone() {
    use crate::train::test_support::{clone_fixture, git_ok, rev};
    let (_guard, clone) = clone_fixture("check-line-source");
    let root = clone.parent().unwrap();
    git_ok(root, &["clone", "-q", "fork.git", "seat"]);
    let seat = root.join("seat");
    git_ok(&seat, &["config", "user.email", "t@example.com"]);
    git_ok(&seat, &["config", "user.name", "t"]);
    let commit = |path: &str| {
        let file = seat.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, path).unwrap();
        git_ok(&seat, &["add", "-A"]);
        git_ok(&seat, &["commit", "-qm", path]);
        rev(&seat, "HEAD")
    };
    commit("crates/core/boss-a/Cargo.toml");
    git_ok(&seat, &["checkout", "-qb", "feat/x"]);
    let head = commit("crates/core/boss-a/src/lib.rs");
    git_ok(&seat, &["checkout", "-q", "main"]);
    let main = commit("crates/core/boss-b/Cargo.toml");
    git_ok(&seat, &["push", "-q", "origin", "main", "feat/x"]);

    let path = clone.display().to_string();
    let refs = || {
        let args = ["-C", path.as_str(), "for-each-ref"];
        Command::new("git").args(args).output().unwrap().stdout
    };
    let before = refs();
    let source = read_source(&path, "fork", None, &main, "feat/x", &head)
        .await
        .unwrap();
    assert_eq!(source.changed, ["crates/core/boss-a/src/lib.rs"]);
    assert_eq!(check_request::crates_changed(&source), ["boss-a"]);
    assert_eq!(refs(), before);
    assert!(!clone.join(".git/FETCH_HEAD").exists());
    let gone = read_source(&path, "fork", None, &main, "feat/none", &head).await;
    assert!(
        gone.is_err(),
        "a branch that is not there is not an empty one"
    );
}

/// The synthetic token the stand-in forge asks for.
const TOKEN: &str = "synthetic-forge-credential";

/// One http answer, after which the connection is closed.
fn http(status: &str, header: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let mut answer = format!(
        "HTTP/1.1 {status}\r\n{header}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    answer.extend(body);
    answer
}

/// The file of `root` that `head` asks for, as git's plain-file http
/// protocol reads a repository.
fn served(root: &Path, head: &str) -> Vec<u8> {
    let path = head.split(['?', ' ']).nth(1).unwrap_or_default();
    match fs::read(root.join(path.trim_start_matches('/'))) {
        Ok(body) => http("200 OK", "Content-Type: text/plain\r\n", &body),
        Err(_) => http("404 Not Found", "", b""),
    }
}

/// A server at `ip` that sends what `answer` makes of each request's head,
/// and the heads it was sent. Its thread is left to the test process's end.
fn serves(
    ip: &str,
    answer: impl Fn(&str) -> Vec<u8> + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind((ip, 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let head: String = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .map(|line| line + "\n")
                .collect();
            seen.lock().unwrap().push(head.clone());
            let _ = (&stream).write_all(&answer(&head));
        }
    });
    (url, heads)
}

/// The conductor's clone, a branch `feat/x` at a head the clone has not
/// fetched, and the bare repository holding it under the returned root.
struct AtForge {
    _guard: crate::train::test_support::Scratch,
    root: PathBuf,
    clone: String,
    main: String,
    head: String,
}

impl AtForge {
    fn new(name: &str) -> Self {
        use crate::train::test_support::{clone_fixture, git_ok, rev};
        let (guard, clone) = clone_fixture(name);
        let root = clone.parent().unwrap().to_path_buf();
        git_ok(&root, &["clone", "-q", "fork.git", "seat"]);
        let seat = root.join("seat");
        git_ok(&seat, &["config", "user.email", "t@example.com"]);
        git_ok(&seat, &["config", "user.name", "t"]);
        let main = rev(&seat, "HEAD");
        git_ok(&seat, &["checkout", "-qb", "feat/x"]);
        fs::write(seat.join("new"), "new").unwrap();
        git_ok(&seat, &["add", "-A"]);
        git_ok(&seat, &["commit", "-qm", "new"]);
        git_ok(&seat, &["push", "-q", "origin", "feat/x"]);
        let head = rev(&seat, "HEAD");
        git_ok(&root.join("fork.git"), &["update-server-info"]);
        // Whatever this account or machine is given, its git is not: no
        // helper answers for the forge, and no proxy stands before it.
        git_ok(&clone, &["config", "credential.helper", ""]);
        git_ok(&clone, &["config", "http.proxy", ""]);
        Self {
            _guard: guard,
            root,
            clone: clone.display().to_string(),
            main,
            head,
        }
    }

    /// Read `feat/x` with the clone's `fork` at `url`, and give the error
    /// as a pass writes it down.
    async fn read(
        &self,
        url: &str,
        auth: Option<&ForgeAuth>,
    ) -> std::result::Result<Source, String> {
        let fork = format!("{url}/fork.git");
        crate::train::test_support::git_ok(
            Path::new(&self.clone),
            &["remote", "set-url", "fork", &fork],
        );
        read_source(&self.clone, "fork", auth, &self.main, "feat/x", &self.head)
            .await
            .map_err(|error| format!("{error:#}"))
    }
}

/// The credential [`crate::git_auth`] makes of `TOKEN` for the forge at `url`.
fn token_for(url: &str) -> ForgeAuth {
    let file = tempfile::NamedTempFile::new().unwrap();
    fs::write(file.path(), TOKEN).unwrap();
    crate::git_auth::forge_auth_from(file.path().to_str().unwrap(), url).unwrap()
}

/// The forge is not anonymously readable. Every request the lane was asked
/// for until 2026-12-27 waited on a git that carried no credential to it
/// (backlog 2d30ce32).
#[tokio::test]
async fn a_forge_that_asks_for_the_credential_is_read_with_it() {
    let at = AtForge::new("check-line-asked");
    let root = at.root.clone();
    let (url, _) = serves("127.0.0.1", move |head| {
        if head.contains(&format!("Authorization: token {TOKEN}\n")) {
            return served(&root, head);
        }
        let asks = "WWW-Authenticate: Basic realm=\"forge\"\r\n";
        http("401 Unauthorized", asks, b"")
    });

    // Without it, the reason says which it was and what git said.
    let why = at.read(&url, None).await.unwrap_err();
    assert!(
        why.starts_with("asked with no forge credential, for none is configured: git fetch: "),
        "{why}"
    );
    assert!(why.contains("could not read Username"), "{why}");
    assert!(why.chars().count() < WHY_MAX, "{why}");

    let source = at.read(&url, Some(&token_for(&url))).await.unwrap();
    assert_eq!(source.head, at.head);
    assert_eq!(source.changed, ["new"]);
    // Nothing of it is left in the clone's config.
    let config = fs::read_to_string(Path::new(&at.clone).join(".git/config")).unwrap();
    assert!(!config.contains(TOKEN));
}

/// A forge can send back what it was sent, at any length. The reason is
/// written on a run and in the journal, so it carries no credential, and it
/// ends with git's own last word.
#[tokio::test]
async fn a_refused_credential_is_in_no_reason() {
    let at = AtForge::new("check-line-refused");
    let (url, heads) = serves("127.0.0.1", |head| {
        let said = format!("{head}{}\nyou sent {head}", "x".repeat(4 * WHY_MAX));
        let text = "Content-Type: text/plain\r\n";
        http("403 Forbidden", text, said.as_bytes())
    });
    let why = at.read(&url, Some(&token_for(&url))).await.unwrap_err();
    assert!(heads.lock().unwrap().concat().contains(TOKEN));
    assert!(!why.contains(TOKEN), "{why}");
    assert!(
        why.starts_with("asked with the forge credential: git fetch: "),
        "{why}"
    );
    assert!(why.contains("[the forge credential]"), "{why}");
    assert!(why.ends_with("error: 403"), "{why}");
    assert!(why.chars().count() < WHY_MAX, "{why}");
}

/// The credential goes to the forge it is for and to no other server: not
/// to a remote that is another, and not to one the forge sends git on to.
#[tokio::test]
async fn the_credential_goes_to_no_other_server() {
    let at = AtForge::new("check-line-elsewhere");
    let root = at.root.clone();
    let (other, sent) = serves("127.0.0.2", move |head| served(&root, head));
    let there = other.clone();
    let (forge, asked) = serves("127.0.0.1", move |head| {
        let path = head.split(' ').nth(1).unwrap_or_default();
        http("302 Found", &format!("Location: {there}{path}\r\n"), b"")
    });
    let auth = token_for(&forge);
    // The control: that server does serve the branch, to a git with none.
    at.read(&other, Some(&auth)).await.unwrap();
    assert!(!sent.lock().unwrap().concat().contains(TOKEN));

    sent.lock().unwrap().clear();
    let read = at.read(&forge, Some(&auth)).await;
    assert!(asked.lock().unwrap().concat().contains(TOKEN));
    let sent = sent.lock().unwrap().concat();
    assert!(!sent.contains(TOKEN), "{sent}");
    assert_eq!(sent, "", "git followed a redirect");
    assert!(read.is_err());
}

/// A pre-flight asked for by the verb is created as one, on a branch that
/// changes no crate, and what the verb answers is that Job's own word for
/// it. A pass that is of tests, or that names no check, judges nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_pre_flight_is_created_and_answered_as_one() {
    for (named, passes) in [
        (Some("pre-flight"), true),
        (Some("tests"), false),
        (None, false),
    ] {
        let world = World::new(&format!("preflight-{named:?}")).await;
        let mut source = source_at(HEAD);
        source.changed = vec!["docs/a.md".into()];
        world.sourced(Ok(Some(source)));
        let run = world.run().await;
        let line = async {
            while world.metadata(&run).await.get(KEY).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let request = Request::read(&world.metadata(&run).await[KEY]).unwrap();
            world.pass().await;
            assert_eq!(world.outcome(&run).await, "created");
            let sent = fs::read_to_string(world.dir.join("sent.yaml")).unwrap();
            let sent: Value = yaml_serde::from_str(&sent).unwrap();
            let pod = &sent["spec"]["template"]["spec"];
            let told = |container: &Value, name: &str| {
                let env = container["env"].as_array().unwrap().iter();
                let mut all = env.filter(|entry| entry["name"] == name);
                let value = all.next().map(|entry| entry["value"].clone());
                assert!(all.next().is_none(), "{name} once");
                value
            };
            let (fetch, check) = (&pod["initContainers"][0], &pod["containers"][0]);
            for stage in [fetch, check] {
                assert_eq!(told(stage, "CHECK_KIND"), Some(json!("pre-flight")));
            }
            let level = told(check, "BOSS_EDIT_LEVEL_ANSWER").unwrap();
            let level: Value = serde_json::from_str(level.as_str().unwrap()).unwrap();
            assert_eq!(level, json!({"edit_level": "da'ta"}));
            let mut log = receipt_at(HEAD);
            if let Some(named) = named {
                let exit = "\"exit\":0";
                log = log.replacen(exit, &format!("\"check\":\"{named}\",{exit}"), 1);
            }
            world.ends(&request, "Complete", &log);
            world.pass().await;
        };
        let id = run.id.to_string().parse().unwrap();
        let asked = crate::check_ask::tests::ask_over(
            &world.http,
            &world.base,
            (SEAT, id),
            (BRANCH, HEAD, Check::PreFlight),
        );
        let (asked, ()) = tokio::join!(asked, line);
        let result = world.result(&run).await;
        if passes {
            assert_eq!(asked.unwrap(), result);
            assert_eq!(result["check"], "pre-flight");
            continue;
        }
        // The record itself says so, whichever `boss` reads it.
        assert!(asked.unwrap_err().is::<check::NotJudged>(), "{named:?}");
        assert_eq!(result["status"], "not-judged", "{result}");
        assert_eq!(result["check"], "pre-flight");
        let why = result["reason"].as_str().unwrap();
        assert!(why.contains("pre-flight") && why.contains("tests"), "{why}");
    }
}

/// The lint that judges a branch under the instance's edit level has no
/// token in the pod to read it with, so a pre-flight without it judges
/// nothing after its whole wait for the lane. One whose level was not read
/// is left for the next pass, with no create on record. Tests need none.
#[tokio::test(flavor = "multi_thread")]
async fn a_pre_flight_waits_for_the_edit_level_it_is_judged_under() {
    let world = World::new("preflight-level").await;
    let run = world.run().await;
    world.files_for(&run, 0, Check::PreFlight).await;
    for unread in [json!(null), json!({"error": "who are you"}), json!([])] {
        *world.level.lock().unwrap() = unread.clone();
        let said = world.pass().await.join("\n");
        assert!(said.contains("has no answer yet"), "{unread}: {said}");
        assert_eq!(world.creates(), 0, "{unread}");
        assert_eq!(world.metadata(&run).await.get(SENT), None, "{unread}");
    }
    *world.level.lock().unwrap() = json!({"edit_level": null});
    world.pass().await;
    assert_eq!(world.creates(), 1);
    assert_eq!(world.outcome(&run).await, "created");

    let world = World::new("tests-level").await;
    *world.level.lock().unwrap() = Value::Null;
    let run = world.run().await;
    world.files(&run, 0).await;
    world.pass().await;
    assert_eq!(world.outcome(&run).await, "created");
    let sent = fs::read_to_string(world.dir.join("sent.yaml")).unwrap();
    assert!(!sent.contains("name: BOSS_EDIT_LEVEL_ANSWER"));
}
