//! Each guard of the car stop door, held by the request only it refuses
//! (backlog 0c35b081, review f2a36c58 F1 and F2). Twelve of fifteen
//! single guards could be deleted with every test green. So each test here
//! asserts the guard's own sentence, and that nothing was written: another
//! guard behind it often answers with the same status.
use super::*;

const DAVID: &str = "emp-david";

fn place() -> Value {
    json!({"action":"place", "reason":"Wait for the operator"})
}

async fn released_car(app: &Router, jobs: &InMemoryJobs, n: u128, mark: Value) -> Uuid {
    let (car, review) = phased_car(jobs, n, mark, RELEASER).await;
    let (status, body) = release(app, &caller(RELEASER), car, ask(review)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    car
}

/// A release at H1 written straight into the store, for a car whose release
/// the door itself would refuse here.
async fn record_a_release(jobs: &InMemoryJobs, car: Uuid) {
    let release = json!({"sha":H1, "review":Uuid::from_u128(9), "verdict":"release"});
    let step = release_row(jobs, car).await.id;
    merge(jobs, &step, json!({"hold":null, "release":release})).await;
}

async fn stop_on(jobs: &InMemoryJobs, car: Uuid) -> Option<Value> {
    let job = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
    job.metadata.get("operator_stop").cloned()
}

fn said(body: &Value) -> &str {
    body.as_str()
        .unwrap_or_else(|| panic!("a refusal, not {body}"))
}

/// `who` asks to place a stop, is refused with `status` and `why`, and the
/// car carries nothing after it.
async fn refused(
    app: &Router,
    jobs: &InMemoryJobs,
    who: &str,
    car: Uuid,
    status: StatusCode,
    why: &str,
) {
    let events = jobs.recorded_events().len();
    let (got, body) = car_stop_as(app, who, car, place()).await;
    assert_eq!(got, status, "{body}");
    assert!(said(&body).contains(why), "{why:?}: {body}");
    assert_eq!(stop_on(jobs, car).await, None, "{why}");
    assert_eq!(jobs.recorded_events().len(), events, "{why}");
}

/// F1: a stop with a blank `by` is one nobody can lift, so it is never
/// placed, and a blank caller lifts none.
#[tokio::test]
async fn a_caller_with_no_name_places_and_lifts_no_stop() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2130, json!({"releaser": RELEASER})).await;
    let unnamed = "names its operator";
    for who in ["", " ", boss_policy_client::User::ANONYMOUS_ID] {
        let who = caller(who);
        refused(&app, &jobs, &who, car, StatusCode::UNAUTHORIZED, unnamed).await;
    }
    let (_, placed) = car_stop(&app, DAVID, car, place()).await;
    let lift = json!({"action":"lift", "stop": placed["stop"]["id"]});
    let (status, body) = car_stop(&app, " ", car, lift).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&placed["stop"]));
}

#[tokio::test]
async fn an_automaton_places_no_stop() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2131, json!({})).await;
    for who in [
        format!("rule:{RULE}"),
        "automation:train-conductor".to_string(),
    ] {
        let why = "an automaton cannot place or lift";
        refused(&app, &jobs, &caller(&who), car, StatusCode::FORBIDDEN, why).await;
    }
}

/// The caller's own grant is read: one who may not update steps, and one
/// whose grant ends at the rows it owns (the car is emp-david's).
#[tokio::test]
async fn a_caller_whose_grant_does_not_reach_the_car_places_no_stop() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2132, json!({})).await;
    let as_role = |role: &str| {
        let mut who: Value = serde_json::from_str(&caller(STRANGER)).unwrap();
        who["role"] = json!(role);
        who.to_string()
    };
    let forbidden = StatusCode::FORBIDDEN;
    refused(&app, &jobs, &as_role("reader"), car, forbidden, "").await;
    let outside = "outside your operator stop scope";
    refused(&app, &jobs, &as_role("own-rows"), car, forbidden, outside).await;
}

/// A car this stop could not brake, or that another record already ended.
#[tokio::test]
async fn a_car_no_stop_can_brake_takes_none() {
    let (app, jobs) = app();
    let conflict = StatusCode::CONFLICT;
    let david = caller(DAVID);
    let (unreleased, _) = phased_car(&jobs, 2133, json!({}), RELEASER).await;
    let why = "records no release that stands";
    refused(&app, &jobs, &david, unreleased, conflict, why).await;

    let run = Uuid::from_u128(0xab33).to_string();
    for (n, mark, why) in [
        (2134, json!({"merged":"true"}), "open, unmerged car"),
        (2135, json!({"merge_ref":H1}), "open, unmerged car"),
        (
            2136,
            json!({"rejected_by_review":run, "abandon_decision":run}),
            "a recorded withdrawal",
        ),
    ] {
        let car = released_car(&app, &jobs, n, json!({})).await;
        let id = JobId::from_uuid(car);
        let mut row = jobs.get_job(&id).await.unwrap().unwrap();
        for (key, value) in mark.as_object().unwrap() {
            row.metadata[key] = value.clone();
        }
        jobs.update_job_at(&row, row.status, t(NOW), &[])
            .await
            .unwrap();
        refused(&app, &jobs, &david, car, conflict, why).await;
    }

    let into = json!({"folded_into": run});
    let (folded, _) = phased_car_reviewed(&jobs, 2137, into, json!({}), RELEASER).await;
    record_a_release(&jobs, folded).await;
    refused(&app, &jobs, &david, folded, conflict, "is folded into car").await;
}

#[tokio::test]
async fn a_stop_needs_a_reason_the_record_can_hold() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2138, json!({})).await;
    let place = |reason: String| json!({"action":"place", "reason":reason});
    for reason in [" ".into(), "x".repeat(1025), "\u{e9}".repeat(513)] {
        let (status, body) = car_stop(&app, DAVID, car, place(reason)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(stop_on(&jobs, car).await, None);
    }
    let (status, body) = car_stop(&app, DAVID, car, place("x".repeat(1024))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The write is fenced on the car as it was judged: another operator's
/// stop that lands in between is kept, and this one is told so.
#[tokio::test]
async fn a_car_that_changed_after_it_was_judged_is_not_written() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2139, json!({})).await;
    let theirs = json!({"id":Uuid::from_u128(7), "by":STRANGER, "reason":"first"});
    let landed = theirs.clone();
    jobs.change_job_after_next_read(&JobId::from_uuid(car), move |row| {
        row.metadata["operator_stop"] = landed;
    });
    let (status, body) = car_stop(&app, DAVID, car, place()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(said(&body).contains("changed before the write"), "{body}");
    assert_eq!(stop_on(&jobs, car).await, Some(theirs));
}

/// And on the Release step: a reservation that moved while its holder's
/// alias was looked up is not this caller's to act on.
#[tokio::test]
async fn a_lift_is_not_written_when_the_reservation_moved_under_it() {
    let race = Arc::new(std::sync::Mutex::new(None));
    let agents = Arc::new(NativeAliases {
        inner: boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-owner", ["owner@login.example"]),
        race: race.clone(),
        unavailable: false,
    });
    let (app, jobs) = app_with_actors(Some(agents));
    let mark = json!({"releaser":"agent-owner"});
    let (car, review) = phased_car(&jobs, 2140, mark, "agent-owner").await;
    let (status, body) = release(&app, &caller("agent-owner"), car, ask(review)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, placed) = car_stop(&app, DAVID, car, place()).await;
    let lift = json!({"action":"lift", "stop": placed["stop"]["id"]});

    *race.lock().unwrap() = Some((jobs.clone(), release_row(&jobs, car).await.id));
    let (status, body) = car_stop(&app, "owner@login.example", car, lift.clone()).await;
    assert!(race.lock().unwrap().is_none(), "the alias was looked up");
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(said(&body).contains("changed before the write"), "{body}");
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&placed["stop"]));

    let (status, body) = car_stop(&app, "agent-other", car, lift).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// On a car reserved for nobody only the stop's own operator lifts it.
#[tokio::test]
async fn a_stop_on_a_car_reserved_for_nobody_is_its_operators_to_lift() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2144, json!({})).await;
    let (_, placed) = car_stop(&app, DAVID, car, place()).await;
    let lift = json!({"action":"lift", "stop": placed["stop"]["id"]});
    let (status, body) = car_stop(&app, STRANGER, car, lift.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("reserved for nobody"), "{body}");
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&placed["stop"]));
    let (status, body) = car_stop(&app, DAVID, car, lift).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// F5: an agents registry that could not be read is not a denial, so the
/// refusal says which of the two it was.
#[tokio::test]
async fn a_lift_refused_for_an_unread_registry_says_so() {
    let agents = Arc::new(NativeAliases {
        inner: boss_jobs::agents::InMemoryAgents::new(),
        race: Arc::new(std::sync::Mutex::new(None)),
        unavailable: true,
    });
    let (app, jobs) = app_with_actors(Some(agents));
    let mark = json!({"releaser": RELEASER});
    let (car, _) = phased_car(&jobs, 2141, mark, RELEASER).await;
    record_a_release(&jobs, car).await;
    let (status, placed) = car_stop(&app, DAVID, car, place()).await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    let lift = json!({"action":"lift", "stop": placed["stop"]["id"]});
    let (status, body) = car_stop(&app, "owner@login.example", car, lift).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("alias lookup refused"), "{body}");
}

/// The first look refuses before anything is written. Without it the second
/// answers the same status, over a stop the collected car then carries.
#[tokio::test]
async fn a_car_a_train_already_collected_takes_no_stop() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2143, json!({})).await;
    let train = Uuid::from_u128(0xab43);
    let aboard = json!({"boarded_jobs": [car]});
    let row = job("pr-train", train, JobStatus::Open, aboard);
    jobs.create_job_at(&row, t(NOW), &[]).await.unwrap();
    let why = format!("train {train} already collected this car");
    let david = caller(DAVID);
    refused(&app, &jobs, &david, car, StatusCode::CONFLICT, &why).await;
}

/// A train that records its consist after the door's first look is seen by
/// the second. The stop stands, for the conductor's last look to honour,
/// and the answer says what is known: recorded, its effect not confirmed.
#[tokio::test]
async fn a_train_that_collects_between_the_two_looks_is_named() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2142, json!({})).await;
    let train = Uuid::from_u128(0xab42);
    let row = job("pr-train", train, JobStatus::Open, json!({}));
    jobs.create_job_at(&row, t(NOW), &[]).await.unwrap();
    jobs.change_job_after_next_conditional_write(
        &JobId::from_uuid(car),
        &JobId::from_uuid(train),
        move |row| row.metadata["boarded_jobs"] = json!([car]),
    );
    let (status, body) = car_stop(&app, DAVID, car, place()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    for part in [
        "operator stop change recorded in event",
        "its effect could not be confirmed",
        &train.to_string(),
    ] {
        assert!(said(&body).contains(part), "{part}: {body}");
    }
    assert_eq!(stop_on(&jobs, car).await.unwrap()["by"], DAVID);
}

#[tokio::test]
async fn a_stop_changed_before_readback_reports_its_recorded_effect_as_unconfirmed() {
    let (app, jobs) = app();
    let car = released_car(&app, &jobs, 2145, json!({})).await;
    let id = JobId::from_uuid(car);
    let replacement = json!({"id":Uuid::from_u128(8), "by":STRANGER, "reason":"changed"});
    let newer = replacement.clone();
    jobs.change_job_after_next_conditional_write(&id, &id, move |row| {
        row.metadata["operator_stop"] = newer;
    });

    let (status, body) = car_stop(&app, DAVID, car, place()).await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let events = jobs.recorded_events();
    let recorded = events
        .iter()
        .find(|event| {
            event.kind == boss_jobs::events::JOB_UPDATED
                && event.payload["id"] == json!(car)
                && event.payload["metadata"]["operator_stop"]["by"] == DAVID
        })
        .expect("the original stop has a recorded event");
    let expected = format!(
        "operator stop change recorded in event {}, but its effect could not be confirmed: the car or its stop changed on read-back",
        recorded.id
    );
    assert_eq!(said(&body), expected);
    assert_eq!(stop_on(&jobs, car).await, Some(replacement));
}
