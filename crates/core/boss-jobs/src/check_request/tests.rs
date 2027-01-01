use super::*;
use crate::{InMemoryJobs, JobsRepository};
use boss_core::actor::ActorId;
use boss_core::job::{Priority, Subject};
use boss_core::publisher::EventStamp;
use serde_json::json;

const SEAT: &str = "agent-codex";
const BRANCH: &str = "feat/x";
const HEAD: &str = "14be611b5b7f262e11b19a053c111fd20885add9";
const MOVED: &str = "90ef364069fe304d367a766b89728979f19e169d";

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

/// When every request below is filed, and when it is judged.
fn filed() -> DateTime<Utc> {
    at("2026-12-17T10:00:00Z")
}
fn now() -> DateTime<Utc> {
    at("2026-12-17T10:01:00Z")
}

fn request(run: &Job) -> Request {
    Request {
        schema: SCHEMA,
        id: Uuid::new_v4(),
        asked_by: SEAT.into(),
        run: run.id.to_string().parse().unwrap(),
        branch: BRANCH.into(),
        head: HEAD.into(),
        check: Check::Tests,
    }
}

fn pre_flight(run: &Job) -> Request {
    Request {
        check: Check::PreFlight,
        ..request(run)
    }
}

fn source() -> Source {
    let paths = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    Source {
        head: HEAD.into(),
        changed: paths(&["docs/a.md", "crates/core/boss-jobs/src/lib.rs"]),
        manifests: paths(&["crates/core/boss-jobs/Cargo.toml", "Cargo.toml"])
            .into_iter()
            .collect(),
    }
}

/// A run the seat is building.
fn building() -> (Job, Vec<Step>) {
    let mut run = Job::new(
        RUN_KIND,
        Subject::new("custom", "bosspipeline"),
        "run",
        "emp-david",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(),
    );
    run.status = JobStatus::Open;
    run.metadata = json!({"agent": SEAT});
    let mut step = Step::new(run.id, "task", "Building", 2).with_assignee(SEAT);
    step.spec_slug = Some(BUILDING_SLUG.into());
    step.status = StepStatus::Active;
    (run, vec![step])
}

/// `ask` filed by `actor` through the jobs store's own conditional door,
/// then read back the way the conductor will: the run as stored, and the
/// receipt looked up under the record's own words.
async fn filed_by(actor: &str, ask: impl FnOnce(&Job) -> Request) -> Asked {
    let (run, steps) = building();
    let store = InMemoryJobs::new();
    store.create_job(&run).await.unwrap();
    let request = ask(&run);
    let command = file(&request, &run.metadata).unwrap();
    let mut stamp = EventStamp::new("jobs", actor.parse::<ActorId>().unwrap());
    stamp.timestamp = filed();
    store
        .conditional_job_metadata_decision_at(&run.id, &command, None, &stamp)
        .await
        .unwrap();
    let receipt = store
        .conditional_job_metadata_receipt(&run.id, &request.asked_by, request.id)
        .await
        .unwrap();
    Asked {
        run: store.get_job(&run.id).await.unwrap().unwrap(),
        steps,
        receipt: Ok(receipt),
        answered: Ok(None),
        attempted: Ok(None),
        source: Ok(Some(source())),
    }
}

async fn asked() -> Asked {
    filed_by(SEAT, request).await
}

fn stored(asked: &Asked) -> Request {
    Request::read(&asked.run.metadata[KEY]).unwrap()
}

fn one(asked: Asked, jobs: Result<Vec<SeenJob>, String>) -> Verdict {
    plan(&[asked], &jobs, now()).remove(0).1
}

fn refused(verdict: Verdict) -> String {
    match verdict {
        Verdict::Write(Answer {
            outcome: CheckOutcome::Refused { why },
            ..
        }) => why,
        other => panic!("not refused: {other:?}"),
    }
}

fn waits(verdict: Verdict) -> String {
    match verdict {
        Verdict::Wait(why) => why,
        other => panic!("does not wait: {other:?}"),
    }
}

fn seen(request: &Request, live: bool) -> SeenJob {
    SeenJob {
        name: request.job_name(),
        uid: "uid-1".into(),
        live,
        run: request.run.to_string(),
        branch: request.branch.clone(),
    }
}

/// The plain case, end to end but for the cluster: the crates are the
/// branch's own, and the name is the request's.
#[tokio::test]
async fn a_seats_own_request_is_one_job_for_the_crates_its_branch_changed() {
    let asked = asked().await;
    let request = stored(&asked);
    assert_eq!(
        one(asked, Ok(vec![])),
        Verdict::Create {
            job: format!("check-lane-{}", request.id.simple()),
            request,
            crates: vec!["boss-jobs".into()],
        }
    );
}

#[test]
fn a_run_that_asks_nothing_is_left_alone() {
    for metadata in [json!({}), json!({ KEY: null })] {
        let (mut run, steps) = building();
        run.metadata = metadata;
        let silent = Asked {
            run,
            steps,
            receipt: Ok(None),
            answered: Err("not read".into()),
            attempted: Err("not read".into()),
            source: Err("not read".into()),
        };
        assert_eq!(one(silent, Err("not read".into())), Verdict::Nothing);
    }
}

/// THE RULE OF Q1: a seat chooses a branch, its head and its run. Anything
/// more is refused whole, with the reason on the record.
#[tokio::test]
async fn a_request_that_holds_anything_else_is_refused_not_trimmed() {
    for (field, value) in [
        ("job", json!({"kind": "Job"})),
        ("image", json!("alpine")),
        ("command", json!(["sh"])),
        ("env", json!({"A": "b"})),
        ("volumes", json!([{"name": "forge-token"}])),
        ("crates", json!(["boss-cli"])),
        ("node", json!("w-1")),
    ] {
        let mut asked = asked().await;
        asked.run.metadata[KEY][field] = value;
        let why = refused(one(asked, Ok(vec![])));
        assert!(why.contains("nothing else"), "{field}: {why}");
        assert!(why.contains(field), "{field}: {why}");
    }
}

#[tokio::test]
async fn a_request_is_whole_or_it_is_refused() {
    let (run, _) = building();
    let good = serde_json::to_value(request(&run)).unwrap();
    assert!(Request::read(&good).is_ok());
    for (field, value) in [
        ("schema", json!(2)),
        ("id", json!(Uuid::nil())),
        ("id", json!("x")),
        ("run", json!(Uuid::nil())),
        ("asked_by", json!(" ")),
        ("branch", json!("a b")),
        ("branch", json!("feat/x\"\n    image: alpine")),
        ("head", json!("14be611b")),
        ("head", json!(HEAD.to_uppercase())),
        ("head", json!("main")),
    ] {
        let mut bent = good.clone();
        bent[field] = value.clone();
        assert!(Request::read(&bent).is_err(), "{field} = {value}");
    }
    for field in good.as_object().unwrap().keys() {
        let mut short = good.clone();
        short.as_object_mut().unwrap().remove(field);
        assert!(Request::read(&short).is_err(), "without {field}");
    }
    for not_one in [json!("feat/x"), json!([]), json!({})] {
        assert!(Request::read(&not_one).is_err(), "{not_one}");
    }
}

/// The reason is written on a run, and the record it quotes is the
/// asker's, of any length.
#[tokio::test]
async fn a_refusal_is_bounded_whatever_it_quotes() {
    let mut asked = asked().await;
    asked.run.metadata[KEY]["x".repeat(20_000)] = json!(1);
    let why = refused(one(asked, Ok(vec![])));
    assert_eq!(why.chars().count(), WHY_MAX);
}

/// WHO ASKED IS THE SERVER'S WORD. The server receipts the write to the
/// actor it authenticated, so a record in another's name finds no receipt.
#[tokio::test]
async fn a_request_signed_by_another_actor_is_refused() {
    let in_anothers_name = filed_by("agent-claude-b", request).await;
    assert_eq!(
        in_anothers_name.receipt,
        Ok(None),
        "no receipt under {SEAT}"
    );
    let why = refused(one(in_anothers_name, Ok(vec![])));
    assert!(
        why.contains("no receipt of this request from agent-codex"),
        "{why}"
    );

    // Signed as itself, on a run another seat is working.
    let on_anothers_run = filed_by("agent-claude-b", |run| Request {
        asked_by: "agent-claude-b".into(),
        ..request(run)
    })
    .await;
    let why = refused(one(on_anothers_run, Ok(vec![])));
    assert!(why.contains("is worked by agent-codex"), "{why}");
}

/// A record written over through the plain merge door, or carried from
/// another run, is not what the receipt says was asked.
#[tokio::test]
async fn a_record_its_receipt_does_not_vouch_for_is_refused() {
    let mut rewritten = asked().await;
    rewritten.run.metadata[KEY]["branch"] = json!("feat/other");
    let why = refused(one(rewritten, Ok(vec![])));
    assert!(why.contains("another request"), "{why}");

    let mut unsigned = asked().await;
    unsigned.receipt = Ok(None);
    let why = refused(one(unsigned, Ok(vec![])));
    assert!(why.contains("no receipt"), "{why}");

    let mut carried = asked().await;
    let (elsewhere, steps) = building();
    carried.run = Job {
        metadata: carried.run.metadata,
        ..elsewhere
    };
    carried.steps = steps;
    let why = refused(one(carried, Ok(vec![])));
    assert!(why.contains("stands on"), "{why}");

    let mut receipts = asked().await;
    receipts.receipt = asked().await.receipt;
    let why = refused(one(receipts, Ok(vec![])));
    assert!(why.contains("another request"), "{why}");

    for bend in [
        (|receipt: &mut Receipt| receipt.job_id = JobId::new()) as fn(&mut Receipt),
        |receipt| receipt.actor = "agent-claude-b".into(),
        |receipt| receipt.command.idempotency_key = Uuid::new_v4(),
    ] {
        let mut bent = asked().await;
        bend(bent.receipt.as_mut().unwrap().as_mut().unwrap());
        let why = refused(one(bent, Ok(vec![])));
        assert!(why.contains("another request"), "{why}");
    }
}

#[tokio::test]
async fn only_an_open_run_being_worked_may_ask() {
    for (bend, says) in [
        (
            (|asked: &mut Asked| asked.run.status = JobStatus::Closed) as fn(&mut Asked),
            "is not open",
        ),
        (
            |asked| asked.run.kind = "backlog-item".into(),
            "not an agent run",
        ),
        (
            |asked| asked.steps[0].status = StepStatus::Ready,
            "not active",
        ),
        (
            |asked| asked.steps[0].status = StepStatus::Completed,
            "not active",
        ),
        (
            |asked| asked.steps[0].assignee_id = None,
            "worked by nobody",
        ),
        (
            |asked| asked.steps[0].spec_slug = Some("reported".into()),
            "not active",
        ),
        (|asked| asked.steps.clear(), "not active"),
    ] {
        let mut asked = asked().await;
        bend(&mut asked);
        let why = refused(one(asked, Ok(vec![])));
        assert!(why.contains(says), "{says}: {why}");
    }
}

#[tokio::test]
async fn a_check_is_of_the_exact_head_that_was_asked_for() {
    let mut moved = asked().await;
    moved.source = Ok(Some(Source {
        head: MOVED.into(),
        ..source()
    }));
    let why = refused(one(moved, Ok(vec![])));
    assert!(why.contains(MOVED) && why.contains(HEAD), "{why}");

    let mut gone = asked().await;
    gone.source = Ok(None);
    assert!(refused(one(gone, Ok(vec![]))).contains("no branch feat/x"));

    let mut prose = asked().await;
    prose.source = Ok(Some(Source {
        changed: vec!["docs/a.md".into(), "infra/gate.sh".into()],
        ..source()
    }));
    assert!(refused(one(prose, Ok(vec![]))).contains("changes no crate"));
}

/// Each read that failed creates nothing and refuses nothing: the request
/// stands, and the next pass asks again.
#[tokio::test]
async fn an_unreadable_answer_creates_nothing_and_refuses_nothing() {
    let dark = || "the API server did not answer".to_string();
    assert!(waits(one(asked().await, Err(dark()))).contains("did not answer"));

    let mut no_receipt = asked().await;
    no_receipt.receipt = Err(dark());
    assert!(waits(one(no_receipt, Ok(vec![]))).contains("receipt was not read"));

    let mut no_source = asked().await;
    no_source.source = Err(dark());
    assert!(waits(one(no_source, Ok(vec![]))).contains("was not read"));

    let mut unsure = asked().await;
    unsure.answered = Err(dark());
    assert!(waits(one(unsure, Ok(vec![]))).contains("was not read"));
    // A receipt of some other write is not "no answer" either.
    let mut other = asked().await;
    other.answered = other.receipt.clone();
    assert!(waits(one(other, Ok(vec![]))).contains("is of another write"));

    let mut garbled = asked().await;
    garbled.run.metadata[ANSWER_KEY] = json!("created");
    assert!(waits(one(garbled, Ok(vec![]))).contains("cannot be read"));

    // Even an old request: its Job may be there and unseen.
    let old = plan(&[asked().await], &Err(dark()), now() + TimeDelta::hours(20));
    waits(old.into_iter().next().unwrap().1);
}

/// ONE JOB PER REQUEST, across every way a pass can be repeated.
#[tokio::test]
async fn a_request_is_answered_once_however_often_it_is_read() {
    let asked = asked().await;
    let request = stored(&asked);
    let again = |run: &Job| Asked {
        run: run.clone(),
        steps: asked.steps.clone(),
        receipt: asked.receipt.clone(),
        answered: asked.answered.clone(),
        attempted: asked.attempted.clone(),
        source: asked.source.clone(),
    };
    // The create's answer was lost, or the conductor stopped before it
    // wrote one. The Job is found by name, running or ended.
    let created = answer(
        &asked.run.metadata[KEY],
        CheckOutcome::Created {
            job: request.job_name(),
        },
    );
    for live in [true, false] {
        assert_eq!(
            one(again(&asked.run), Ok(vec![seen(&request, live)])),
            Verdict::Write(created.clone())
        );
    }
    // And is the answer even when the run has ended since, or the branch
    // has moved, or the request is old.
    let mut later = again(&asked.run);
    later.run.status = JobStatus::Closed;
    later.source = Ok(None);
    let verdicts = plan(
        &[later],
        &Ok(vec![seen(&request, false)]),
        now() + TimeDelta::hours(20),
    );
    assert_eq!(verdicts[0].1, Verdict::Write(created.clone()));

    // Once written, nothing: not while the Job runs, nor after it is gone.
    let mut run = asked.run.clone();
    run.metadata[ANSWER_KEY] = serde_json::to_value(&created).unwrap();
    for jobs in [vec![seen(&request, true)], vec![]] {
        assert_eq!(one(again(&run), Ok(jobs)), Verdict::Nothing);
    }
}

/// The build ended with its request still waiting (a35c0906). Nobody broke a
/// rule, so it is not a refusal, and the reason it waited is said with it.
#[tokio::test]
async fn a_request_its_build_outran_is_overtaken_and_not_refused() {
    const WHY: &str = "the check lane is taken by check-lane-1 for feat/y";
    for noted in [true, false] {
        let mut asked = asked().await;
        if noted {
            let note = record_wait(&asked.run.metadata, now(), WHY).unwrap().patch;
            asked.run.metadata[WAIT_KEY] = note[WAIT_KEY].clone();
        } else {
            asked.run.metadata[WAIT_KEY] = json!({"request_sha256": "another's", "why": WHY});
        }
        ends_building(&mut asked, now());
        let Verdict::Write(said) = one(asked, Ok(vec![])) else {
            panic!("not answered");
        };
        let said = serde_json::to_value(said).unwrap();
        assert_eq!(said["outcome"], "overtaken", "{said}");
        let why = said["why"].as_str().unwrap();
        assert!(why.contains("2026-12-17T10:01:00"), "{why}");
        assert_eq!(why.contains(WHY), noted, "only its own wait: {why}");
    }
}

/// Only the asker's own build, ended after it asked, overtakes a request.
#[tokio::test]
async fn a_request_that_was_never_allowed_is_still_refused_when_the_build_is_over() {
    for (bend, says) in [
        (
            (|asked: &mut Asked| ends_building(asked, filed() - TimeDelta::seconds(1)))
                as fn(&mut Asked),
            "not active",
        ),
        (
            |asked| {
                ends_building(asked, now());
                asked.steps[0].assignee_id = Some("agent-claude".into());
            },
            "not active",
        ),
        (
            |asked| {
                ends_building(asked, now());
                asked.run.kind = "backlog-item".into();
            },
            "not an agent run",
        ),
        (
            |asked| {
                ends_building(asked, now());
                asked.steps[0].status = StepStatus::Skipped;
            },
            "not active",
        ),
    ] {
        let mut asked = asked().await;
        bend(&mut asked);
        let why = refused(one(asked, Ok(vec![])));
        assert!(why.contains(says), "{says}: {why}");
    }
}

fn ends_building(asked: &mut Asked, when: DateTime<Utc>) {
    asked.steps[0].status = StepStatus::Completed;
    asked.steps[0].completed_at = Some(when);
}

/// A refusal is written once, also for a record nobody can read, and the
/// run's next request is judged on its own.
#[tokio::test]
async fn a_refusal_is_final_for_its_request_and_for_no_other() {
    let mut asked = asked().await;
    let good = asked.run.metadata[KEY].clone();
    asked.run.metadata[KEY]["image"] = json!("alpine");
    let Verdict::Write(said) = one(
        Asked {
            run: asked.run.clone(),
            steps: asked.steps.clone(),
            receipt: asked.receipt.clone(),
            answered: asked.answered.clone(),
            attempted: asked.attempted.clone(),
            source: asked.source.clone(),
        },
        Ok(vec![]),
    ) else {
        panic!("not answered");
    };
    let said = serde_json::to_value(said).unwrap();
    assert_eq!(said["outcome"], "refused");
    asked.run.metadata[ANSWER_KEY] = said;
    let mut next = Asked {
        run: asked.run.clone(),
        steps: asked.steps.clone(),
        receipt: asked.receipt.clone(),
        answered: asked.answered.clone(),
        attempted: asked.attempted.clone(),
        source: asked.source.clone(),
    };
    assert_eq!(one(asked, Ok(vec![])), Verdict::Nothing);
    next.run.metadata[KEY] = good;
    assert!(matches!(one(next, Ok(vec![])), Verdict::Create { .. }));
}

/// The store as two programs use it: a seat files, and the answering
/// program writes, each through the conditional door and as itself.
struct Record {
    store: InMemoryJobs,
    run: JobId,
    steps: Vec<Step>,
}

const ANSWERS: &str = "automation:train-conductor";

impl Record {
    async fn open() -> Self {
        let (run, steps) = building();
        let store = InMemoryJobs::new();
        store.create_job(&run).await.unwrap();
        Self {
            store,
            run: run.id,
            steps,
        }
    }

    async fn metadata(&self) -> Value {
        self.store
            .get_job(&self.run)
            .await
            .unwrap()
            .unwrap()
            .metadata
    }

    async fn put(&self, actor: &str, command: &Command) -> Result<(), crate::port::JobsError> {
        let mut stamp = EventStamp::new("jobs", actor.parse::<ActorId>().unwrap());
        stamp.timestamp = filed();
        self.store
            .conditional_job_metadata_at(&self.run, command, None, &stamp)
            .await
            .map(|_| ())
    }

    /// Anyone who may update the run, through the plain merge door.
    async fn merge(&self, patch: Value) {
        let stamp = EventStamp::new("jobs", SEAT.parse::<ActorId>().unwrap());
        self.store
            .merge_job_metadata_at(&self.run, patch.as_object().unwrap(), None, &stamp)
            .await
            .unwrap();
    }

    async fn file_one(&self) -> Value {
        let run = self.store.get_job(&self.run).await.unwrap().unwrap();
        let command = file(&request(&run), &run.metadata).unwrap();
        self.put(SEAT, &command).await.unwrap();
        command.patch[KEY].clone()
    }

    /// Every read the pass makes, with the branch at `head`.
    async fn read(&self, head: &str) -> Asked {
        let run = self.store.get_job(&self.run).await.unwrap().unwrap();
        let stored = run.metadata[KEY].clone();
        let receipt = async |actor: &str, id: Uuid| {
            self.store
                .conditional_job_metadata_receipt(&self.run, actor, id)
                .await
                .map_err(|error| error.to_string())
        };
        Asked {
            receipt: receipt(SEAT, Request::read(&stored).unwrap().id).await,
            answered: receipt(ANSWERS, answer_id(&stored)).await,
            attempted: receipt(ANSWERS, attempt_id(&stored)).await,
            source: Ok(Some(Source {
                head: head.into(),
                ..source()
            })),
            steps: self.steps.clone(),
            run,
        }
    }

    /// Judge the request with the branch moved on, and write the refusal.
    async fn refuse_one(&self) {
        let Verdict::Write(said) = one(self.read(MOVED).await, Ok(vec![])) else {
            panic!("not refused");
        };
        let command = write(&said, &self.metadata().await).unwrap();
        self.put(ANSWERS, &command).await.unwrap();
    }
}

/// THE DEFECT OF ac55aba2: the refusal was final only while the run still
/// said so, and anyone who may update the run could take it off and have
/// the same signed request judged again, and created.
#[tokio::test]
async fn a_refusal_stays_final_when_its_answer_is_nulled_or_replaced() {
    let record = Record::open().await;
    let first = record.file_one().await;
    assert!(
        matches!(
            one(record.read(HEAD).await, Ok(vec![])),
            Verdict::Create { .. }
        ),
        "the control: unanswered, it would be created"
    );
    record.refuse_one().await;
    assert_eq!(one(record.read(HEAD).await, Ok(vec![])), Verdict::Nothing);

    record.merge(json!({ ANSWER_KEY: null })).await;
    assert!(record.metadata().await.get(ANSWER_KEY).is_none());
    assert_eq!(one(record.read(HEAD).await, Ok(vec![])), Verdict::Nothing);

    // Replaced by the next request's answer, then put back.
    record.file_one().await;
    record.refuse_one().await;
    record.merge(json!({ KEY: first })).await;
    let again = record.read(HEAD).await;
    assert!(
        again.receipt.as_ref().unwrap().is_some(),
        "still vouched for"
    );
    assert_eq!(one(again, Ok(vec![])), Verdict::Nothing);
}

/// Review 3a36bbc6 F2: what a request is owed is read off the server's
/// receipts, which the run's copy of its answer cannot take back.
#[tokio::test]
async fn the_receipts_say_what_a_request_is_owed_whatever_the_run_says() {
    let record = Record::open().await;
    let stored = record.file_one().await;
    let job = Request::read(&stored).unwrap().job_name();
    let created = answer(&stored, CheckOutcome::Created { job: job.clone() });
    let command = write(&created, &record.metadata().await).unwrap();
    record.put(ANSWERS, &command).await.unwrap();
    record.merge(json!({ ANSWER_KEY: null })).await;
    let run = record.store.get_job(&record.run).await.unwrap().unwrap();
    let kept_by = async |id: Uuid| {
        let receipt = record
            .store
            .conditional_job_metadata_receipt(&record.run, ANSWERS, id)
            .await
            .unwrap();
        receipt.and_then(|receipt| kept(&run, &receipt, id))
    };
    assert_eq!(kept_by(answer_id(&stored)).await, Some(created.clone()));
    assert_eq!(kept_by(ended_id(&stored)).await, None, "not ended yet");

    let results = Map::from_iter([(RESULT_KEY.to_string(), json!({"job": job}))]);
    let ended = end(&record.metadata().await, &job, results).unwrap();
    record.put(ANSWERS, &ended).await.unwrap();
    let said = kept_by(ended_id(&stored)).await.expect("its end is kept");
    assert_eq!(said.outcome, CheckOutcome::Ended { job: job.clone() });

    // A receipt is read only as the command it was looked up by, and as
    // an answer to the request that stands.
    let answered = record
        .store
        .conditional_job_metadata_receipt(&record.run, ANSWERS, answer_id(&stored))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept(&run, &answered, ended_id(&stored)), None);
    let mut other = run.clone();
    other.metadata[KEY] = record.file_one().await;
    assert_eq!(kept(&other, &answered, answer_id(&stored)), None);
    let mut elsewhere = answered.clone();
    elsewhere.command.patch[ANSWER_KEY] = serde_json::to_value(answer(
        &stored,
        CheckOutcome::Created {
            job: "check-lane-someone-elses".into(),
        },
    ))
    .unwrap();
    assert_eq!(kept(&run, &elsewhere, answer_id(&stored)), None);
    for (named, stands) in [(job.as_str(), true), ("check-lane-someone-elses", false)] {
        let unknown = CheckOutcome::Unknown {
            job: named.into(),
            why: "w".into(),
        };
        let unknown = answer(&stored, unknown);
        elsewhere.command.patch[ANSWER_KEY] = serde_json::to_value(&unknown).unwrap();
        let read = kept(&run, &elsewhere, answer_id(&stored));
        assert_eq!(read, stands.then_some(unknown));
    }
}

/// Review d196f135 F1: a create that is on record is never judged as one
/// to send. Its Job is the answer when it is there; when it is not, nothing
/// is said until the create has settled, and then only that its outcome is
/// unknown, however old the request is and whatever the run says.
#[tokio::test]
async fn a_create_on_record_is_looked_for_and_never_sent_again() {
    let record = Record::open().await;
    let stored = record.file_one().await;
    let request = Request::read(&stored).unwrap();
    let job = request.job_name();
    let command = attempt(&job, Uuid::new_v4(), &record.metadata().await).unwrap();
    record.put(ANSWERS, &command).await.unwrap();

    let judged = async |jobs: Vec<SeenJob>, now| {
        // Moved on, so that judging it afresh would refuse it.
        let asked = record.read(MOVED).await;
        plan(&[asked], &Ok(jobs), now).remove(0).1
    };
    let settled = filed() + CREATE_SETTLES;
    let created = answer(&stored, CheckOutcome::Created { job: job.clone() });
    for by_hand in [
        None,
        Some(json!("garbage")),
        Some(json!({"request_sha256": digest(&stored), "outcome": "refused", "why": "by hand"})),
    ] {
        record
            .merge(json!({ ANSWER_KEY: by_hand, ATTEMPT_KEY: null }))
            .await;
        assert_eq!(
            judged(vec![seen(&request, false)], settled).await,
            Verdict::Write(created.clone())
        );
        let soon = judged(vec![], settled - TimeDelta::seconds(1)).await;
        assert!(waits(soon).contains(&job));
        for late in [settled, filed() + TimeDelta::hours(20)] {
            let Verdict::Write(said) = judged(vec![], late).await else {
                panic!("not answered");
            };
            let CheckOutcome::Unknown { job: of, why } = &said.outcome else {
                panic!("not unknown: {said:?}");
            };
            assert_eq!(of, &job);
            assert!(why.contains("not sent again"), "{why}");
        }
    }

    // Unread, or of another write, it is not "never sent".
    for attempted in [Err("dark".into()), record.read(HEAD).await.receipt] {
        let mut unsure = record.read(HEAD).await;
        unsure.attempted = attempted;
        waits(one(unsure, Ok(vec![])));
    }
    // The control: the next request has no create on record.
    record.merge(json!({ ANSWER_KEY: null })).await;
    record.file_one().await;
    let next = one(record.read(HEAD).await, Ok(vec![]));
    assert!(matches!(next, Verdict::Create { .. }), "{next:?}");
}

/// One create per request: of two passes that try at once the server takes
/// one, and it takes none for a request that has its answer.
#[tokio::test]
async fn a_create_is_put_on_record_by_one_sender() {
    let record = Record::open().await;
    let stored = record.file_one().await;
    let on = record.metadata().await;
    let job = Request::read(&stored).unwrap().job_name();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let one = attempt(&job, first, &on).unwrap();
    record.put(ANSWERS, &one).await.unwrap();
    record
        .put(ANSWERS, &one)
        .await
        .expect("the same one, resent");
    let other = attempt(&job, second, &on).unwrap();
    assert_eq!(one.idempotency_key, other.idempotency_key);
    record.put(ANSWERS, &other).await.expect_err("another's");
    let again = attempt(&job, second, &record.metadata().await).unwrap();
    record
        .put(ANSWERS, &again)
        .await
        .expect_err("read since, too");

    let record = Record::open().await;
    record.file_one().await;
    let on = record.metadata().await;
    record.refuse_one().await;
    let late = attempt(&job, first, &on).unwrap();
    record
        .put(ANSWERS, &late)
        .await
        .expect_err("answered since");
}

/// One answer per request, and only to the request that stands.
#[tokio::test]
async fn an_answer_lands_once_and_on_its_own_request() {
    let record = Record::open().await;
    let stored = record.file_one().await;
    let on = record.metadata().await;
    let refusal = |why: &str| answer(&stored, CheckOutcome::Refused { why: why.into() });
    let first = write(&refusal("moved"), &on).unwrap();
    record.put(ANSWERS, &first).await.unwrap();
    record
        .put(ANSWERS, &first)
        .await
        .expect("sent again, it is the same write");
    record.merge(json!({ ANSWER_KEY: null })).await;
    let second = write(&refusal("other"), &record.metadata().await).unwrap();
    assert!(record.put(ANSWERS, &second).await.is_err());

    // Read before the seat asked for something else, written after.
    let next = record.file_one().await;
    let late = write(
        &answer(&next, CheckOutcome::Refused { why: "x".into() }),
        &record.metadata().await,
    )
    .unwrap();
    record.file_one().await;
    assert!(record.put(ANSWERS, &late).await.is_err());
    assert!(write(&refusal("moved"), &record.metadata().await).is_err());
}

/// The receipt read refuses an actor over its bound, so no receipt of such
/// a request can ever be read: it is refused, not waited on.
#[tokio::test]
async fn an_asker_too_long_for_the_receipt_read_is_refused() {
    let mut asked = asked().await;
    asked.receipt = Err("400: original receipt requires actor and command identity".into());
    asked.run.metadata[KEY]["asked_by"] = json!("a".repeat(ACTOR_MAX + 1));
    let why = refused(one(asked, Ok(vec![])));
    assert!(why.contains("who asks is 257 bytes"), "{why}");
    let mut edge = serde_json::to_value(request(&building().0)).unwrap();
    edge["asked_by"] = json!("a".repeat(ACTOR_MAX));
    assert!(Request::read(&edge).is_ok());
}

/// A name is the request's id, and a seat picks its id: it must not be
/// able to take another check's Job for its own.
#[tokio::test]
async fn a_job_of_another_run_or_branch_is_not_this_requests() {
    for bend in [
        (|job: &mut SeenJob| job.run = Uuid::new_v4().to_string()) as fn(&mut SeenJob),
        |job| job.branch = "feat/other".into(),
        |job| job.run = String::new(),
    ] {
        let asked = asked().await;
        let mut job = seen(&stored(&asked), true);
        bend(&mut job);
        assert!(refused(one(asked, Ok(vec![job]))).contains("not this request"));
    }
}

/// A request left unanswered is refused before the Job it might have had
/// could have expired unseen.
#[tokio::test]
async fn a_request_waits_six_hours_and_no_longer() {
    let judged_at = |asked, now| plan(&[asked], &Ok(vec![]), now).remove(0).1;
    let edge = filed() + GOOD_FOR;
    assert!(matches!(
        judged_at(asked().await, edge),
        Verdict::Create { .. }
    ));
    let why = refused(judged_at(asked().await, edge + TimeDelta::seconds(1)));
    assert!(why.contains("within 6 hours"), "{why}");
}

/// The lane seats one check, whoever asked for it: a live one, launched by
/// a builder or by a request, makes every other request wait; an ended one
/// does not; and one pass creates one Job, the oldest request's.
#[tokio::test]
async fn one_pass_creates_one_job_and_only_into_a_free_lane() {
    let other = |live| SeenJob {
        name: "check-lane-0123".into(),
        uid: "uid-2".into(),
        live,
        run: String::new(),
        branch: "feat/builders".into(),
    };
    let why = waits(one(asked().await, Ok(vec![other(false), other(true)])));
    assert!(
        why.contains("taken by check-lane-0123 for feat/builders"),
        "{why}"
    );
    assert!(matches!(
        one(asked().await, Ok(vec![other(false)])),
        Verdict::Create { .. }
    ));

    let mut younger = asked().await;
    let receipt = younger.receipt.as_mut().unwrap().as_mut().unwrap();
    receipt.applied_at = filed() + TimeDelta::seconds(1);
    let mut bad = asked().await;
    bad.source = Ok(None);
    let verdicts = plan(&[younger, bad, asked().await], &Ok(vec![]), now());
    assert!(waits(verdicts[0].1.clone()).contains("older request"));
    refused(verdicts[1].1.clone());
    assert!(matches!(verdicts[2].1, Verdict::Create { .. }));
}

/// Two requests filed at once on one run: the second is told, not lost.
#[tokio::test]
async fn a_second_request_does_not_write_over_one_it_did_not_see() {
    let (run, _) = building();
    let store = InMemoryJobs::new();
    store.create_job(&run).await.unwrap();
    let stamp = EventStamp::new("jobs", SEAT.parse::<ActorId>().unwrap());
    let put = async |command: &Command| {
        store
            .conditional_job_metadata_decision_at(&run.id, command, None, &stamp)
            .await
    };
    let (first, second) = (request(&run), request(&run));
    put(&file(&first, &run.metadata).unwrap()).await.unwrap();
    assert!(put(&file(&second, &run.metadata).unwrap()).await.is_err());
    let now = store.get_job(&run.id).await.unwrap().unwrap().metadata;
    assert_eq!(Request::read(&now[KEY]).unwrap(), first);
    // Having read the first, it may replace it.
    put(&file(&second, &now).unwrap()).await.unwrap();

    let unsound = Request {
        branch: "a b".into(),
        ..first
    };
    assert!(file(&unsound, &now).is_err(), "nothing unsound is filed");
}

#[test]
fn the_crates_are_the_ones_the_diff_changed_and_the_head_still_has() {
    let of = |changed: &[&str], manifests: &[&str]| {
        crates_changed(&Source {
            head: HEAD.into(),
            changed: changed.iter().map(|s| s.to_string()).collect(),
            manifests: manifests.iter().map(|s| s.to_string()).collect(),
        })
    };
    let manifests = [
        "crates/core/boss-jobs/Cargo.toml",
        "crates/core/boss-expr/Cargo.toml",
        "crates/core/boss-expr/fuzz/Cargo.toml",
        "crates/core/-p/Cargo.toml",
        "crates/core/a b/Cargo.toml",
    ];
    assert_eq!(
        of(
            &[
                "crates/core/boss-jobs/src/b.rs",
                "crates/core/boss-jobs/src/a.rs",
                "crates/core/boss-expr/fuzz/x.rs",
                "crates/modules/boss-deleted/src/lib.rs",
                "crates/README.md",
                "crates/core/README.md",
                "apps/web/crates/core/boss-jobs/x.ts",
                "crates/core/-p/x.rs",
                "crates/core/a b/x.rs",
            ],
            &manifests
        ),
        ["boss-expr", "boss-jobs"]
    );
    assert!(of(&[], &manifests).is_empty());
}

/// The request as a conductor built before the choice reads it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "an older reader's whole shape; the test compares two of its fields"
)]
struct BeforeTheChoice {
    schema: u32,
    id: Uuid,
    asked_by: String,
    run: Uuid,
    branch: String,
    head: String,
}

/// Verb and conductor are not rolled in one act. A request for tests is the
/// record it always was, so the older conductor still answers it. One for a
/// pre-flight it refuses whole, and never answers with tests.
#[test]
fn an_older_conductor_reads_a_request_for_tests_and_refuses_the_other() {
    let (run, _) = building();
    let tests = serde_json::to_value(request(&run)).unwrap();
    let older: BeforeTheChoice = serde_json::from_value(tests.clone()).unwrap();
    assert_eq!((&*older.branch, &*older.head), (BRANCH, HEAD));
    assert_eq!(tests.get("check"), None, "{tests}");
    assert_eq!(Request::read(&tests).unwrap().check, Check::Tests);

    let other = serde_json::to_value(pre_flight(&run)).unwrap();
    assert_eq!(other["check"], "pre-flight");
    assert_eq!(Request::read(&other).unwrap().check, Check::PreFlight);
    let why = serde_json::from_value::<BeforeTheChoice>(other.clone()).unwrap_err();
    assert!(why.to_string().contains("unknown field `check`"), "{why}");

    for unknown in [json!("clippy"), json!(null), json!(["tests"])] {
        let mut bent = other.clone();
        bent["check"] = unknown.clone();
        assert!(Request::read(&bent).is_err(), "check = {unknown}");
    }
}

/// A branch that changes no crate has nothing to test and still has a
/// pre-flight. What else a request is held to is the same for both.
#[tokio::test]
async fn a_branch_that_changes_no_crate_is_refused_for_tests_only() {
    let docs = |asked: &mut Asked| {
        let source = asked.source.as_mut().unwrap().as_mut().unwrap();
        source.changed = vec!["docs/a.md".into()];
    };
    let mut tests = asked().await;
    docs(&mut tests);
    let why = refused(one(tests, Ok(vec![])));
    assert!(why.contains("changes no crate"), "{why}");

    let mut other = filed_by(SEAT, pre_flight).await;
    docs(&mut other);
    let request = stored(&other);
    let made = |request: Request| Verdict::Create {
        job: request.job_name(),
        request,
        crates: vec![],
    };
    assert_eq!(one(other, Ok(vec![])), made(request));
    // It names none on a branch that changes some either: gate.sh reads
    // its scope off the tree.
    let with_crates = filed_by(SEAT, pre_flight).await;
    let request = stored(&with_crates);
    assert_eq!(one(with_crates, Ok(vec![])), made(request));

    let mut moved = filed_by(SEAT, pre_flight).await;
    docs(&mut moved);
    moved.source.as_mut().unwrap().as_mut().unwrap().head = MOVED.into();
    let why = refused(one(moved, Ok(vec![])));
    assert!(why.contains(MOVED) && why.contains(HEAD), "{why}");
}

/// A result that names no check is of tests, which is all a lane built
/// before the choice ran. One that names something else is of neither.
#[test]
fn a_result_is_of_the_check_it_names_and_of_tests_when_it_names_none() {
    for (result, of) in [
        (json!({"status": "passed"}), Some(Check::Tests)),
        (json!({"check": "tests"}), Some(Check::Tests)),
        (json!({"check": "pre-flight"}), Some(Check::PreFlight)),
        (json!({"check": "pre_flight"}), None),
        (json!({"check": null}), None),
        (json!({"check": ["pre-flight"]}), None),
        (json!(null), Some(Check::Tests)),
    ] {
        assert_eq!(Check::of(&result), of, "{result}");
    }
    for check in [Check::Tests, Check::PreFlight] {
        assert_eq!(serde_json::to_value(check).unwrap(), check.name());
        assert_eq!(Check::of(&json!({"check": check})), Some(check));
    }
}
