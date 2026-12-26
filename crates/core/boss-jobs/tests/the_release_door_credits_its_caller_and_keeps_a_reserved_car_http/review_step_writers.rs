//! Today's review step carries a car's hold, so every delivery writes it.
//! Anyone with step-update rights could also remove its operator STOP or
//! write a release onto it while held, both 204 (backlog 74515a2c, review
//! 7837c8b1). Those two are refused below, and every writer the tree has of
//! `hold`, `hold_sha`, `operator_stop`, `releaser` and `release` sends its
//! own body through the same door and still lands: a guard that refuses one
//! of them stops deliveries.
use super::*;
use boss_jobs::{car, car_fold, car_release, car_retire};

const H2: &str = "2222222222222222222222222222222222222222";
const CONDUCTOR: &str = "automation:train-conductor";
const PARKER: &str = "rule:park-a-green-gate";

async fn packet(jobs: &InMemoryJobs, car: Uuid) -> Value {
    let job = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
    let steps = jobs.list_steps(&job.id).await.unwrap();
    let mut car = serde_json::to_value(&job).unwrap();
    car["steps"] = serde_json::to_value(&steps).unwrap();
    car
}

async fn set(jobs: &InMemoryJobs, car: Uuid, patch: Value) {
    let step = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .remove(0);
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("fixture".into()),
    );
    jobs.merge_step_metadata_at(&step.id, patch.as_object().unwrap(), &stamp)
        .await
        .unwrap();
}

async fn lands(app: &Router, jobs: &InMemoryJobs, who: &str, car: Uuid, body: Value) -> Value {
    let (status, text) = metadata_patch(app, jobs, who, car, body.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{who} {body}: {text}");
    review_md(jobs, car).await
}

async fn refused(app: &Router, jobs: &InMemoryJobs, who: &str, car: Uuid, body: Value) -> String {
    let before = review_md(jobs, car).await;
    let events = jobs.recorded_events().len();
    let (status, text) = metadata_patch(app, jobs, who, car, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{who} {body}: {text}");
    assert_eq!(review_md(jobs, car).await, before, "{who} {body}");
    assert_eq!(jobs.recorded_events().len(), events, "{who} {body}");
    text
}

fn released_at(sha: &str, run: Uuid) -> Value {
    car_release::release_record(sha, &run.to_string(), "emp-david", NOW, sha)
}

/// The record `review_verdict::carried_forward` (boss-cli) writes when the
/// dock's replay moves a released car.
fn carried(release: &Value, to: &str) -> Value {
    let mut record = release.clone();
    record["reviewed_sha"] = release
        .get("reviewed_sha")
        .unwrap_or(&release["sha"])
        .clone();
    record["carried_from"] = release["sha"].clone();
    record["carried_by"] = json!("the dock's independent replay onto main produced the tree");
    record["sha"] = json!(to);
    record
}

#[tokio::test]
async fn a_stop_does_not_leave_a_held_review_without_its_hold_judged() {
    let run = Uuid::nil();
    for who in ["agent-stranger", "emp-david", CONDUCTOR] {
        for mark in [
            json!({"operator_stop": true}),
            json!({"operator_stop": false, "releaser": "emp-david"}),
        ] {
            let (app, jobs) = app();
            let (car, _) = held_car(&jobs, 3000, mark).await;
            for body in [
                json!({"operator_stop": null}),
                json!({"operator_stop": null, "hold": "reworded"}),
            ] {
                let text = refused(&app, &jobs, who, car, body).await;
                for said in ["feat/car-3000", "review step", HOLD, "boss release"] {
                    assert!(text.contains(said), "{said}: {text}");
                }
            }
            refused(
                &app,
                &jobs,
                who,
                car,
                json!({"release": released_at(H1, run)}),
            )
            .await;
        }
    }
    // A STOP left beside no hold is still a brake: its reservation binds,
    // and no automation takes it off.
    let (app, jobs) = app();
    let mark = json!({"hold": null, "operator_stop": true, "releaser": "emp-david"});
    let (car, _) = held_car(&jobs, 3001, mark).await;
    for body in [
        json!({"operator_stop": null}),
        json!({"hold": null, "operator_stop": null}),
        json!({"releaser": null}),
    ] {
        refused(&app, &jobs, "agent-stranger", car, body).await;
    }
    lands(
        &app,
        &jobs,
        "emp-david",
        car,
        json!({"operator_stop": null}),
    )
    .await;
    let (car, _) = held_car(&jobs, 3002, json!({"hold": null, "operator_stop": true})).await;
    refused(&app, &jobs, CONDUCTOR, car, json!({"operator_stop": null})).await;
}

#[tokio::test]
async fn a_release_is_written_to_a_review_only_by_its_door_or_as_the_docks_carry() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 3010, json!({})).await;
    let forged = released_at(H1, run);
    // Held, then held with a release already on it (a red-train hold).
    refused(
        &app,
        &jobs,
        "agent-stranger",
        car,
        json!({"release": forged}),
    )
    .await;
    refused(
        &app,
        &jobs,
        "agent-stranger",
        car,
        json!({"hold": null, "release": forged}),
    )
    .await;
    set(&jobs, car, json!({"release": forged})).await;
    for body in [
        json!({"release": null}),
        json!({"release": carried(&forged, H2)}),
    ] {
        refused(&app, &jobs, CONDUCTOR, car, body).await;
    }
    // Not held: no first record, no removal, and no carry that changes
    // what was released or by whom.
    let (car, _) = held_car(&jobs, 3011, json!({"hold": null})).await;
    let text = refused(
        &app,
        &jobs,
        "agent-stranger",
        car,
        json!({"release": forged}),
    )
    .await;
    assert!(text.contains("feat/car-3011"), "{text}");
    set(&jobs, car, json!({"release": forged})).await;
    refused(&app, &jobs, "agent-stranger", car, json!({"release": null})).await;
    for (key, value) in [
        ("by", json!("agent-stranger")),
        ("review", json!(Uuid::nil().to_string())),
        ("reviewed_sha", json!(H2)),
        ("carried_from", json!(H2)),
        ("extra", json!(1)),
    ] {
        let mut altered = carried(&forged, H2);
        altered[key] = value;
        refused(
            &app,
            &jobs,
            "agent-stranger",
            car,
            json!({"release": altered}),
        )
        .await;
    }
    // Evidence beside a completion is judged the same.
    let step = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .remove(0);
    let (status, text) = {
        let body = json!({"operation_id": Uuid::new_v4(), "evidence": {"release": null},
                          "expected": {"status": "active", "assignee_id": null}});
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/jobs/{car}/steps/{}/complete-if", step.id))
                    .header("x-boss-user", caller("agent-stranger"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let raw = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&raw).into_owned())
    };
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
}

/// The conductor's carry over the dock's replay, twice: the second moves a
/// release that was carried already and keeps the head its review read.
#[tokio::test]
async fn the_docks_replay_carries_a_release_forward() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 3020, json!({"hold": null})).await;
    set(&jobs, car, json!({"release": released_at(H1, run)})).await;
    let mut release = review_md(&jobs, car).await["release"].clone();
    for to in [H2, "3333333333333333333333333333333333333333"] {
        let record = carried(&release, to);
        let md = lands(&app, &jobs, CONDUCTOR, car, json!({"release": record})).await;
        // A redelivery of the same record is no change.
        lands(&app, &jobs, CONDUCTOR, car, json!({"release": record})).await;
        assert_eq!(md["release"]["reviewed_sha"], H1);
        release = md["release"].clone();
    }
}

#[tokio::test]
async fn a_hold_a_stop_and_every_lift_of_them_still_land() {
    // `boss hold`, with and without --releaser, over a free car.
    let (app, jobs) = app_with_race_and_roster(
        Some(no_aliases()),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(new_reservations::NativeReservationRoster {
            person: Ok(true),
        })),
    );
    let (car, _) = held_car(&jobs, 3030, json!({"hold": null, "hold_sha": null})).await;
    let mut body = car::hold_body(&review_md(&jobs, car).await, "David reads this first");
    body["operator_stop"] = json!(true);
    body["hold_placed_at_head"] = json!(null);
    lands(&app, &jobs, "agent-claude", car, body.clone()).await;
    body["releaser"] = json!("emp-david");
    lands(&app, &jobs, "agent-claude", car, body).await;
    lands(
        &app,
        &jobs,
        "agent-claude",
        car,
        json!({"hold_placed_at_head": H1}),
    )
    .await;
    // The bare `boss release` lifts both, for the actor it is reserved for.
    let bare = json!({"hold": null, "operator_stop": null,
                      "hold_released": {"by": "emp-david", "at": NOW}});
    refused(&app, &jobs, "agent-claude", car, bare.clone()).await;
    let md = lands(&app, &jobs, "emp-david", car, bare.clone()).await;
    assert!(md.get("hold").is_none() && md.get("operator_stop").is_none());

    // `boss hold` over a released car deletes the head that release lifted.
    let (car, run) = held_car(&jobs, 3031, json!({"hold": null})).await;
    set(&jobs, car, json!({"release": released_at(H1, run)})).await;
    let mut body = car::hold_body(&review_md(&jobs, car).await, "a red train");
    assert_eq!(body["hold_sha"], json!(null));
    body["operator_stop"] = json!(true);
    lands(&app, &jobs, "agent-claude", car, body).await;
    // ... and the bare release hands the car back to the release it has.
    let md = lands(&app, &jobs, "agent-claude", car, bare).await;
    assert_eq!(md["release"]["sha"], H1);

    // The release door itself, over a STOP, on today's review step.
    let (car, run) = held_car(&jobs, 3032, json!({"operator_stop": true})).await;
    let (status, text) = release(&app, &caller("emp-david"), car, ask(run)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let md = review_md(&jobs, car).await;
    assert!(md.get("operator_stop").is_none() && md["release"]["sha"] == H1);
}

/// A red train's hold and the strike release that lifts it.
#[tokio::test]
async fn the_conductors_red_hold_and_its_strike_release_still_land() {
    let (app, jobs) = app();
    let (car, run) = held_car(&jobs, 3040, json!({"hold": null})).await;
    set(&jobs, car, json!({"release": released_at(H1, run)})).await;
    let train = "9b5c1889-0000-4000-8000-000000000000";
    let reason = format!("{}: see its gate", car::judged_red_hold_head(&train[..8]));
    let body = car::hold_body(&review_md(&jobs, car).await, &reason);
    let md = lands(&app, &jobs, CONDUCTOR, car, body).await;
    let mut lift =
        car::hold_lifted_by_strike_release(&md, &[train.into()], 0).expect("the strike's own hold");
    lift["hold_released"] = json!({"by": "agent-claude", "strike_release": true});
    let md = lands(&app, &jobs, "agent-claude", car, lift).await;
    assert!(md.get("hold").is_none() && md["release"].is_object());
}

/// The gate's park and the refresh doors: a new hold at the green's head,
/// a live hold's head moved, an unbound hold bound, and a STOP kept.
#[tokio::test]
async fn a_park_and_a_refresh_still_bind_the_hold_to_the_greens_head() {
    for who in [PARKER, CONDUCTOR, "agent-claude"] {
        let (app, jobs) = app();
        let (car, _) = held_car(&jobs, 3050, json!({"hold": null, "hold_sha": null})).await;
        let mut body = car::hold_body(&review_md(&jobs, car).await, HOLD);
        body["hold_sha"] = json!(H1);
        lands(&app, &jobs, who, car, body).await;
        for stop in [json!(null), json!(true)] {
            set(&jobs, car, json!({"operator_stop": stop, "hold_sha": H1})).await;
            let body = car::hold_follows_head(&review_md(&jobs, car).await, H2).unwrap();
            let md = lands(&app, &jobs, who, car, body).await;
            assert_eq!(md["hold_sha"], H2);
            assert_eq!(md.get("operator_stop").is_some(), stop == json!(true));
            set(&jobs, car, json!({"hold_sha": null})).await;
            let md = lands(&app, &jobs, who, car, json!({"hold_sha": H2})).await;
            assert_eq!(md["hold_sha"], H2);
        }
        // A new green's reason over a live hold, on a released car too.
        set(
            &jobs,
            car,
            json!({"operator_stop": null, "release": released_at(H1, Uuid::nil())}),
        )
        .await;
        let md = lands(
            &app,
            &jobs,
            who,
            car,
            json!({"hold": "area ops", "hold_sha": H1}),
        )
        .await;
        assert_eq!(md["release"]["sha"], H1, "a refresh leaves the old release");
        set(&jobs, car, json!({"hold": null})).await;
        let kept = json!({"release_kept": {"sha": H1, "by": who}});
        lands(&app, &jobs, who, car, kept).await;
    }
}

/// A retirement's lift and its put-back, by a person over a STOP and by the
/// machine, as `boss car retire` and `jobs.retire_folded_cars` send them.
#[tokio::test]
async fn a_retirement_still_lifts_its_hold_and_puts_it_back() {
    for (by, who, mark) in [
        (
            car_retire::Retirer::Person,
            "emp-david",
            json!({"operator_stop": true}),
        ),
        (car_retire::Retirer::Person, "agent-claude", json!({})),
        (
            car_retire::Retirer::Machine,
            "rule:retire-folded-cars",
            json!({}),
        ),
    ] {
        let (app, jobs) = app();
        let (car, _) = held_car(&jobs, 3060, mark.clone()).await;
        let read = packet(&jobs, car).await;
        let step = read["steps"][0]["id"].as_str().unwrap();
        let lift = car_fold::retirement_hold_lift(&read, step, by);
        let md = lands(&app, &jobs, who, car, lift.body.clone()).await;
        assert!(md.get("hold").is_none() && md.get("operator_stop").is_none());
        let back = car_fold::retirement_hold_put_back(&read, &lift).unwrap();
        let md = lands(&app, &jobs, who, car, back.body).await;
        assert_eq!(md["hold"], HOLD);
        assert_eq!(md.get("operator_stop"), mark.get("operator_stop"));
    }
}

/// Handing a held review back, and completing one at boarding, write none
/// of the judged keys.
#[tokio::test]
async fn a_held_review_is_still_handed_back_and_a_released_one_completed() {
    let (app, jobs) = app();
    // Its verdict is of an earlier head: one that stands at this head is kept
    // (backlog d13c6642, step_release_keeps_the_verdict.rs).
    let mark = json!({"operator_stop": true, "hold_sha": H2});
    let (car, run) = held_car(&jobs, 3070, mark).await;
    let body = json!({"agent_run": null, "released": {"from_run": run.to_string(), "at": NOW},
                      "auto_release": {"outcome": "refused", "at": NOW}});
    let md = lands(&app, &jobs, "agent-claude", car, body).await;
    assert_eq!(md["operator_stop"], true);

    let (car, run) = held_car(&jobs, 3071, json!({"hold": null})).await;
    set(&jobs, car, json!({"release": released_at(H1, run)})).await;
    lands(&app, &jobs, CONDUCTOR, car, json!({"pr_url": "train"})).await;
    let step = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .remove(0);
    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/jobs/{car}/steps/{}", step.id))
                .header("x-boss-user", caller(CONDUCTOR))
                .header("content-type", "application/json")
                .body(Body::from(json!({"status": "completed"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}
