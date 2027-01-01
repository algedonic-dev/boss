//! The step merge door refuses a step release that would take a standing
//! review verdict off a held car, and the held row says what one took off
//! (backlog d13c6642). The live cars were b09cabc8, 4ca585bc and e854359c:
//! emp-david released the STEP meaning to release the CAR, three times.
use super::*;
use boss_jobs::{detached_verdict, step_release};

/// What `boss step release` and the page's control both send.
fn step_release(run: Uuid, by: &str) -> Value {
    json!({"agent_run": null, step_release::KEY: {
        "why": "Ready", "by": by, "at": "2026-12-17T16:20:25Z",
        step_release::FROM_RUN: run.to_string(), step_release::FROM: "agent-reviewer"}})
}

async fn refused(app: &Router, jobs: &InMemoryJobs, who: &str, car: Uuid, body: Value) -> String {
    let (before, events) = (review_md(jobs, car).await, jobs.recorded_events().len());
    let (status, text) = metadata_patch(app, jobs, who, car, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{who} {body}: {text}");
    assert_eq!(review_md(jobs, car).await, before, "{body}");
    assert_eq!(jobs.recorded_events().len(), events, "{body}");
    text
}

async fn lands(app: &Router, jobs: &InMemoryJobs, who: &str, car: Uuid, body: Value) -> Value {
    let (status, text) = metadata_patch(app, jobs, who, car, body.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{who} {body}: {text}");
    review_md(jobs, car).await
}

async fn row(app: &Router, car: Uuid) -> Value {
    let asked = Request::builder()
        .uri("/api/yard/status")
        .header("x-boss-user", caller("emp-david"))
        .body(Body::empty())
        .unwrap();
    let body = app.clone().oneshot(asked).await.unwrap().into_body();
    let body: Value = serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap();
    let held = body["held_cars"].as_array().unwrap();
    let car = json!(car.to_string());
    held.iter().find(|h| h["id"] == car).unwrap()["release"].clone()
}

#[tokio::test]
async fn a_step_release_over_a_standing_verdict_is_refused_and_names_the_cars_release() {
    for (n, mark, who) in [
        (1, json!({}), "reserved for no one"),
        (
            2,
            json!({"releaser": "emp-david"}),
            "reserved for emp-david",
        ),
    ] {
        let (app, jobs) = app();
        let (car, run) = held_car(&jobs, 4000 + n, mark).await;
        // Not even the actor the car's release is reserved for.
        let body = step_release(run, "emp-david");
        let text = refused(&app, &jobs, "emp-david", car, body).await;
        for said in [
            "RELEASE verdict".to_string(),
            "does not release the car".into(),
            format!("`boss release feat/car-{} --review {run}`", 4000 + n),
            format!("--detach-verdict {run}"),
            who.into(),
        ] {
            assert!(text.contains(&said), "{said}: {text}");
        }
        for old in ["yard", "dock"] {
            assert!(!text.to_lowercase().contains(old), "{old}: {text}");
        }
        assert_eq!(row(&app, car).await["verdict"], "release");
        // The act he meant still works.
        let (status, text) = release(&app, &caller("emp-david"), car, ask(run)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        // And once it is spent, the step may go back.
        let released = json!({"hold": "a red train"});
        lands(&app, &jobs, "emp-david", car, released).await;
        lands(
            &app,
            &jobs,
            "emp-david",
            car,
            step_release(run, "emp-david"),
        )
        .await;
    }
}

#[tokio::test]
async fn an_override_names_the_verdict_and_the_held_row_says_who_detached_it() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4010, json!({})).await;
    let asking = |named: &str| {
        let mut body = step_release(run, "emp-forged");
        body[detached_verdict::KEY] = json!({"run": named, "by": "emp-forged", "verdict": "x"});
        body
    };
    refused(
        &app,
        &jobs,
        "emp-david",
        car,
        asking(&Uuid::nil().to_string()),
    )
    .await;
    // The key is the door's: no write plants or clears one by itself.
    for body in [json!({"run": run.to_string()}), json!(null)] {
        let body = json!({detached_verdict::KEY: body});
        refused(&app, &jobs, "emp-david", car, body).await;
    }
    let md = lands(&app, &jobs, "emp-david", car, asking(&run.to_string())).await;
    let record = md[detached_verdict::KEY].clone();
    assert!(md.get("agent_run").is_none(), "{md}");
    assert_eq!(record["run"], json!(run.to_string()));
    assert_eq!(record["verdict"], "release");
    assert_eq!(record["reviewed_sha"], json!(H1));
    assert_eq!(record["by"], "emp-david", "the signer, not the body");
    // Sent again it changes nothing, and neither does a later step release.
    let again = lands(&app, &jobs, "emp-david", car, asking(&run.to_string())).await;
    assert_eq!(again[detached_verdict::KEY], record);
    let mut later = step_release(run, "agent-codex");
    later["released"]["at"] = json!("2026-12-18T00:00:00Z");
    lands(&app, &jobs, "agent-codex", car, later).await;
    let said = row(&app, car).await;
    assert_eq!(
        said["releasable"], false,
        "a detached verdict releases nothing"
    );
    assert_eq!(said["verdict"], Value::Null);
    let said = said["refusal"].as_str().unwrap().to_string();
    for want in [
        format!("verdict RELEASE by run {run} at 11111111"),
        "detached by a step release by emp-david at ".to_string(),
        record["at"].as_str().unwrap().to_string(),
    ] {
        assert!(said.contains(&want), "{want}: {said}");
    }
}

/// The records step releases wrote before the door kept one of its own.
#[tokio::test]
async fn an_earlier_step_release_reads_as_a_detached_verdict() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4020, json!({"agent_run": null})).await;
    let none = "no reviewer has been dispatched to its review step yet";
    assert_eq!(row(&app, car).await["refusal"], json!(none));
    let md = lands(
        &app,
        &jobs,
        "emp-david",
        car,
        step_release(run, "emp-david"),
    )
    .await;
    assert!(md.get(detached_verdict::KEY).is_none(), "{md}");
    let said = row(&app, car).await["refusal"].clone();
    assert_eq!(
        said,
        json!(format!(
            "verdict RELEASE by run {run} at 11111111 was detached by a step release by \
             emp-david at 2026-12-17T16:20:25Z; the car owes another review before it can be \
             released"
        ))
    );
}

/// Everything else that clears the step's run keeps working: a run with no
/// verdict at this head, and a machine's return, which writes its own record.
#[tokio::test]
async fn no_other_return_of_the_step_is_asked() {
    let moved = "2222222222222222222222222222222222222222";
    for (n, mark) in [
        (1, json!({"hold_sha": moved})),
        (2, json!({"agent_run": Uuid::from_u128(7).to_string()})),
        (3, json!({"hold": null})),
    ] {
        let (app, jobs) = app();
        let (car, run) = held_car(&jobs, 4030 + n, mark).await;
        lands(
            &app,
            &jobs,
            "emp-david",
            car,
            step_release(run, "emp-david"),
        )
        .await;
    }
    let machine = "rule:a-stranded-review-returns-to-its-station";
    for key in step_release::CLAIM_ENDED_RECORDS
        .into_iter()
        .chain(["lapsed"])
    {
        let (app, jobs) = app();
        let (car, run) = held_car(&jobs, 4040, json!({})).await;
        let body = json!({"agent_run": null, key: {"from_run": run.to_string(), "at": NOW}});
        lands(&app, &jobs, machine, car, body).await;
    }
}

// ----------------------------------------------------------------------
// A VERDICT AND A RETURN IN FLIGHT TOGETHER (review b10a6b8c F1). The
// return's judgement reads the run; its write compared only the run's id,
// which that run recording its verdict does not change. Both commit
// orderings are pinned, through this adapter's hooks at the exact seam:
// the verdict's two writes (on the run, then its mark on the car's review
// step) landing between the return's read of the run and its write, and
// the return landing first, before the verdict's door writes at all.
// ----------------------------------------------------------------------

/// `held_car`'s run with its verdict taken back off: its reviewer is still
/// at work. Answers the verdict, to publish later.
async fn verdict_withheld(jobs: &InMemoryJobs, run: Uuid) -> Value {
    let id = JobId::from_uuid(run);
    let mut job = jobs.get_job(&id).await.unwrap().unwrap();
    let review = job.metadata.as_object_mut().unwrap().remove("review");
    jobs.update_job_at(&job, job.status, t(NOW), &[])
        .await
        .unwrap();
    review.unwrap()
}

/// The mark the verdict's door puts on the car's review step.
fn mark_of(run: Uuid, review: &Value) -> serde_json::Map<String, Value> {
    let mark = json!({"run": run.to_string(), "verdict": review["verdict"],
                      "reviewed_sha": review["reviewed_sha"], "at": review["at"]});
    serde_json::Map::from_iter([(detached_verdict::MARK.to_string(), mark)])
}

/// What `boss review` sends: the verdict, onto the reviewer's own run.
async fn publish(app: &Router, run: Uuid, review: &Value) -> (StatusCode, String) {
    let asked = Request::builder()
        .method("PATCH")
        .uri(format!("/api/jobs/{run}/metadata"))
        .header("x-boss-user", caller("agent-reviewer"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"review": review}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(asked).await.unwrap();
    let status = response.status();
    let raw = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&raw).into_owned())
}

async fn review_step_id(jobs: &InMemoryJobs, car: Uuid) -> StepId {
    jobs.list_steps(&JobId::from_uuid(car)).await.unwrap()[0].id
}

#[tokio::test]
async fn a_verdict_published_inside_a_returns_window_refuses_the_return() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4050, json!({})).await;
    let review = verdict_withheld(&jobs, run).await;
    let (id, step) = (JobId::from_uuid(run), review_step_id(&jobs, car).await);
    let published = review.clone();
    jobs.change_job_after_next_read(&id, move |job| job.metadata["review"] = published);
    jobs.merge_step_after_next_job_read(&id, &step, mark_of(run, &review));
    let body = step_release(run, "emp-david");
    let (status, text) = metadata_patch(&app, &jobs, "emp-david", car, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(
        text.contains("step_changed"),
        "the race, to judge again: {text}"
    );
    let md = review_md(&jobs, car).await;
    assert_eq!(md["agent_run"], json!(run.to_string()), "{md}");
    assert!(md.get(step_release::KEY).is_none(), "{md}");
    // Judged again, the verdict that landed is what refuses it.
    let text = refused(&app, &jobs, "emp-david", car, body).await;
    assert!(text.starts_with(detached_verdict::REFUSED), "{text}");
    assert_eq!(row(&app, car).await["verdict"], "release");
}

#[tokio::test]
async fn a_hold_placed_inside_a_returns_window_refuses_the_return() {
    let (app, jobs) = app();
    // Not held when judged, with a RELEASE at the head a hold then binds.
    let (car, run) = held_car(&jobs, 4051, json!({"hold": null})).await;
    let (id, step) = (JobId::from_uuid(run), review_step_id(&jobs, car).await);
    let held = serde_json::Map::from_iter([("hold".to_string(), json!(HOLD))]);
    jobs.merge_step_after_next_job_read(&id, &step, held);
    let body = step_release(run, "emp-david");
    let (status, text) = metadata_patch(&app, &jobs, "emp-david", car, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    let md = review_md(&jobs, car).await;
    assert_eq!(md["agent_run"], json!(run.to_string()), "{md}");
    assert_eq!(md["hold"], json!(HOLD), "{md}");
    let text = refused(&app, &jobs, "emp-david", car, body).await;
    assert!(text.starts_with(detached_verdict::REFUSED), "{text}");
}

#[tokio::test]
async fn a_verdict_published_after_the_return_is_told_it_does_not_stand() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4052, json!({})).await;
    let review = verdict_withheld(&jobs, run).await;
    let md = lands(
        &app,
        &jobs,
        "emp-david",
        car,
        step_release(run, "emp-david"),
    )
    .await;
    assert!(
        md.get(detached_verdict::KEY).is_none(),
        "nothing stood: {md}"
    );
    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    for said in [
        format!("recorded on run {run}"),
        "no longer names that run".to_string(),
        "does not stand on the car".into(),
    ] {
        assert!(text.contains(&said), "{said}: {text}");
    }
    let landed = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
    assert_eq!(landed.metadata["review"], review, "what landed is named");
    let md = review_md(&jobs, car).await;
    assert!(md.get(detached_verdict::MARK).is_none(), "{md}");
    let said = row(&app, car).await;
    assert_eq!(said["releasable"], false, "{said}");
    assert_eq!(said["verdict"], Value::Null, "{said}");
    // A CHANGES stands on its run of record, freed or not: owed its repair,
    // so its publication after a return is not refused.
    let (car, run) = held_car(&jobs, 4055, json!({})).await;
    let mut review = verdict_withheld(&jobs, run).await;
    review["verdict"] = json!("changes");
    lands(
        &app,
        &jobs,
        "emp-david",
        car,
        step_release(run, "emp-david"),
    )
    .await;
    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
}

/// Review 571b7541 F5: the return, the next review's dispatch, and only
/// then the returned run's RELEASE. The next run's edge hid the return, so
/// the old reviewer was answered 204 for a verdict that stands on no car.
/// The next review is untouched by it: its own verdict is marked and stands.
#[tokio::test]
async fn a_verdict_published_after_the_next_review_is_attached_is_told_it_does_not_stand() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4056, json!({})).await;
    let (_, next) = held_car(&jobs, 4057, json!({})).await;
    let review = verdict_withheld(&jobs, run).await;
    let mut second = verdict_withheld(&jobs, next).await;
    second["car"] = json!(car.to_string());
    lands(
        &app,
        &jobs,
        "emp-david",
        car,
        step_release(run, "emp-david"),
    )
    .await;
    let edge = json!({"agent_run": next.to_string()});
    let attached = lands(&app, &jobs, "agent-reviewer", car, edge).await;

    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("does not stand on the car"), "{text}");
    let landed = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
    assert_eq!(landed.metadata["review"], review, "what landed is named");
    assert_eq!(
        review_md(&jobs, car).await,
        attached,
        "the step is as it was"
    );

    let (status, text) = publish(&app, next, &second).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    let md = review_md(&jobs, car).await;
    assert_eq!(
        md[detached_verdict::MARK]["run"],
        json!(next.to_string()),
        "{md}"
    );
}

#[tokio::test]
async fn a_verdict_on_the_run_its_review_names_is_marked_there_and_kept() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 4053, json!({})).await;
    let review = verdict_withheld(&jobs, run).await;
    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    let md = review_md(&jobs, car).await;
    let mark = mark_of(run, &review);
    let key = detached_verdict::MARK;
    assert_eq!(md[key], mark[key], "{md}");
    let text = refused(
        &app,
        &jobs,
        "emp-david",
        car,
        step_release(run, "emp-david"),
    )
    .await;
    assert!(text.starts_with(detached_verdict::REFUSED), "{text}");
    // A review its step does not name (a hand-filed run) marks nothing.
    let (car, run) = held_car(&jobs, 4054, json!({"agent_run": null})).await;
    let review = verdict_withheld(&jobs, run).await;
    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    assert!(review_md(&jobs, car).await.get(key).is_none());
}

// ----------------------------------------------------------------------
// THE MARK IS THE VERDICT DOOR'S ALONE (review 943bf29a F4). The fence
// above compares it, so a writer that could plant, change or remove it
// could put back the value a return in flight had read, and the verdict
// published in between would come off in silence.
// ----------------------------------------------------------------------

/// `body` sent as `agent-stranger`, who has Update on every step.
async fn sent(app: &Router, method: &str, uri: String, body: Value) -> (StatusCode, String) {
    let asked = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-boss-user", caller("agent-stranger"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(asked).await.unwrap();
    let status = response.status();
    let raw = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&raw).into_owned())
}

#[tokio::test]
async fn no_step_metadata_door_plants_changes_or_removes_the_verdict_mark() {
    let key = detached_verdict::MARK;
    let (app, jobs) = app();
    let (unmarked, _) = held_car(&jobs, 4060, json!({})).await;
    let (marked, run) = held_car(&jobs, 4061, json!({})).await;
    let review = verdict_withheld(&jobs, run).await;
    let (status, text) = publish(&app, run, &review).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    let forged = json!({"run": Uuid::nil().to_string(), "verdict": "release"});
    for (car, value) in [
        (unmarked, forged.clone()),
        (marked, forged.clone()),
        (marked, Value::Null),
    ] {
        let step = review_step_id(&jobs, car).await;
        let (before, events) = (review_md(&jobs, car).await, jobs.recorded_events().len());
        let at = format!("/api/jobs/{car}/steps/{step}");
        for (method, uri, body) in [
            ("PATCH", format!("{at}/metadata"), json!({key: value})),
            (
                "POST",
                format!("{at}/metadata/records"),
                json!({"key": key, "value": value, "expected_absence": true}),
            ),
            (
                "POST",
                format!("{at}/complete-if"),
                json!({"operation_id": Uuid::new_v4(), "evidence": {key: value},
                       "expected": {"status": "active", "assignee_id": null}}),
            ),
        ] {
            let (status, text) = sent(&app, method, uri.clone(), body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{uri} {value}: {text}");
            assert!(text.contains(key), "the refusal names the key: {text}");
            assert_eq!(review_md(&jobs, car).await, before, "{uri} {value}");
            assert_eq!(jobs.recorded_events().len(), events, "{uri} {value}");
        }
    }
    // An unrelated write keeps the mark, and so does one that sends the
    // whole of what it read back with its own key.
    let mark = review_md(&jobs, marked).await[key].clone();
    assert_eq!(mark, mark_of(run, &review)[key]);
    for body in [json!({"note": "one"}), json!({"note": "two", key: mark})] {
        let md = lands(&app, &jobs, "agent-stranger", marked, body.clone()).await;
        assert_eq!(md[key], mark, "{body}");
        assert_eq!(md["note"], body["note"]);
    }
}

/// Neither key the rule rests on is written as a first record, which
/// nothing could then replace: the door's own write would be refused. Nor
/// is one born on a step: a car's steps are its protocol's, so the posting
/// door adds none.
#[tokio::test]
async fn neither_verdict_key_is_posted_or_first_recorded() {
    for (n, key) in [(1, detached_verdict::MARK), (2, detached_verdict::KEY)] {
        let (app, jobs) = app();
        let (car, run) = held_car(&jobs, 4070 + n, json!({})).await;
        let before = review_md(&jobs, car).await;
        let value = json!({"run": run.to_string()});
        let step = review_step_id(&jobs, car).await;
        let (status, text) = sent(
            &app,
            "POST",
            format!("/api/jobs/{car}/steps/{step}/metadata/records"),
            json!({"key": key, "value": value, "expected_absence": true}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {text}");
        assert_eq!(review_md(&jobs, car).await, before, "{key}");
        let mut posted = Step::new(JobId::from_uuid(car), "task", "A note", 9);
        posted.metadata = json!({key: value});
        let (status, text) = sent(
            &app,
            "POST",
            format!("/api/jobs/{car}/steps"),
            serde_json::to_value(&posted).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {text}");
        assert!(jobs.get_step(&posted.id).await.unwrap().is_none(), "{key}");
    }
}

/// A mark sent back as it was read changes nothing by the door's judgement,
/// and must change nothing on the row either: the verdict's own mark may
/// have landed since that read.
#[tokio::test]
async fn a_mark_sent_back_as_read_does_not_undo_one_that_landed_since() {
    let key = detached_verdict::MARK;
    let earlier = json!({"run": Uuid::nil().to_string(), "verdict": "changes"});
    for (n, stored, alone) in [
        (1, Value::Null, false),
        (2, earlier.clone(), false),
        (3, earlier, true),
    ] {
        let (app, jobs) = app();
        let mark = match &stored {
            Value::Null => json!({}),
            stored => json!({key: stored}),
        };
        let (car, run) = held_car(&jobs, 4080 + n, mark).await;
        let step = review_step_id(&jobs, car).await;
        let review = verdict_withheld(&jobs, run).await;
        let landed = mark_of(run, &review);
        jobs.merge_after_next_read(&step, landed.clone());
        let mut body = json!({key: stored});
        if !alone {
            body["note"] = json!("kept");
        }
        let md = lands(&app, &jobs, "agent-stranger", car, body.clone()).await;
        assert_eq!(md[key], landed[key], "{body}: {md}");
        assert_eq!(md.get("note").is_some(), !alone, "{body}: {md}");
    }
}
