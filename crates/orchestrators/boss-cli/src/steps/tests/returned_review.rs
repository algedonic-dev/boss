//! A decided review handed back with no run on its step stays decided
//! (backlog 6d28de49). The car, the verdict and the two releases are
//! 360f2842's own, 2026-12-10 and 11.

use super::*;
use boss_jobs::car_release::reviewer_of_record;

const CAR: &str = "360f2842-67e2-485a-8f4c-3cd5f05b78ec";
const REVIEW: &str = "354cce5e-f76a-415d-a60d-726e46a6000d";
const JUDGE: &str = "8f590dfb-ac42-423d-b7d7-30bd6f9c8ebb";
const HEAD: &str = "5067cf00ce5b43d737f28e9e7f113ccccf9fd97f";
const REPAIRED: &str = "6200c9d629864fb59cb338612edd9728c5c3f9de";

/// The held car, its review step claimed on the run that judged it.
fn judged_car() -> Value {
    json!({
        "id": CAR, "kind": "ship-a-change", "status": "open", "title": "a held car",
        "workflow_version": 7,
        "metadata": { "branch": "feat/a-review-run-keeps-one-w1-slot-from-builders",
                      "backlog_item": HELD_JOB, "agent_run": HELD_RUN },
        "steps": [{
            "id": REVIEW, "spec_slug": "review", "title": boss_jobs::car::REVIEW,
            "kind": "task", "status": "active", "assignee_id": "agent-claude-b",
            "metadata": { "hold": "waits for its adversarial review", "hold_sha": HEAD,
                          boss_jobs::agent_runs::EDGE_KEY: JUDGE },
        }],
    })
}

fn changes_run(car: &Value) -> Value {
    json!({
        "id": JUDGE, "kind": "agent-run", "status": "closed",
        "metadata": {
            "agent": "agent-claude-b", "packet": CAR, "step": boss_jobs::car::REVIEW_SLUG,
            "review": crate::review_verdict::review_record(
                car, HEAD, "changes", "B1: the slot is never given back", "t"),
        },
        "steps": [],
    })
}

/// The step as the merge door and the status write leave it.
fn released(mut car: Value, by: &str, at: &str) -> Value {
    let patch = release_patch(&car["steps"][0], "handed back", Some(by), at);
    let step = &mut car["steps"][0];
    for (key, value) in patch.as_object().unwrap() {
        step["metadata"][key] = value.clone();
    }
    step["status"] = json!("ready");
    step["assignee_id"] = Value::Null;
    car
}

fn freed_car() -> Value {
    released(judged_car(), "claude@algedonic.dev", "2026-12-10T15:57:23Z")
}

/// Freed, nominated, returned unclaimed, twice: each later release names
/// no run of its own, and the judging run is still the reviewer of
/// record, so the review is still decided at the head it read.
#[test]
fn a_nomination_returned_unclaimed_keeps_the_verdict_that_stands() {
    let mut car = freed_car();
    let run = changes_run(&car);
    for at in ["2026-12-11T08:06:20Z", "2026-12-11T22:19:00Z"] {
        car["steps"][0]["assignee_id"] = json!("agent-codex");
        car = released(car, "agent-codex", at);
        let record = &car["steps"][0]["metadata"][RELEASED_KEY];
        assert_eq!(
            record["at"],
            json!(at),
            "the record is the newest release's"
        );
        assert_eq!(record["from"], json!("agent-codex"), "{record}");
        assert_eq!(reviewer_of_record(&car), Some(JUDGE), "{record}");
        assert_eq!(
            crate::dispatch::review_already_decided(&car, &run).map(|d| d.verdict),
            Some("changes".to_string())
        );
    }
    // A repair moved the head: the same run is still the last reviewer,
    // and its verdict decides nothing at the head it never read.
    car["steps"][0]["metadata"]["hold_sha"] = json!(REPAIRED);
    assert_eq!(reviewer_of_record(&car), Some(JUDGE));
    assert_eq!(crate::dispatch::review_already_decided(&car, &run), None);
    assert!(!boss_jobs::car_release::decided_at(&car, &run, REPAIRED));
}

/// A run that claimed the step since is the one a release records: the
/// earlier run is carried only when the step names none.
#[test]
fn a_release_names_the_run_the_step_names_before_the_one_it_carried() {
    let mut car = freed_car();
    car["steps"][0]["metadata"][boss_jobs::agent_runs::EDGE_KEY] = json!(HELD_RUN);
    let car = released(car, "agent-codex", "2026-12-11T08:06:20Z");
    assert_eq!(reviewer_of_record(&car), Some(HELD_RUN));
}

/// `boss step nominate` was the hand that put 360f2842's decided review
/// in Codex's queue, twice. At the head the verdict read it is refused
/// before any write, saying what is owed; at a repaired head it goes.
#[tokio::test]
async fn a_decided_review_is_not_nominated_until_its_head_moves() {
    let car = freed_car();
    let s = stub(vec![car.clone(), changes_run(&car)]).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    let err = nominate_step(&wire, CAR, "review", "agent-codex", "take the held review")
        .await
        .expect_err("the review is decided at this head");
    let said = format!("{err:#}");
    for want in ["already decided", "8f590dfb", "CHANGES", "B1: the slot"] {
        assert!(said.contains(want), "{want}: {said}");
    }
    assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");

    let mut repaired = car.clone();
    repaired["steps"][0]["metadata"]["hold_sha"] = json!(REPAIRED);
    let s = stub(vec![repaired, changes_run(&car)]).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    nominate_step(&wire, CAR, "review", "agent-codex", "take the held review")
        .await
        .expect("a moved head is a fresh review");
    assert_eq!(
        s.packets.lock().unwrap()[0]["steps"][0]["assignee_id"],
        json!("agent-codex")
    );
}

/// An unread judge does not stop a nomination: the dispatch door judges
/// the same verdict again before anything is claimed.
#[tokio::test]
async fn an_unread_reviewer_run_does_not_stop_a_nomination() {
    let s = stub(vec![freed_car()]).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    nominate_step(&wire, CAR, "review", "agent-codex", "take the held review")
        .await
        .expect("nominated");
}

/// The step release `boss step release` sends over a standing verdict is
/// the one the server refuses, and `--detach-verdict` is the one it takes
/// (backlog d13c6642): the body this verb sent, judged by the server's rule.
#[tokio::test]
async fn a_step_release_detaches_a_verdict_only_when_it_names_the_run() {
    use boss_jobs::detached_verdict::{KEY, REFUSED, judge};
    for (named_run, stands) in [(None, true), (Some(JUDGE), false), (Some(HELD_RUN), true)] {
        let car = judged_car();
        let run = changes_run(&car);
        let s = stub(vec![car.clone(), run.clone()]).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        release_step(&wire, CAR, "review", "handed back", named_run)
            .await
            .expect("the stub judges nothing");
        let sent = s.puts.lock().unwrap()[0].1.clone();
        let judged = judge(
            &car,
            Some(&run),
            sent.as_object().unwrap(),
            "emp-david",
            "t",
        );
        match stands {
            true => assert!(judged.unwrap_err().starts_with(REFUSED)),
            false => assert_eq!(judged.unwrap().unwrap()["run"], json!(JUDGE)),
        }
        assert_eq!(sent.get(KEY).is_some(), named_run.is_some());
    }
    let s = stub(vec![held_packet(claimed("active", Some(HELD_RUN)))]).await;
    let wire = Wire::at(s.base.clone(), named()).unwrap();
    let err = release_step(&wire, "bd93d2be", "build", "a reason", Some(HELD_RUN))
        .await
        .expect_err("only a car's review carries a verdict");
    assert!(err.to_string().contains("--detach-verdict"), "{err}");
    assert!(s.puts.lock().unwrap().is_empty(), "nothing was written");
}

/// The merge landed, the detachment with it, and the status write was
/// refused (review b10a6b8c F3): the error names what landed, what is left
/// and how to finish it, never only the PUT's failure.
#[tokio::test]
async fn a_release_whose_status_write_fails_names_what_landed() {
    let protocol = json!({"kind": "ship-a-change", "version": 7, "status": "active",
        "steps": [{"title": "review"}], "release_actor_rows": [], "refuse_step_put": true});
    for detach in [Some(JUDGE), None] {
        let car = judged_car();
        let s = stub_with_protocol(vec![car.clone(), changes_run(&car)], protocol.clone()).await;
        let wire = Wire::at(s.base.clone(), named()).unwrap();
        let err = release_step(&wire, CAR, "review", "handed back", detach)
            .await
            .expect_err("the status write is refused");
        let err = format!("{err:#}");
        let mut said = vec![
            "landed".to_string(),
            "`released`".into(),
            "agent_run".into(),
            "did not".into(),
            "503".into(),
            "still read active".into(),
            "agent-claude-b".into(),
            "again".into(),
        ];
        if let Some(run) = detach {
            said.push(format!("detached the verdict of review run {run}"));
        }
        for said in said {
            assert!(err.contains(&said), "{detach:?} {said}: {err}");
        }
        if detach.is_none() {
            assert!(!err.contains("detached"), "{err}");
        }
    }
}
