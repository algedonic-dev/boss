//! Every requirement of design 4943a537's D2, D4 and D5 is one refusal
//! here, each with the write or the probe proven not to have happened.

use super::*;
use crate::dispatch::wire_tests::{Log, serve};
use crate::identity::{Caller, Source};
use crate::printed_commands::named_flags;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const CAR: &str = "77fb2bb2-0000-4000-8000-00000000000c";
const PACKET: &str = "9df91203-0000-4000-8000-00000000000a";
const RUN: &str = "f679b08e-0000-4000-8000-00000000000b";
const ELSEWHERE: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER: &str = "11111111-0000-4000-8000-000000000001";

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    boss_testing::git_config_isolated(&mut cmd);
    let out = cmd
        .args(["-c", "user.name=t", "-c", "user.email=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository a probe can stand in, two commits long, and its head.
fn tree(name: &str) -> (PathBuf, String) {
    let dir = boss_testing::scratch_dir(name);
    git(&dir, &["init", "-q", "-b", "main"]);
    boss_testing::write_file(&dir.join("tracked"), "as committed\n");
    git(&dir, &["add", "tracked"]);
    git(&dir, &["commit", "-q", "-m", "before"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "converged"]);
    let head = git(&dir, &["rev-parse", "HEAD"]);
    (dir, head)
}

fn pod() -> String {
    let out = std::process::Command::new("hostname")
        .output()
        .expect("hostname runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The system of record every test starts from: a landed event-bound car,
/// built by one agent, and a qualification of it held by another, whose
/// worker stands at `commit`. Each test changes the one fact it is about.
fn world(commit: &str) -> Value {
    json!({
        "car": {
            "id": CAR, "kind": "ship-a-change", "status": "open", "priority": "urgent",
            "title": "The floor deck reports unavailable ops signals",
            "metadata": {
                "merged": "true", "merge_ref": &commit[..12], "built_by": "builder-login",
                "proof_event": "a browser over the served bytes",
            },
            "steps": [{ "id": "proven", "spec_slug": "proven", "title": "Proven in prod",
                        "status": "ready", "metadata": {}, "fields": [] }],
        },
        "packet": {
            "id": PACKET, "kind": KIND, "status": "open", "title": "Qualify",
            "subject": { "subject_kind": "custom", "id": CAR },
            "metadata": { "car": CAR, "built_by": "agent-builder", "merge_ref": &commit[..12],
                          "commit": commit },
            "steps": [{ "id": "q", "spec_slug": STEP, "status": "active",
                        "metadata": { "agent_run": RUN } }],
        },
        "run": {
            "id": RUN, "kind": "agent-run", "status": "open",
            "metadata": {
                "packet": PACKET, "step": STEP, "agent": "other-login", "profile": "reviewer",
                "worker_started": { "schema": 1, "run": RUN, "actor": "agent-other" },
                "worker_session": {
                    "schema": 1, "run": RUN, "session": "dev-build-0", "node": "w-1",
                    "source_head": commit, "native": { "pod": pod() },
                },
            },
            "steps": [{ "id": "b", "spec_slug": "building", "status": "active",
                        "assignee_id": "agent-other", "metadata": {} }],
        },
        "agents": { "total": 2, "data": [
            { "id": "agent-builder", "aliases": ["builder-login"] },
            { "id": "agent-other", "aliases": ["other-login"] },
        ]},
        "health": { "status": "ok", "capabilities": { "commit": commit } },
        "open": { "total": 0, "data": [] },
        "filed": { "id": PACKET, "admission": boss_jobs::open_subject::ADMITTED },
    })
}

/// The jobs API over that world; a fact set to null does not read.
async fn serving(world: Value) -> (String, Log) {
    let world = Arc::new(Mutex::new(world));
    serve(move |method, path, target, body| {
        let mut world = world.lock().unwrap();
        let said = |v: &Value| match v {
            Value::Null => ("404 Not Found", "no such thing".to_string()),
            v => ("200 OK", v.to_string()),
        };
        match (method, path) {
            ("GET", "/api/agents") => said(&world["agents"]),
            ("GET", HEALTH) => said(&world["health"]),
            ("GET", "/api/jobs") if target.contains(&format!("kind={KIND}")) => {
                said(&world["open"])
            }
            ("GET", "/api/jobs") => {
                let listed = world.get("listed").unwrap_or(&world["car"]).clone();
                (
                    "200 OK",
                    json!({ "data": [listed], "total": 1 }).to_string(),
                )
            }
            ("GET", p) if p.ends_with(CAR) => said(&world["car"]),
            ("GET", p) if p.ends_with(PACKET) => said(&world["packet"]),
            ("GET", p) if p.ends_with(RUN) => said(&world["run"]),
            ("POST", "/api/jobs") => {
                world["posted"] = body.clone();
                match &world["filed"] {
                    Value::Null => (
                        "409 Conflict",
                        json!({ "code": boss_jobs::open_subject::OCCUPIED, "open": [OTHER] })
                            .to_string(),
                    ),
                    filed => ("201 Created", filed.to_string()),
                }
            }
            // The conditional door, in the server's terms: `taken` is a row
            // that moved, and what it ends the dispatcher closes unless
            // `unclosed`.
            ("POST", p) if p.ends_with(&format!("{PACKET}/steps/q/complete-if")) => {
                match world.get("door").and_then(Value::as_str) {
                    Some("taken") => (
                        "409 Conflict",
                        json!({ "outcome": "precondition_failed", "step_id": "q" }).to_string(),
                    ),
                    Some("failed") => ("503 Service Unavailable", "dark".into()),
                    door => {
                        if door != Some("unclosed") {
                            world["packet"]["status"] = json!("closed");
                        }
                        ("200 OK", json!({ "outcome": "completed" }).to_string())
                    }
                }
            }
            ("PATCH", _) => ("200 OK", "{}".into()),
            _ => ("404 Not Found", "unrouted".into()),
        }
    })
    .await
}

fn writes(log: &Log) -> Vec<(String, String, Value)> {
    log.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, _, _)| method != "GET")
        .cloned()
        .collect()
}

fn caller(id: &str) -> Option<Caller> {
    Some(Caller {
        id: id.to_string(),
        source: Source::Env,
    })
}

async fn opening(
    world: Value,
    actor: &str,
    carries: impl Fn(&str, &str) -> Result<bool>,
) -> (Result<Opened>, Log) {
    let (base, log) = serving(world).await;
    let wire = Wire::at(base, caller(actor)).expect("a wire");
    (open(&wire, CAR, actor, "emp-owner", carries).await, log)
}

type Change = fn(&mut Value);

/// D2, requirement by requirement: refused, saying why, with NOTHING
/// written.
#[tokio::test]
async fn a_qualification_that_may_not_be_opened_files_nothing() {
    let cases: &[(&str, Change, &str)] = &[
        (
            "not merged",
            |w| w["car"]["metadata"]["merged"] = json!(null),
            "has not merged",
        ),
        (
            "no merge_ref",
            |w| w["car"]["metadata"]["merge_ref"] = json!(null),
            "merge_ref",
        ),
        (
            "closed",
            |w| w["car"]["status"] = json!("closed"),
            "not an open",
        ),
        (
            "another kind",
            |w| w["car"]["kind"] = json!("backlog-item"),
            "not an open",
        ),
        (
            "a registered probe",
            |w| w["car"]["metadata"]["proof_probe"] = json!("true"),
            "registered probe",
        ),
        (
            "no event",
            |w| w["car"]["metadata"]["proof_event"] = json!(" "),
            "no proof_event",
        ),
        (
            "proven pending",
            |w| w["car"]["steps"][0]["status"] = json!("pending"),
            "pending",
        ),
        (
            "proven held by the shed",
            |w| w["car"]["steps"][0]["status"] = json!("active"),
            "active",
        ),
        (
            "proven completed",
            |w| w["car"]["steps"][0]["status"] = json!("completed"),
            "already proven",
        ),
        (
            "the author",
            |w| w["car"]["metadata"]["built_by"] = json!("agent-other"),
            "an author does not",
        ),
        (
            "the author by alias",
            |w| w["car"]["metadata"]["built_by"] = json!("other-login"),
            "an author does not",
        ),
        (
            "no builder",
            |w| w["car"]["metadata"]["built_by"] = json!(null),
            "records no builder",
        ),
        (
            "a builder nobody registered",
            |w| w["car"]["metadata"]["built_by"] = json!("stranger"),
            "no single agents-registry row",
        ),
        (
            "a builder two rows name",
            |w| w["agents"]["data"][1]["aliases"] = json!(["builder-login"]),
            "agents",
        ),
        (
            "an unreadable registry",
            |w| w["agents"] = json!(null),
            "cannot be read",
        ),
        (
            "a short registry",
            |w| w["agents"]["total"] = json!(3),
            "cannot be read",
        ),
        (
            "a builder run that does not read",
            |w| {
                w["car"]["metadata"]["built_by"] = json!(null);
                w["car"]["metadata"]["agent_run"] = json!(OTHER);
            },
            "cannot be read",
        ),
        (
            "an unreadable served build",
            |w| w["health"] = json!(null),
            "served build",
        ),
        (
            "a served build that names no commit",
            |w| w["health"]["capabilities"] = json!({}),
            "no full commit",
        ),
        ("an unreadable car", |w| w["car"] = json!(null), "REFUSED"),
        (
            "unreadable open qualifications",
            |w| w["open"] = json!(null),
            "cannot be read",
        ),
        (
            "a short page of them",
            |w| w["open"]["total"] = json!(1),
            "read back whole",
        ),
        (
            "two of them",
            |w| {
                let p = w["packet"].clone();
                w["open"] = json!({ "total": 2, "data": [p.clone(), p] });
            },
            "two qualifications",
        ),
        (
            "one that names another builder",
            |w| {
                let mut p = w["packet"].clone();
                p["metadata"]["built_by"] = json!("agent-other");
                w["open"] = json!({ "total": 1, "data": [p] });
            },
            "end that packet first",
        ),
    ];
    for (name, change, needle) in cases {
        let mut w = world(ELSEWHERE);
        change(&mut w);
        let (answer, log) = opening(w, "other-login", |_, _| Ok(true)).await;
        let why = format!("{:#}", answer.expect_err(name));
        assert!(why.contains(needle), "{name}: {why}");
        assert!(why.contains("REFUSED"), "{name}: {why}");
        assert_eq!(writes(&log), vec![], "{name} wrote");
    }
    // The caller the registry does not name, and the two answers git gives
    // that are not a yes.
    let (answer, log) = opening(world(ELSEWHERE), "stranger", |_, _| Ok(true)).await;
    assert!(format!("{:#}", answer.unwrap_err()).contains("no single row"));
    assert_eq!(writes(&log), vec![]);
    for carries in [
        (|_: &str, _: &str| Ok(false)) as fn(&str, &str) -> Result<bool>,
        |_, _| bail!("no such object"),
    ] {
        let (answer, log) = opening(world(ELSEWHERE), "other-login", carries).await;
        assert!(format!("{:#}", answer.unwrap_err()).contains("REFUSED"));
        assert_eq!(writes(&log), vec![]);
    }
}

/// It files ONE packet, about the car, under the server's own fence,
/// naming the builder as the registry spells it and the served commit.
#[tokio::test]
async fn a_nonauthor_opens_the_one_qualification_of_the_car() {
    let asked = Mutex::new(Vec::new());
    let (answer, log) = opening(world(ELSEWHERE), "other-login", |merge, commit| {
        asked
            .lock()
            .unwrap()
            .push((merge.to_string(), commit.to_string()));
        Ok(true)
    })
    .await;
    let opened = answer.expect("it opens");
    assert!(opened.filed);
    assert_eq!(opened.id, PACKET);
    assert_eq!(
        asked.into_inner().unwrap(),
        vec![(ELSEWHERE[..12].to_string(), ELSEWHERE.to_string())]
    );
    let wrote = writes(&log);
    assert_eq!(wrote.len(), 1, "{wrote:?}");
    let (method, target, body) = &wrote[0];
    assert_eq!(method, "POST");
    assert!(target.contains("if_no_open_subject=true"), "{target}");
    assert_eq!(body["kind"], KIND);
    assert_eq!(body["subject"]["id"], CAR);
    assert_eq!(body["priority"], "urgent", "the car's own priority");
    assert_eq!(
        body["metadata"],
        json!({ "car": CAR, "built_by": "agent-builder", "merge_ref": ELSEWHERE[..12],
                "commit": ELSEWHERE })
    );

    // Another dispatch filed it first: the server's fence answers, and
    // this one opens nothing.
    let mut raced = world(ELSEWHERE);
    raced["filed"] = json!(null);
    let (answer, _) = opening(raced, "other-login", |_, _| Ok(true)).await;
    assert!(format!("{:#}", answer.unwrap_err()).contains("nothing was filed"));
}

/// Readers first (design 67f17da0 D3; review c60157e0 F3, 2026-12-09):
/// the qualification carries the car's priority as it is served, word
/// or number, onto its own create body. Read as a string, a car served
/// `800` filed its qualification at standard; a number between the
/// consts rides as that number, and only a car with no readable
/// priority files at standard, as it did.
#[tokio::test]
async fn a_qualification_carries_the_cars_served_priority_number() {
    for (served, filed) in [
        (json!("urgent"), json!("urgent")),
        (json!(800), json!("urgent")),
        (json!(900), json!("emergency")),
        (json!(650), json!(650)),
        (json!(null), json!("standard")),
    ] {
        let mut w = world(ELSEWHERE);
        w["car"]["priority"] = served.clone();
        let (answer, log) = opening(w, "other-login", |_, _| Ok(true)).await;
        assert!(answer.expect("it opens").filed, "{served}");
        let wrote = writes(&log);
        assert_eq!(wrote.len(), 1, "{served}: {wrote:?}");
        assert_eq!(wrote[0].2["priority"], filed, "{served}");
    }
}

const STALE: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// A world holding one open packet on the car, `qualify` at `status` and
/// naming `commit`; a packet filed beside it is OTHER.
fn standing(status: &str, commit: &str) -> Value {
    let mut w = world(ELSEWHERE);
    w["packet"]["steps"][0] = json!({ "id": "q", "spec_slug": STEP, "status": status,
                                      "assignee_id": null, "metadata": {} });
    w["packet"]["metadata"]["commit"] = json!(commit);
    w["open"] = json!({ "total": 1, "data": [w["packet"]] });
    w["filed"]["id"] = json!(OTHER);
    w
}

/// The one already open is taken up as it is, while its commit is served
/// or somebody holds it.
#[tokio::test]
async fn an_open_qualification_is_found_and_taken_up_unwritten() {
    for (status, commit) in [
        ("ready", ELSEWHERE),
        ("active", ELSEWHERE),
        ("active", STALE),
    ] {
        let (answer, log) = opening(standing(status, commit), "other-login", |_, _| Ok(true)).await;
        let opened = answer.expect("it is found");
        assert!(!opened.filed);
        assert_eq!(opened.id, PACKET);
        assert_eq!(writes(&log), vec![], "{status} at {commit}");
    }
}

/// N4 (backlog d5676e2d): a packet nobody holds, at a commit no longer
/// served, is never rewritten under a claim. It ENDS, on the status and
/// the holder it was read with, and the next one names the served commit.
#[tokio::test]
async fn a_stale_unheld_qualification_ends_and_the_next_names_the_served_commit() {
    let (answer, log) = opening(standing("ready", STALE), "other-login", |_, _| Ok(true)).await;
    let opened = answer.expect("the next is filed");
    assert!(opened.filed);
    assert_eq!(opened.id, OTHER);
    let wrote = writes(&log);
    assert_eq!(wrote.len(), 2, "{wrote:?}");
    let (method, target, body) = &wrote[0];
    assert_eq!(method, "POST");
    assert_eq!(*target, format!("/api/jobs/{PACKET}/steps/q/complete-if"));
    assert_eq!(
        body["expected"],
        json!({ "status": "ready", "assignee_id": null })
    );
    assert_eq!(body["evidence"]["outcome"], "not-yet");
    let says = body["evidence"]["findings"].as_str().expect("findings");
    assert!(says.contains(STALE) && says.contains(ELSEWHERE), "{says}");
    assert!(wrote[1].1.contains("if_no_open_subject=true"), "{wrote:?}");
    assert_eq!(wrote[1].2["metadata"]["commit"], ELSEWHERE);
}

/// The claim that lands between the read and the write keeps the packet
/// and the commit it was bound at; nothing else is filed or handed out.
#[tokio::test]
async fn a_claim_that_lands_first_keeps_its_packet_and_its_commit() {
    let mut w = standing("ready", STALE);
    w["door"] = json!("taken");
    let (answer, log) = opening(w, "other-login", |_, _| Ok(true)).await;
    let why = format!("{:#}", answer.expect_err("it was taken"));
    assert!(
        why.contains("REFUSED") && why.contains("was taken"),
        "{why}"
    );
    assert_eq!(writes(&log).len(), 1, "the refused ending alone");
}

/// What is left behind is said: an ending that failed, an ended packet
/// whose close is not recorded, and one that stood ended already.
#[tokio::test]
async fn an_ending_that_does_not_finish_says_what_stands() {
    let mut failed = standing("ready", STALE);
    failed["door"] = json!("failed");
    let (answer, log) = opening(failed, "other-login", |_, _| Ok(true)).await;
    let why = format!("{:#}", answer.expect_err("it failed"));
    assert!(why.contains(PACKET) && why.contains("503"), "{why}");
    assert_eq!(writes(&log).len(), 1);

    let mut unclosed = standing("ready", STALE);
    unclosed["door"] = json!("unclosed");
    let (answer, log) = opening(unclosed, "other-login", |_, _| Ok(true)).await;
    let why = format!("{:#}", answer.expect_err("it has not closed"));
    assert!(
        why.contains(PACKET) && why.contains("run the same command again"),
        "{why}"
    );
    assert_eq!(writes(&log).len(), 1, "nothing is filed over it");

    // The same command again, once it has closed: the next is filed.
    let mut ended = standing("completed", STALE);
    ended["packet"]["status"] = json!("closed");
    let (answer, log) = opening(ended, "other-login", |_, _| Ok(true)).await;
    assert_eq!(answer.expect("the next is filed").id, OTHER);
    assert_eq!(writes(&log).len(), 1);
}

/// One hand proof, as `boss prove` runs it, and whether its probe ran.
struct Proof {
    caller: Option<&'static str>,
    run: Option<&'static str>,
    forwards: bool,
    built_from: String,
    dry: bool,
    recheck: bool,
}

impl Proof {
    fn dry() -> Self {
        Self {
            caller: Some("other-login"),
            run: Some(RUN),
            forwards: true,
            built_from: "unknown".into(),
            dry: true,
            recheck: false,
        }
    }

    async fn run(&self, world: Value, cwd: &Path) -> (Result<()>, bool, Log) {
        let (base, log) = serving(world).await;
        // In the probe's own tree, which is this test's alone: untracked,
        // as a handed-in fixture is.
        let marker = cwd.join("launched");
        let _ = std::fs::remove_file(&marker);
        let door = Door {
            wire: Wire::at(base.clone(), self.caller.and_then(caller)).expect("a wire"),
            base,
            caller: self.caller.map(str::to_string),
            run: self.run.map(str::to_string),
            forwards: self.forwards,
            version: "0.1.0 built from here".into(),
            built_from: self.built_from.clone(),
            cwd: Some(cwd.to_path_buf()),
        };
        let text = |s: &str| (!self.recheck).then(|| s.to_string());
        let answer = crate::prove::run_at(
            &door,
            CAR,
            text(&format!("printf x > '{}'; echo HOLDS", marker.display())),
            text("HOLDS"),
            false,
            text("it holds"),
            None,
            self.recheck,
            false,
            self.dry,
            false,
            None,
            chrono::DateTime::from_timestamp(1_764_500_000, 0).expect("an instant"),
        )
        .await;
        let ran = marker.exists();
        let _ = std::fs::remove_file(&marker);
        (answer, ran, log)
    }
}

/// THE CONTROL the refusals below are read against: with every fact in
/// place the probe IS launched, and a dry run writes nothing.
#[tokio::test]
async fn a_nonauthors_qualification_run_launches_its_probe() {
    let (cwd, head) = tree("qualification-admits");
    let (answer, launched, log) = Proof::dry().run(world(&head), &cwd).await;
    answer.expect("every requirement is met");
    assert!(launched);
    assert_eq!(writes(&log), vec![]);

    // Q2's "or": this pod's own `boss` names the commit, and the jobs API
    // has moved on.
    let mut moved = world(&head);
    moved["health"]["capabilities"]["commit"] = json!(ELSEWHERE);
    let mut proof = Proof::dry();
    proof.built_from = head.clone();
    let (answer, launched, _) = proof.run(moved, &cwd).await;
    answer.expect("the pod's reading names the commit");
    assert!(launched);
}

/// D4, requirement by requirement: refused, saying why, with the probe
/// NOT launched and nothing written, dry run or not.
#[tokio::test]
async fn a_qualification_run_short_of_any_requirement_launches_nothing() {
    let (cwd, head) = tree("qualification-refuses");
    let earlier = git(&cwd, &["rev-parse", "HEAD~1"]);
    let orphan = git(&cwd, &["commit-tree", "HEAD^{tree}", "-m", "unmerged"]);
    let cases: &[(&str, Change, &str)] = &[
        (
            "another car's packet",
            |w| w["packet"]["metadata"]["car"] = json!(OTHER),
            "qualification of this car",
        ),
        (
            "a closed packet",
            |w| w["packet"]["status"] = json!("closed"),
            "qualification of this car",
        ),
        (
            "a packet with no commit",
            |w| w["packet"]["metadata"]["commit"] = json!("a45cb7a2e603"),
            "no full commit",
        ),
        (
            "a step another run holds",
            |w| w["packet"]["steps"][0]["metadata"]["agent_run"] = json!(OTHER),
            "does not hold",
        ),
        (
            "a step nobody holds",
            |w| w["packet"]["steps"][0]["status"] = json!("ready"),
            "does not hold",
        ),
        (
            "the author",
            |w| w["car"]["metadata"]["built_by"] = json!("agent-other"),
            "an author does not",
        ),
        (
            "the author by alias",
            |w| w["car"]["metadata"]["built_by"] = json!("other-login"),
            "an author does not",
        ),
        (
            "a run that executes as the author",
            |w| w["run"]["metadata"]["agent"] = json!("builder-login"),
            "no review",
        ),
        (
            "a run that names no agent",
            |w| w["run"]["metadata"]["agent"] = json!(null),
            "names no agent",
        ),
        (
            "no builder",
            |w| w["car"]["metadata"]["built_by"] = json!(null),
            "records no builder",
        ),
        (
            "a builder nobody registered",
            |w| w["car"]["metadata"]["built_by"] = json!("stranger"),
            "no single agents-registry row",
        ),
        (
            "an unreadable registry",
            |w| w["agents"] = json!(null),
            "cannot be read",
        ),
        (
            "a short registry",
            |w| w["agents"]["total"] = json!(3),
            "cannot be read",
        ),
        (
            "a car that does not read again",
            |w| {
                w["listed"] = w["car"].clone();
                w["car"] = json!(null);
            },
            "cannot be read again",
        ),
        (
            "a probe registered since",
            |w| {
                w["listed"] = w["car"].clone();
                w["car"]["metadata"]["proof_probe"] = json!("true");
            },
            "as it reads now",
        ),
        (
            "a car unlanded since",
            |w| {
                w["listed"] = w["car"].clone();
                w["car"]["metadata"]["merged"] = json!(null);
            },
            "as it reads now",
        ),
        (
            "a run that ended",
            |w| w["run"]["status"] = json!("closed"),
            "building step is not active",
        ),
        (
            "a building not taken",
            |w| w["run"]["steps"][0]["status"] = json!("ready"),
            "building step is not active",
        ),
        (
            "a building another holds",
            |w| w["run"]["steps"][0]["assignee_id"] = json!("agent-builder"),
            "building step is not active",
        ),
        (
            "no worker",
            |w| w["run"]["metadata"]["worker_session"] = json!(null),
            "records no worker",
        ),
        (
            "no receipt",
            |w| w["run"]["metadata"]["worker_started"] = json!(null),
            "no worker receipt",
        ),
        (
            "another run's receipt",
            |w| w["run"]["metadata"]["worker_started"]["run"] = json!(OTHER),
            "no worker receipt",
        ),
        (
            "another run's worker",
            |w| w["run"]["metadata"]["worker_session"]["run"] = json!(OTHER),
            "no worker receipt",
        ),
        (
            "a worker bound elsewhere",
            |w| w["run"]["metadata"]["worker_session"]["source_head"] = json!(ELSEWHERE),
            "not bound at",
        ),
        (
            "an unreadable served build",
            |w| w["health"] = json!(null),
            "served build",
        ),
        (
            "a served build that names no commit",
            |w| w["health"]["capabilities"] = json!({}),
            "no full commit",
        ),
        (
            "no installed reading of the commit",
            |w| w["health"]["capabilities"]["commit"] = json!(ELSEWHERE),
            "not yet",
        ),
        (
            "a merge the commit does not carry",
            |w| w["car"]["metadata"]["merge_ref"] = w["orphan"].clone(),
            "does not carry",
        ),
        (
            "a merge this tree does not hold",
            |w| w["car"]["metadata"]["merge_ref"] = json!("0123456789ab"),
            "git cannot say",
        ),
        (
            "a car with no merge_ref",
            |w| w["car"]["metadata"]["merge_ref"] = json!(null),
            "no readable merge_ref",
        ),
        (
            "a pod that is not the run's worker",
            |w| w["run"]["metadata"]["worker_session"]["native"]["pod"] = json!("another-pod"),
            "this run's worker is another-pod",
        ),
        (
            "a tree at another commit",
            |w| {
                let earlier = w["earlier"].clone();
                w["car"]["metadata"]["merge_ref"] = earlier.clone();
                w["packet"]["metadata"]["commit"] = earlier.clone();
                w["run"]["metadata"]["worker_session"]["source_head"] = earlier.clone();
                w["health"]["capabilities"]["commit"] = earlier;
            },
            "the packet qualifies",
        ),
    ];
    for dry in [true, false] {
        for (name, change, needle) in cases {
            let mut w = world(&head);
            w["earlier"] = json!(earlier);
            w["orphan"] = json!(orphan);
            change(&mut w);
            let mut proof = Proof::dry();
            proof.dry = dry;
            let (answer, launched, log) = proof.run(w, &cwd).await;
            let why = format!("{:#}", answer.expect_err(name));
            assert!(why.contains(needle), "{name}: {why}");
            assert!(why.contains("QUALIFICATION REFUSED"), "{name}: {why}");
            assert!(!launched, "{name}: the probe ran");
            assert_eq!(writes(&log), vec![], "{name} wrote");
        }
    }
    let refused = |proof: Proof, needle: &'static str| {
        let (w, cwd) = (world(&head), cwd.clone());
        async move {
            let (answer, launched, _) = proof.run(w, &cwd).await;
            let why = format!("{:#}", answer.expect_err(needle));
            assert!(why.contains(needle), "{why}");
            assert!(!launched, "{needle}: the probe ran");
        }
    };
    // No worker runs a probe here: it would read this host's own tree.
    let mut local = Proof::dry();
    local.forwards = false;
    refused(local, "no dev worker").await;
    let mut unnamed = Proof::dry();
    unnamed.caller = None;
    refused(unnamed, "names no actor").await;
    let mut stranger = Proof::dry();
    stranger.caller = Some("stranger");
    refused(stranger, "no single row").await;
    // A tracked file that is not the commit's; a handed-in one is.
    boss_testing::write_file(&cwd.join("handed-in"), "a fixture\n");
    let (answer, launched, _) = Proof::dry().run(world(&head), &cwd).await;
    answer.expect("an untracked fixture is not a changed tree");
    assert!(launched);
    boss_testing::write_file(&cwd.join("tracked"), "not as committed\n");
    refused(Proof::dry(), "tracked files changed").await;
}

/// D5: outside a qualification run the hand proof of an event-bound car
/// is refused to everyone, and the dry run, which records nothing, stays.
#[tokio::test]
async fn an_event_bound_cars_hand_proof_is_refused_outside_a_qualification_run() {
    let (cwd, head) = tree("qualification-d5");
    let ordinary: Change = |w| w["packet"]["kind"] = json!("backlog-item");
    let cases: &[(&str, Option<&'static str>, Change)] = &[
        ("no run", None, |_| {}),
        ("a run of other work", Some(RUN), ordinary),
        ("a run that does not read", Some(RUN), |w| {
            w["run"] = json!(null)
        }),
        ("a packet that does not read", Some(RUN), |w| {
            w["packet"] = json!(null)
        }),
        ("a name that is no run", Some("not-a-run"), |_| {}),
        ("a packet named as a run", Some(PACKET), |_| {}),
    ];
    for who in ["builder-login", "other-login"] {
        for (name, run, change) in cases {
            for dry in [true, false] {
                let mut w = world(&head);
                change(&mut w);
                let mut proof = Proof::dry();
                proof.run = *run;
                proof.caller = Some(who);
                proof.forwards = false;
                proof.dry = dry;
                let (answer, launched, log) = proof.run(w, &cwd).await;
                assert_eq!(writes(&log), vec![], "{name} as {who} wrote");
                assert_eq!(launched, dry, "{name} as {who}");
                if dry {
                    answer.expect("a dry run stays");
                } else {
                    let why = format!("{:#}", answer.expect_err(name));
                    assert!(why.contains("EVENT-BOUND"), "{name} as {who}: {why}");
                    assert!(
                        why.contains(&format!("boss dispatch {CAR} --qualify")),
                        "{why}"
                    );
                }
            }
        }
    }
}

/// EVERY OTHER CAR'S HAND PROOF IS THE DOOR IT WAS: a car with a
/// registered probe, or with no event, is asked nothing about its builder,
/// its run or its worker, and no read is added when no run is named.
#[tokio::test]
async fn a_car_outside_the_set_is_proven_by_hand_as_before() {
    let (cwd, head) = tree("qualification-others");
    let others: &[(&str, Change)] = &[
        ("a registered probe", |w| {
            w["car"]["metadata"]["proof_probe"] = json!("true")
        }),
        ("a probe and no event", |w| {
            w["car"]["metadata"]["proof_probe"] = json!("true");
            w["car"]["metadata"]["proof_event"] = json!(null);
        }),
        ("neither", |w| {
            w["car"]["metadata"]["proof_event"] = json!(null)
        }),
    ];
    for (name, change) in others {
        for run in [None, Some("not-a-run"), Some(OTHER)] {
            let mut w = world(&head);
            change(&mut w);
            let mut proof = Proof::dry();
            // The author, with no worker and no actor the registry knows.
            proof.caller = Some("builder-login");
            proof.run = run;
            proof.forwards = false;
            // Not dry: what is asked is whether the probe is launched.
            // This process signs as nobody, so the write after it refuses
            // itself before the socket; nothing here reads that.
            proof.dry = false;
            let (_, launched, log) = proof.run(w, &cwd).await;
            assert!(launched, "{name} with {run:?}");
            let calls = log.calls.lock().unwrap();
            let reads: Vec<_> = calls
                .iter()
                .filter(|(method, _, _)| method == "GET")
                .map(|(_, target, _)| target.split('?').next().unwrap_or_default())
                .collect();
            let mut want = vec!["/api/jobs"];
            let named = format!("/api/jobs/{OTHER}");
            if run == Some(OTHER) {
                want.push(&named);
            }
            assert_eq!(reads, want, "{name} with {run:?}");
        }
        // A run KNOWN to be a qualification records the proof of no such car.
        let mut w = world(&head);
        change(&mut w);
        let (answer, launched, _) = Proof::dry().run(w, &cwd).await;
        let why = format!("{:#}", answer.expect_err(name));
        assert!(why.contains("records the proof of neither"), "{why}");
        assert!(!launched);
    }
}

/// THE UNATTENDED DOOR ASKS NONE OF THIS (Q1: it does not change). Its
/// whole body, and the doors that register a probe and disprove a claim,
/// name nothing of this module; only the hand door does.
#[test]
fn only_the_hand_door_asks_for_a_qualification() {
    let prove = include_str!("../prove.rs");
    let body = |name: &str| {
        let start = prove
            .find(&format!("\npub(crate) async fn {name}("))
            .unwrap_or_else(|| panic!("prove.rs has no {name}"));
        let end = prove[start + 1..].find("\n}\n").expect("it ends");
        prove[start..start + 1 + end].to_string()
    };
    assert!(body("run_at").contains("qualification::admit("));
    for name in ["run_unattended", "record_probe"] {
        assert!(!body(name).contains("qualif"), "{name}");
    }
    assert!(!include_str!("../disprove.rs").contains("qualification::"));
}

/// `--recheck` of a qualification's proof runs nothing and says what it
/// needs; every other proof is re-run as it always was (prove.rs's own
/// tests), because it carries no such key to read.
#[tokio::test]
async fn a_qualifications_proof_is_not_rerun() {
    let (cwd, head) = tree("qualification-recheck");
    let mut w = world(&head);
    w["car"]["steps"][0]["status"] = json!("completed");
    w["car"]["steps"][0]["metadata"]["proof"] = json!(
        json!({ "probe": format!("printf x > '{}'; echo HOLDS", cwd.join("launched").display()),
                "expect": "HOLDS",
                PROOF_KEY: { "packet": PACKET, "run": RUN, "commit": head } })
        .to_string()
    );
    let mut proof = Proof::dry();
    proof.recheck = true;
    proof.run = None;
    let (answer, launched, log) = proof.run(w, &cwd).await;
    let why = format!("{:#}", answer.expect_err("it is not re-run"));
    assert!(why.contains("needs a new qualification"), "{why}");
    assert!(why.contains(RUN) && why.contains(&head), "{why}");
    assert!(!launched);
    assert_eq!(writes(&log), vec![]);
}

/// What the proof carries: the packet, the run, the registered agent, the
/// commit, the worker, and BOTH installed readings (Q2, the fold of
/// 4943a537: D4's own field list lacked the pod's).
#[tokio::test]
async fn the_record_names_the_run_the_commit_and_both_installed_readings() {
    let (cwd, head) = tree("qualification-record");
    let w = world(&head);
    let car = w["car"].clone();
    let (base, _) = serving(w).await;
    let door = Door {
        wire: Wire::at(base.clone(), caller("other-login")).expect("a wire"),
        base,
        caller: Some("other-login".into()),
        run: Some(RUN.into()),
        forwards: true,
        version: "0.1.0 built from here".into(),
        built_from: "unknown".into(),
        cwd: Some(cwd),
    };
    let candidate = admit(&door, &car, false)
        .await
        .expect("it is admitted")
        .expect("it is a qualification");
    let there = || Tree {
        head: head.clone(),
        pod: pod(),
        ..Default::default()
    };
    assert_eq!(
        candidate.stands_at(true, &there()).expect("it stands"),
        json!({
            "packet": PACKET,
            "run": RUN,
            "agent": "agent-other",
            "commit": head,
            "worker": { "session": "dev-build-0", "node": "w-1", "pod": pod() },
            "served_commit": head,
            "pod_boss": { "commit": "unknown", "version": "0.1.0 built from here" },
        })
    );
    // A read the worker did not answer is a refusal, whatever it read.
    let mut unread = there();
    unread.unreadable = vec!["git status exited Some(75)".into()];
    let why = format!("{:#}", candidate.stands_at(true, &unread).unwrap_err());
    assert!(why.contains("cannot be read"), "{why}");
}

/// The reviewer sections are written for a car under review, so a
/// qualification's START prints none of them (and reads nothing for them).
#[tokio::test]
async fn a_qualifications_start_says_nothing_written_for_a_review() {
    let packet = world(ELSEWHERE)["packet"].clone();
    let said = crate::brief::packet_evidence_sections(
        Some(&packet),
        "reviewer",
        true,
        |path| async move { panic!("read {path}") },
    )
    .await;
    assert_eq!(said, "");
}

#[test]
fn the_verb_takes_a_car_and_nothing_that_is_not_its_own() {
    use clap::Parser;
    let parse = |extra: &[&str]| {
        crate::Cli::try_parse_from(
            ["boss", "dispatch", CAR, "--qualify"]
                .iter()
                .chain(extra)
                .copied(),
        )
    };
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--model", "opus-5-5"]).is_ok());
    for refused in [
        &["--force"][..],
        &["--step", "proven"],
        &["--next"],
        &["--started"],
        &["--launch", "--launch-dir", "d"],
        &["--resume-recovery"],
    ] {
        assert!(parse(refused).is_err(), "{refused:?}");
    }
}

/// A text as its reader meets it: comment markers and a Rust string's
/// continuations are gone, wrapped lines are joined, and a `\n` the
/// string prints is the line's end.
fn unwrapped(source: &str) -> String {
    let lines: Vec<&str> = source
        .lines()
        .map(|line| {
            let line = line.trim();
            ["//!", "///", "//", "#"]
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
                .unwrap_or(line)
                .trim_end_matches('\\')
                .trim()
        })
        .collect();
    lines.join(" ").replace("\\n", "\n")
}

/// The `boss prove` and `boss dispatch` command lines `text` prints, with
/// each placeholder filled by one word. A verb named with nothing after it
/// is a mention, not a command line.
fn printed_commands(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for verb in ["boss prove", "boss dispatch"] {
        for (at, _) in text.match_indices(verb) {
            let after = &text[at + verb.len()..];
            if !after.trim_start().starts_with(['<', '{', '-']) || !after.starts_with(' ') {
                continue;
            }
            let quoted = text[..at].ends_with('`');
            let ends: &[char] = if quoted {
                &['`']
            } else {
                &['`', '\n', ')', '"']
            };
            let line = &text[at..];
            let mut line = line[..line.find(ends).unwrap_or(line.len())].to_string();
            for (open, close) in [('<', '>'), ('{', '}')] {
                while let Some((from, len)) = line
                    .find(open)
                    .and_then(|from| line[from..].find(close).map(|len| (from, len)))
                {
                    line.replace_range(from..=from + len, "x");
                }
            }
            found.push(line.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    found
}

/// EVERY COMMAND LINE THIS ROAD DOCUMENTS IS ONE THE VERB TAKES (review
/// c4517e3d, B1). The qualifier's only instructions, and the refusal
/// everyone else gets, said `--dry`; the flag is `--dry-run`, and the
/// tests above call the functions, so none of them met the parser. This
/// reads the texts themselves and hands each line to the real clap tree.
#[test]
fn every_command_line_the_qualification_documents_parses() {
    use clap::{CommandFactory, Parser};
    let parses = |line: &str| {
        let bare = line.replace('\'', "");
        crate::Cli::try_parse_from(bare.split_whitespace()).map(|_| ())
    };
    let root = boss_testing::repo_root();
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect(path);
    let row = read("infra/platform/workflows/car-qualification.toml");
    let source = read("crates/orchestrators/boss-cli/src/qualification.rs");
    let refusal = only_from_a_run("<car>", "an event");
    // The two other texts that send a reader here, as their doors print them.
    let car = json!({ "metadata": { "proof_event": "an event" } });
    let from_car = format!("{:#}", crate::prove::car_probe(&car).expect_err("no probe"));
    // Of a document that is mostly about something else, its own paragraphs.
    let about = |path: &str| {
        let text = read(path);
        let mine: Vec<&str> = text
            .split("\n\n")
            .filter(|p| p.contains("4943a537"))
            .collect();
        assert!(!mine.is_empty(), "{path} names the design nowhere");
        mine.join("\n\n")
    };
    let reviewer = about("infra/platform/documents/reviewer-rules.md");
    let coordinator = about("infra/platform/documents/coordinator-rules.md");
    let decisions = about("docs/architecture-decisions.md");
    let texts = [
        ("car-qualification.toml", unwrapped(&row)),
        ("qualification.rs", unwrapped(&source)),
        ("the refusal outside a run", refusal),
        ("the refusal of --from-car", from_car),
        ("reviewer-rules.md", unwrapped(&reviewer)),
        ("coordinator-rules.md", unwrapped(&coordinator)),
        ("architecture-decisions.md", unwrapped(&decisions)),
    ];

    let mut wrong = Vec::new();
    for (name, text) in &texts {
        for line in printed_commands(text) {
            if let Err(e) = parses(&line) {
                let said = e.to_string();
                let said = said.lines().next().unwrap_or_default();
                wrong.push(format!("{name}: {line}: {said}"));
            }
        }
    }
    // A flag named on its own ("the same command with --x") is held to the
    // two verbs' own declarations. The rest are other programs'.
    let others = ["lock", "detach", "version", "wait"];
    let cli = crate::Cli::command();
    let declared: Vec<&str> = ["prove", "dispatch"]
        .iter()
        .flat_map(|verb| {
            cli.find_subcommand(verb)
                .unwrap_or_else(|| panic!("boss {verb}"))
                .get_arguments()
                .filter_map(|arg| arg.get_long())
        })
        .chain(others)
        .collect();
    for (name, text) in &texts {
        for flag in named_flags(text) {
            if !declared.contains(&flag) {
                wrong.push(format!("{name}: --{flag} is declared by neither verb"));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());

    // Controls: each text is read for real, and the parser refuses the
    // spelling the review caught.
    let holds = |at: usize, want: &str| {
        let (name, text) = &texts[at];
        let lines = printed_commands(text);
        assert!(lines.iter().any(|l| l == want), "{name}: {want}: {lines:?}");
    };
    let rehearsal = "boss prove x --probe 'x' --expect 'x' --verified-file x --dry-run";
    let registration = "boss prove x --record-probe --probe 'x' --expect 'x' --verified-file x";
    holds(0, rehearsal);
    holds(0, registration);
    for at in [1, 2] {
        holds(at, registration);
    }
    for at in [0, 1, 2, 3, 5, 6] {
        holds(at, "boss dispatch x --qualify");
    }
    holds(3, "boss prove x --probe 'x' --expect 'x' --verified 'x'.");
    assert!(parses(&rehearsal.replace("--dry-run", "--dry")).is_err());
    for at in [0, 1, 2] {
        let (name, text) = &texts[at];
        assert!(named_flags(text).contains(&"dry-run"), "{name}");
    }
}
