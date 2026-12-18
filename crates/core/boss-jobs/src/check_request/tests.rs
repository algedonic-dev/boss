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
        source: asked.source.clone(),
    };
    assert_eq!(one(asked, Ok(vec![])), Verdict::Nothing);
    next.run.metadata[KEY] = good;
    assert!(matches!(one(next, Ok(vec![])), Verdict::Create { .. }));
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
