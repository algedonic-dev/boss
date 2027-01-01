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

#[tokio::test]
async fn an_unregistered_actor_cannot_place_an_operator_stop() {
    let (app, jobs) = stop_app();
    let car = released_car(&app, &jobs, 2146, json!({})).await;
    refused(
        &app,
        &jobs,
        &caller("agent-unregistered"),
        car,
        StatusCode::FORBIDDEN,
        "registered",
    )
    .await;
}

async fn released_car(app: &Router, jobs: &InMemoryJobs, n: u128, mark: Value) -> Uuid {
    let (car, review) = phased_car(jobs, n, mark, RELEASER).await;
    let (status, body) = release(app, &caller(RELEASER), car, ask(review)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    car
}

/// A release at H1 written straight into the store, for a car whose release
/// the door itself would refuse here.
async fn record_a_release(jobs: &impl JobsRepository, car: Uuid) {
    let release = json!({"sha":H1, "review":Uuid::from_u128(9), "verdict":"release"});
    let step = jobs
        .list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some("release"))
        .unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("fixture"),
    );
    let patch = json!({"hold":null, "hold_sha":H1, "release":release});
    jobs.merge_step_metadata_at(&step.id, patch.as_object().unwrap(), &stamp)
        .await
        .unwrap();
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
    let (app, jobs) = stop_app();
    let car = released_car(&app, &jobs, 2130, json!({"releaser": RELEASER})).await;
    let unnamed = "names its operator";
    for who in ["", " ", boss_policy_client::User::ANONYMOUS_ID] {
        let who = caller(who);
        refused(&app, &jobs, &who, car, StatusCode::UNAUTHORIZED, unnamed).await;
    }
    let (_, placed) = car_stop(&app, DAVID, car, place()).await;
    let lift = lift_stop(&placed["stop"]);
    let (status, body) = car_stop(&app, " ", car, lift).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&placed["stop"]));
}

#[tokio::test]
async fn an_automaton_places_no_stop() {
    let (app, jobs) = stop_app();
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
    let (app, jobs) = stop_app();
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
    let (app, jobs) = stop_app();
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
    record_a_release(jobs.as_ref(), folded).await;
    refused(&app, &jobs, &david, folded, conflict, "is folded into car").await;
}

#[tokio::test]
async fn a_stop_needs_a_reason_the_record_can_hold() {
    let (app, jobs) = stop_app();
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
    let (app, jobs) = stop_app();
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

/// The stop placer is eligible via an alias, but a Release row moving
/// after its read still refuses the write.
#[tokio::test]
async fn a_lift_is_not_written_when_the_reservation_moved_under_it() {
    let race = Arc::new(std::sync::Mutex::new(None));
    let agents = Arc::new(NativeAliases {
        inner: boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-owner", ["owner@login.example"]),
        race: race.clone(),
        unavailable: false,
    });
    let (app, jobs) = app_with_stop_actors(agents);
    let mark = json!({"releaser":"agent-owner"});
    let (car, review) = phased_car(&jobs, 2140, mark, "agent-owner").await;
    let (status, body) = release(&app, &caller("agent-owner"), car, ask(review)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, placed) = car_stop(&app, "owner@login.example", car, place()).await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    assert_eq!(placed["stop"]["by"], "agent-owner");
    let lift = lift_stop(&placed["stop"]);

    *race.lock().unwrap() = Some((jobs.clone(), release_row(&jobs, car).await.id));
    let (status, body) = car_stop(&app, "owner@login.example", car, lift.clone()).await;
    assert!(race.lock().unwrap().is_none(), "the alias was looked up");
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(said(&body).contains("changed before the write"), "{body}");
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&placed["stop"]));

    let (status, body) = car_stop(&app, "owner@login.example", car, lift).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lifted"]["lifted_by"], "agent-owner");
}

/// On a car reserved for nobody only the stop's own operator lifts it.
#[tokio::test]
async fn a_stop_on_a_car_reserved_for_nobody_is_its_operators_to_lift() {
    let (app, jobs) = stop_app();
    let car = released_car(&app, &jobs, 2144, json!({})).await;
    let (_, placed) = car_stop(&app, DAVID, car, place()).await;
    let lift = lift_stop(&placed["stop"]);
    let (status, body) = car_stop(&app, STRANGER, car, lift.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("placer is still registered"), "{body}");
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
    let (app, jobs) = app_with_stop_actors(agents);
    let mark = json!({"releaser": RELEASER});
    let (car, _) = phased_car(&jobs, 2141, mark, RELEASER).await;
    record_a_release(jobs.as_ref(), car).await;
    let (status, body) = car_stop(&app, DAVID, car, place()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let seeded = seed_departed_stop(jobs.as_ref(), car, DAVID).await;
    let lift = lift_stop(&seeded);
    let (status, body) = car_stop(&app, "owner@login.example", car, lift).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(said(&body).contains("registry could not be read"), "{body}");
    assert_eq!(stop_on(&jobs, car).await, Some(seeded));
}

async fn seed_departed_stop(jobs: &impl JobsRepository, car: Uuid, by: &str) -> Value {
    let id = JobId::from_uuid(car);
    let mut row = jobs.get_job(&id).await.unwrap().unwrap();
    let stop = json!({"id":Uuid::from_u128(2146), "by":by, "reason":"preserve this"});
    row.metadata["operator_stop"] = stop.clone();
    jobs.update_job_at(&row, row.status, t(NOW), &[])
        .await
        .unwrap();
    stop
}

#[tokio::test]
async fn only_the_platform_owner_or_an_evidenced_independent_agent_can_lift_a_departed_stop() {
    let (app, jobs) = stop_app();
    let car = released_car(&app, &jobs, 2147, json!({"releaser": RELEASER})).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;

    for id in [RELEASER, STRANGER] {
        let (status, body) = car_stop(&app, id, car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&stop));
    }
    for reason in [Value::Null, json!(" "), json!("é".repeat(513))] {
        let (status, body) = car_stop(
            &app,
            DAVID,
            car,
            json!({"action":"lift", "stop":stop["id"], "reason":reason}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    let (status, body) = car_stop(&app, DAVID, car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lifted"]["by"], "emp-departed");
    assert_eq!(body["lifted"]["lifted_by"], DAVID);
}

#[tokio::test]
async fn a_registered_alias_cannot_replace_a_stable_placer_id() {
    let agents =
        boss_jobs::agents::InMemoryAgents::new().with_agent("agent-other", ["emp-departed"]);
    let (app, jobs) = app_with_stop_actors(Arc::new(agents));
    let car = released_car(&app, &jobs, 2150, json!({})).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;
    let (status, body) = car_stop(&app, "agent-other", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("identity is ambiguous"), "{body}");
    assert_eq!(stop_on(&jobs, car).await, Some(stop));
}

async fn car_with_editor_history(jobs: &impl JobsRepository, repair: Option<&str>) -> Uuid {
    use boss_jobs::conditional_metadata::{Command, Expected};
    const EDITORS: &str = boss_jobs::car_editor::EDITORS;
    let car = Uuid::new_v4();
    let id = JobId::from_uuid(car);
    let row = job(
        "ship-a-change",
        car,
        JobStatus::Open,
        json!({"branch":"fix/verified-history", "built_by":"agent-editor"}),
    );
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("rule:auto-park-on-gate-green"),
    );
    jobs.create_job_at(
        &row,
        t(NOW),
        &[stamp.event(boss_jobs::events::JOB_CREATED, json!(row))],
    )
    .await
    .unwrap();
    let mut review = Step::new(id, "task", boss_jobs::car::REVIEW, 0);
    review.spec_slug = Some("review".into());
    review.status = StepStatus::Completed;
    jobs.add_step_at(&review, t(NOW), &[]).await.unwrap();
    let mut release = Step::new(id, "task", "Release", 1);
    release.spec_slug = Some("release".into());
    release.status = StepStatus::Active;
    jobs.add_step_at(&release, t(NOW), &[]).await.unwrap();
    let original_head = if repair.is_some() { H2 } else { H1 };
    let mut gate = Step::new(id, "task", boss_jobs::car::GATE, 2);
    gate.spec_slug = Some("gate".to_owned());
    gate.status = StepStatus::Completed;
    gate.metadata = json!({"receipt":{"head":original_head, "verdict":"green"}});
    jobs.add_step_at(
        &gate,
        t(NOW),
        &[stamp.event(boss_jobs::events::STEP_UPDATED, json!(gate))],
    )
    .await
    .unwrap();
    let first_run = Uuid::new_v4();
    let first =
        json!({"actor":"agent-editor", "sha":original_head, "kind":"build", "run":first_run});
    let built = job(
        "agent-run",
        first_run,
        JobStatus::Closed,
        json!({"opened_by":"agent-editor","agent":"agent-editor"}),
    );
    jobs.create_job_at(&built, t(NOW), &[]).await.unwrap();
    let mut list = vec![first];
    let mut prior = Expected {
        present: false,
        value: Value::Null,
    };
    for latest in [None, repair]
        .into_iter()
        .take(if repair.is_some() { 2 } else { 1 })
    {
        if let Some(actor) = latest {
            prior = Expected {
                present: true,
                value: json!(list),
            };
            let repair_run = Uuid::new_v4();
            let repaired = job(
                "agent-run",
                repair_run,
                JobStatus::Closed,
                json!({"opened_by":actor,"agent":actor}),
            );
            jobs.create_job_at(&repaired, t(NOW), &[]).await.unwrap();
            list.push(json!({"actor":actor, "sha":H1, "kind":"repair", "run":repair_run}));
            let mut row = jobs.get_job(&id).await.unwrap().unwrap();
            row.metadata["regate_receipt"] = json!({"head":H1, "verdict":"green"});
            jobs.update_job_at(
                &row,
                row.status,
                t(NOW),
                &[stamp.event(boss_jobs::events::JOB_UPDATED, json!(row))],
            )
            .await
            .unwrap();
        }
        jobs.conditional_job_metadata_at(
            &id,
            &Command {
                contract_version: 1,
                idempotency_key: Uuid::new_v4(),
                expected: [(EDITORS.to_owned(), prior.clone())].into(),
                patch: [(EDITORS.to_owned(), json!(list))].into_iter().collect(),
                immutable_keys: Vec::new(),
                guarded_keys: Vec::new(),
                expected_step: None,
            },
            None,
            &stamp,
        )
        .await
        .unwrap();
    }
    record_a_release(jobs, car).await;
    car
}

#[tokio::test]
async fn agent_lift_requires_authenticated_editor_history_and_excludes_builders_and_repairers() {
    let agents = boss_jobs::agents::InMemoryAgents::new()
        .with_agent("agent-editor", ["editor@login.example"])
        .with_agent("agent-repairer", ["repair@login.example"])
        .with_agent("agent-independent", ["independent@login.example"]);
    let (app, jobs) = app_with_stop_actors(Arc::new(agents));
    let car = car_with_editor_history(jobs.as_ref(), Some("agent-repairer")).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "agent-departed").await;

    for alias in ["editor@login.example", "repair@login.example"] {
        let (status, body) = car_stop(&app, alias, car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(said(&body).contains("who built or repaired"), "{body}");
        assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&stop));
    }
    let (status, body) = car_stop(&app, "independent@login.example", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lifted"]["lifted_by"], "agent-independent");
}

#[tokio::test]
async fn the_editor_projection_alone_does_not_authorize_an_agent_lift() {
    let (app, jobs) = stop_app();
    let car = car_with_editor_history(jobs.as_ref(), None).await;
    let id = JobId::from_uuid(car);
    let mut row = jobs.get_job(&id).await.unwrap().unwrap();
    row.metadata["editors"][0]["actor"] = json!("agent-other");
    jobs.update_job_at(&row, row.status, t(NOW), &[])
        .await
        .unwrap();
    let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;
    let (status, body) = car_stop(&app, STRANGER, car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        said(&body).contains("complete corroborated build and repair history"),
        "{body}"
    );
    assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&stop));
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_does_not_offer_editor_history_before_the_car_and_step_events_drain() {
    let db = boss_testing::TestDb::new().await;
    let jobs = boss_jobs::postgres::PgJobs::new(db.pool.clone());
    let car = JobId::from_uuid(car_with_editor_history(&jobs, Some("agent-repairer")).await);
    let row = jobs.get_job(&car).await.unwrap().unwrap();
    let receipts = jobs
        .conditional_field_receipts(
            &car,
            "automation:rule:auto-park-on-gate-green",
            "editors",
            64,
        )
        .await
        .unwrap();
    assert_eq!(receipts.len(), 2);
    assert!(
        jobs.drained_events_for_job(&row, 128)
            .await
            .unwrap()
            .is_none()
    );

    let bus: Arc<dyn EventBus> = RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 500)
        .await
        .unwrap();
    let history = jobs
        .drained_events_for_job(&row, 128)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history[0].kind, boss_jobs::events::JOB_CREATED);
    assert!(
        history
            .iter()
            .any(|event| event.kind == boss_jobs::events::STEP_UPDATED
                && event.payload["metadata"]["release"]["sha"] == H1)
    );
}

/// The people roster as one test needs it to answer: who is active, and
/// who the platform owner is.
struct People {
    active: Result<Vec<&'static str>, &'static str>,
    /// The later reading: the owner, and who is active on that same page.
    owner: Result<Option<&'static str>, &'static str>,
    then_active: Vec<&'static str>,
}

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for People {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Err("the stop door does not ask who holds a role".into())
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        self.active
            .as_ref()
            .map(|active| active.contains(&id))
            .map_err(|why| why.to_string())
    }
    async fn platform_owner_and_whether_active(
        &self,
        id: &str,
    ) -> Result<Option<(String, bool)>, String> {
        self.owner
            .map(|owner| owner.map(|owner| (owner.to_owned(), self.then_active.contains(&id))))
            .map_err(str::to_owned)
    }
}

fn three_agents() -> Arc<dyn boss_jobs::agents::AgentsRegistry> {
    Arc::new(
        boss_jobs::agents::InMemoryAgents::new()
            .with_agent("agent-editor", ["editor@login.example"])
            .with_agent("agent-repairer", ["repair@login.example"])
            .with_agent("agent-independent", ["independent@login.example"]),
    )
}

/// A roster that did not answer, or answered with nobody, has not said the
/// placer left. An empty page is what a refused people read looks like, and
/// read as "gone" it would hand every stop to any registered agent.
#[tokio::test]
async fn a_placer_is_gone_only_when_the_roster_can_say_so() {
    let nobody = People {
        active: Ok(vec![]),
        owner: Ok(None),
        then_active: vec![],
    };
    let dark = People {
        active: Err("people is down"),
        owner: Err("people is down"),
        then_active: vec![],
    };
    let half = People {
        active: Ok(vec![DAVID]),
        owner: Err("people is down"),
        then_active: vec![],
    };
    for (roster, why) in [
        (None, "people roster is unavailable"),
        (Some(dark), "people roster could not be read"),
        (Some(half), "platform owner could not be read"),
        (Some(nobody), "names no active platform owner"),
    ] {
        let roster = roster.map(|roster| Arc::new(roster) as Arc<_>);
        let (app, jobs) = app_with_race_and_roster(
            Some(three_agents()),
            Arc::new(std::sync::Mutex::new(None)),
            roster,
        );
        let car = car_with_editor_history(jobs.as_ref(), Some("agent-repairer")).await;
        let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;
        let events = jobs.recorded_events().len();
        let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{why}: {body}");
        assert!(said(&body).contains(why), "{why}: {body}");
        assert_eq!(stop_on(&jobs, car).await, Some(stop), "{why}");
        assert_eq!(jobs.recorded_events().len(), events, "{why}");
    }
}

/// A roster that answers with nobody and then, a moment later, with
/// everybody never said the placer left: the placer is judged on the same
/// page as the owner (backlog 0c35b081).
#[tokio::test]
async fn a_placer_missing_from_one_reading_only_is_still_here() {
    let roster = People {
        active: Ok(vec![]),
        owner: Ok(Some(DAVID)),
        then_active: vec![DAVID, "emp-present"],
    };
    let (app, jobs) = app_with_race_and_roster(
        Some(three_agents()),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(roster)),
    );
    let car = car_with_editor_history(jobs.as_ref(), Some("agent-repairer")).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "emp-present").await;
    let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("placer is still registered"), "{body}");
    assert_eq!(stop_on(&jobs, car).await, Some(stop));
}

/// An agent the record cannot clear lifts nothing, whichever part of the
/// record names it or falls short of the released head.
#[tokio::test]
async fn an_agent_the_cars_record_cannot_clear_does_not_lift_a_departed_stop() {
    let mine = Uuid::from_u128(0xab60);
    let missing = Uuid::from_u128(0xab61);
    let incomplete = "complete corroborated build and repair history";
    let edited = "who built or repaired";
    for (mark, why) in [
        (json!({"editors": null}), incomplete),
        (json!({"editors": []}), incomplete),
        (json!({"built_by": "independent@login.example"}), edited),
        (json!({"built_by": "someone@login.example"}), incomplete),
        (json!({"built_by": 7}), incomplete),
        (json!({"agent_run": mine}), edited),
        (json!({"agent_run": missing}), incomplete),
    ] {
        let (app, jobs) = app_with_stop_actors(three_agents());
        let run = json!({"opened_by":"agent-independent", "agent":"agent-independent"});
        let run = job("agent-run", mine, JobStatus::Closed, run);
        jobs.create_job_at(&run, t(NOW), &[]).await.unwrap();
        let car = car_with_editor_history(jobs.as_ref(), Some("agent-repairer")).await;
        let id = JobId::from_uuid(car);
        let mut row = jobs.get_job(&id).await.unwrap().unwrap();
        for (key, value) in mark.as_object().unwrap() {
            row.metadata[key] = value.clone();
        }
        jobs.update_job_at(&row, row.status, t(NOW), &[])
            .await
            .unwrap();
        let stop = seed_departed_stop(jobs.as_ref(), car, "agent-departed").await;
        let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{mark}: {body}");
        assert!(said(&body).contains(why), "{mark}: {body}");
        assert_eq!(stop_on(&jobs, car).await.as_ref(), Some(&stop), "{mark}");
        let (status, body) = car_stop(&app, DAVID, car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::OK, "the owner still may: {body}");
    }

    // A release at a head the editor list does not end at.
    let (app, jobs) = app_with_stop_actors(three_agents());
    let car = car_with_editor_history(jobs.as_ref(), None).await;
    let release = json!({"release": {"sha":H2, "review":Uuid::from_u128(9), "verdict":"release"}});
    merge(&jobs, &release_row(&jobs, car).await.id, release).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "agent-departed").await;
    let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains(incomplete), "{body}");
}

/// The editor list agrees with itself, and something else on the record
/// says otherwise: a green at a head it never listed, a run whose signer is
/// not the editor it is listed for, or the gate's own receipt of the list,
/// which a list rewritten to name another agent and that agent's run is not.
#[tokio::test]
async fn an_editor_list_the_log_contradicts_clears_no_agent() {
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("rule:auto-park-on-gate-green"),
    );
    for contradicted_by in ["a green", "a signer", "a receipt"] {
        let (app, jobs) = app_with_stop_actors(three_agents());
        let car = car_with_editor_history(jobs.as_ref(), None).await;
        let mut row = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
        if contradicted_by == "a green" {
            let mut repaired = json!(row);
            repaired["metadata"]["regate_receipt"] = json!({"head":H2, "verdict":"green"});
            let event = stamp.event(boss_jobs::events::JOB_UPDATED, repaired);
            jobs.update_job_at(&row, row.status, t(NOW), &[event])
                .await
                .unwrap();
        } else if contradicted_by == "a receipt" {
            let run = Uuid::new_v4();
            let theirs = json!({"opened_by":"agent-repairer", "agent":"agent-repairer"});
            let theirs = job("agent-run", run, JobStatus::Closed, theirs);
            jobs.create_job_at(&theirs, t(NOW), &[]).await.unwrap();
            row.metadata["editors"][0]["actor"] = json!("agent-repairer");
            row.metadata["editors"][0]["run"] = json!(run);
            row.metadata["built_by"] = json!("agent-repairer");
            jobs.update_job_at(&row, row.status, t(NOW), &[])
                .await
                .unwrap();
        } else {
            let run = row.metadata["editors"][0]["run"].as_str().unwrap();
            let run = JobId::from_uuid(run.parse().unwrap());
            let mut run = jobs.get_job(&run).await.unwrap().unwrap();
            run.metadata["opened_by"] = json!("agent-independent");
            jobs.update_job_at(&run, run.status, t(NOW), &[])
                .await
                .unwrap();
        }
        let stop = seed_departed_stop(jobs.as_ref(), car, "agent-departed").await;
        let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{contradicted_by}: {body}");
        let why = "complete corroborated build and repair history";
        assert!(said(&body).contains(why), "{contradicted_by}: {body}");
        assert_eq!(stop_on(&jobs, car).await, Some(stop), "{contradicted_by}");
    }
}

/// Rule 1 for a stop recorded under another of its placer's names.
#[tokio::test]
async fn a_stop_recorded_under_an_alias_is_its_placers_to_lift() {
    let (app, jobs) = app_with_stop_actors(three_agents());
    let car = released_car(&app, &jobs, 2151, json!({})).await;
    let stop = seed_departed_stop(jobs.as_ref(), car, "editor@login.example").await;
    let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("placer is still registered"), "{body}");
    let (status, body) = car_stop(&app, "agent-editor", car, lift_stop(&stop)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lifted"]["by"], "editor@login.example");
}

/// Everything the lifter was judged on is in the write's fence: any of it
/// that moves after the read leaves the stop standing.
#[tokio::test]
async fn a_lift_is_not_written_when_what_it_judged_has_moved() {
    for (key, value) in [
        ("editors", json!([{"actor":"agent-independent"}])),
        ("built_by", json!("agent-independent")),
        ("agent_run", json!(Uuid::from_u128(5))),
        ("regate_receipt", json!({"head":H2, "verdict":"green"})),
        ("operator_stop_lifted", json!({"id":"another lift"})),
        ("operator_stop", json!({"id":"another stop"})),
    ] {
        let (app, jobs) = stop_app();
        let car = car_with_editor_history(jobs.as_ref(), None).await;
        let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;
        let moved = value.clone();
        jobs.change_job_after_next_read(&JobId::from_uuid(car), move |row| {
            row.metadata[key] = moved;
        });
        let (status, body) = car_stop(&app, DAVID, car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {body}");
        assert!(
            said(&body).contains("changed before the write"),
            "{key}: {body}"
        );
        let row = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
        assert_eq!(row.metadata[key], value, "{key}");
        assert!(row.metadata.get("operator_stop").is_some(), "{key}");
    }
}

/// The three rules through the real door on PostgreSQL: who places, who is
/// refused, who lifts, and the record the lift leaves.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_judges_and_records_a_lift_as_the_in_memory_store_does() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::postgres::PgJobs::new(db.pool.clone()));
    let app = postgres_app(jobs.clone(), three_agents(), Some(Arc::new(StopRoster)));
    let row = async |car| jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();

    // Rule 3, then rule 1: placed under one registered name, lifted by another.
    let car = car_with_editor_history(jobs.as_ref(), None).await;
    let (status, body) = car_stop(&app, "agent-unregistered", car, place()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(row(car).await.metadata.get("operator_stop").is_none());
    let (status, placed) = car_stop(&app, "editor@login.example", car, place()).await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    assert_eq!(placed["stop"]["by"], "agent-editor");
    let (status, body) = car_stop(&app, DAVID, car, lift_stop(&placed["stop"])).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(said(&body).contains("placer is still registered"), "{body}");
    let (status, body) = car_stop(&app, "agent-editor", car, lift_stop(&placed["stop"])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(row(car).await.metadata.get("operator_stop").is_none());

    // Rule 2, for the platform owner and for an agent the record clears.
    for (who, id) in [
        (DAVID, DAVID),
        ("independent@login.example", "agent-independent"),
    ] {
        let car = car_with_editor_history(jobs.as_ref(), Some("agent-repairer")).await;
        let stop = seed_departed_stop(jobs.as_ref(), car, "emp-departed").await;
        let (status, body) = car_stop(&app, "agent-independent", car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "undrained: {body}");
        let bus: Arc<dyn EventBus> = RecordingEventBus::new();
        boss_events::outbox::drain_outbox_once(&db.pool, &bus, 500)
            .await
            .unwrap();
        for editor in ["agent-editor", "agent-repairer"] {
            let (status, body) = car_stop(&app, editor, car, lift_stop(&stop)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{editor}: {body}");
            assert!(said(&body).contains("who built or repaired"), "{body}");
        }
        let silent = json!({"action":"lift", "stop":stop["id"]});
        let (status, body) = car_stop(&app, who, car, silent).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(row(car).await.metadata["operator_stop"], stop);

        let (status, body) = car_stop(&app, who, car, lift_stop(&stop)).await;
        assert_eq!(status, StatusCode::OK, "{who}: {body}");
        let metadata = row(car).await.metadata;
        assert!(metadata.get("operator_stop").is_none());
        assert_eq!(
            metadata["operator_stop_lifted"],
            json!({"id":stop["id"], "by":"emp-departed", "reason":"preserve this",
                   "lifted_by":id, "lift_reason":"The check has passed"})
        );
    }
}

/// The first look refuses before anything is written. Without it the second
/// answers the same status, over a stop the collected car then carries.
#[tokio::test]
async fn a_car_a_train_already_collected_takes_no_stop() {
    let (app, jobs) = stop_app();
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
    let (app, jobs) = stop_app();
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
    let (app, jobs) = stop_app();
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
