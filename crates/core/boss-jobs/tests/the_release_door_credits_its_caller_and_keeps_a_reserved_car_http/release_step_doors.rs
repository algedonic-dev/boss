//! A car pinned to a protocol with its own `release` step, through the
//! doors a caller has (backlog 74515a2c, reviews cb7b2fa7 F2 and 7837c8b1
//! A1-A3). Every answer is the router's and every fact is read back from
//! the store. The two reviews' mutants each passed the tests that stood
//! before this file, because nothing drove `POST /release` on such a car.
use super::*;
use boss_core::job::Step;

#[path = "car_stop_guards.rs"]
mod car_stop_guards;

const H2: &str = "2222222222222222222222222222222222222222";
const RELEASER: &str = "emp-releaser";
const STRANGER: &str = "agent-stranger";
const REVIEWER: &str = "agent-reviewer";

fn stop_app() -> (Router, Arc<InMemoryJobs>) {
    let agents = boss_jobs::agents::InMemoryAgents::new().with_agent(STRANGER, [] as [&str; 0]);
    app_with_stop_actors(Arc::new(agents))
}

fn app_with_stop_actors(
    agents: Arc<dyn boss_jobs::agents::AgentsRegistry>,
) -> (Router, Arc<InMemoryJobs>) {
    app_with_race_and_roster(
        Some(agents),
        Arc::new(std::sync::Mutex::new(None)),
        Some(Arc::new(StopRoster)),
    )
}

struct StopRoster;

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for StopRoster {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(vec!["emp-david".into(), RELEASER.into()])
    }

    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(matches!(id, "emp-david" | RELEASER))
    }

    async fn platform_owner_and_whether_active(
        &self,
        id: &str,
    ) -> Result<Option<(String, bool)>, String> {
        Ok(Some((
            "emp-david".into(),
            self.is_active_employee(id).await?,
        )))
    }
}

fn lift_stop(stop: &Value) -> Value {
    json!({"action":"lift", "stop": stop["id"], "reason":"The check has passed"})
}

async fn car_stop(app: &Router, actor: &str, car: Uuid, body: Value) -> (StatusCode, Value) {
    car_stop_as(app, &caller(actor), car, body).await
}

async fn car_stop_as(app: &Router, who: &str, car: Uuid, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("/api/jobs/{car}/operator-stop"))
                .header("x-boss-user", who)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into()));
    (status, value)
}

#[tokio::test]
async fn car_operator_stop_and_its_lift_keep_the_release() {
    let (app, jobs) = stop_app();
    let (car, review) = phased_car(&jobs, 2120, json!({"releaser": RELEASER}), RELEASER).await;
    assert_eq!(
        release(&app, &caller(RELEASER), car, ask(review)).await.0,
        StatusCode::OK,
    );
    let before = release_row(&jobs, car).await;
    let operator = "emp-david";
    let (status, receipt) = car_stop(
        &app,
        operator,
        car,
        json!({"action":"place", "reason":"Wait for the operator"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert!(Uuid::parse_str(receipt["event_id"].as_str().unwrap()).is_ok());
    let stop = &receipt["stop"];
    assert_eq!(stop["by"], operator);
    assert_eq!(stop["reason"], "Wait for the operator");
    let car_id = JobId::from_uuid(car);
    assert_eq!(
        &jobs.get_job(&car_id).await.unwrap().unwrap().metadata["operator_stop"],
        stop
    );
    assert_eq!(release_row(&jobs, car).await.metadata, before.metadata);
    let stopped = jobs.get_job(&car_id).await.unwrap().unwrap();
    let mut packet = json!(stopped);
    packet["steps"] = json!(jobs.list_steps(&car_id).await.unwrap());
    assert_eq!(
        boss_jobs::car_release::boards_on_its_release(&packet, H1).unwrap_err(),
        "car is stopped by an operator (emp-david): Wait for the operator"
    );

    let lift = lift_stop(stop);
    assert_eq!(
        car_stop(&app, STRANGER, car, lift.clone()).await.0,
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        car_stop(&app, RELEASER, car, lift.clone()).await.0,
        StatusCode::FORBIDDEN,
    );
    assert_eq!(car_stop(&app, operator, car, lift).await.0, StatusCode::OK);
    assert!(
        jobs.get_job(&car_id)
            .await
            .unwrap()
            .unwrap()
            .metadata
            .get("operator_stop")
            .is_none()
    );
    let lifted = jobs.get_job(&car_id).await.unwrap().unwrap();
    assert_eq!(
        lifted.metadata["operator_stop_lifted"],
        json!({
            "id": stop["id"], "by": operator, "reason": "Wait for the operator",
            "lifted_by": operator, "lift_reason": "The check has passed",
        })
    );
    assert_eq!(release_row(&jobs, car).await.metadata, before.metadata);
}

#[tokio::test]
async fn car_operator_stop_refuses_legacy_and_collected_cars() {
    let (app, jobs) = stop_app();
    let (legacy, _) = held_car(&jobs, 2121, json!({})).await;
    let place = json!({"action":"place", "reason":"Wait for the operator"});
    let (status, body) = car_stop(&app, "emp-david", legacy, place.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.as_str().unwrap().contains("boss hold"));

    let (car, review) = phased_car(&jobs, 2122, json!({}), RELEASER).await;
    assert_eq!(
        release(&app, &caller(RELEASER), car, ask(review)).await.0,
        StatusCode::OK
    );
    let train = Uuid::from_u128(0xab21);
    jobs.create_job_at(
        &job(
            "pr-train",
            train,
            JobStatus::Open,
            json!({"boarded_jobs":[car]}),
        ),
        t(NOW),
        &[],
    )
    .await
    .unwrap();
    let (status, body) = car_stop(&app, "emp-david", car, place).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.as_str().unwrap().contains(&train.to_string()));
    assert!(
        jobs.get_job(&JobId::from_uuid(car))
            .await
            .unwrap()
            .unwrap()
            .metadata
            .get("operator_stop")
            .is_none()
    );
}

#[tokio::test]
async fn an_older_judged_car_stop_lift_keeps_a_later_stop() {
    let (app, jobs) = stop_app();
    let (car, review) = phased_car(&jobs, 2123, json!({}), RELEASER).await;
    assert_eq!(
        release(&app, &caller(RELEASER), car, ask(review)).await.0,
        StatusCode::OK
    );
    let operator = "emp-david";
    let place = json!({"action":"place", "reason":"Wait for the operator"});
    let (status, first) = car_stop(&app, operator, car, place.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let lift = lift_stop(&first["stop"]);
    assert_eq!(
        car_stop(&app, &format!("rule:{RULE}"), car, lift.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        car_stop(&app, operator, car, place.clone()).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        car_stop(&app, operator, car, lift.clone()).await.0,
        StatusCode::OK
    );
    let (status, second) = car_stop(&app, operator, car, place).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_ne!(first["stop"]["id"], second["stop"]["id"]);
    assert_eq!(
        car_stop(&app, operator, car, lift).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        jobs.get_job(&JobId::from_uuid(car))
            .await
            .unwrap()
            .unwrap()
            .metadata["operator_stop"],
        second["stop"]
    );
}

/// [`held_car`] with its review completed and the hold on a `release` step
/// held by `holder`. `mark` is merged onto that step.
async fn phased_car(jobs: &InMemoryJobs, n: u128, mark: Value, holder: &str) -> (Uuid, Uuid) {
    phased_car_reviewed(jobs, n, json!({}), mark, holder).await
}

/// [`phased_car`] with `reviewed` merged onto its review step first: a
/// finished step takes no metadata.
async fn phased_car_reviewed(
    jobs: &InMemoryJobs,
    n: u128,
    reviewed: Value,
    mark: Value,
    holder: &str,
) -> (Uuid, Uuid) {
    let (car, run) = held_car(jobs, n, reviewed).await;
    let mut review = review_row(jobs, car).await;
    let mut md = json!({"hold": HOLD, "hold_sha": H1,
                        "eligibility": ["not-latest-editor", "not-the-reviewer"]});
    for (key, value) in mark.as_object().unwrap() {
        md[key] = value.clone();
    }
    let mut step = Step::new(JobId::from_uuid(car), "task", "release", 1);
    step.spec_slug = Some("release".into());
    step.status = StepStatus::Active;
    step.assignee_id = Some(holder.into());
    step.metadata = md;
    jobs.add_step_at(&step, t(NOW), &[]).await.unwrap();

    let lift = json!({"hold": null});
    merge(jobs, &review.id, lift).await;
    review = review_row(jobs, car).await;
    review.status = StepStatus::Completed;
    jobs.update_step_at(&review, t(NOW), &[]).await.unwrap();

    let mut reviewer = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
    reviewer.metadata["packet"] = json!(car.to_string());
    reviewer.metadata["step"] = json!("review");
    jobs.update_job_at(&reviewer, reviewer.status, t(NOW), &[])
        .await
        .unwrap();
    (car, run)
}

async fn merge(jobs: &InMemoryJobs, step: &StepId, patch: Value) {
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("fixture".into()),
    );
    jobs.merge_step_metadata_at(step, patch.as_object().unwrap(), &stamp)
        .await
        .unwrap();
}

async fn row(jobs: &InMemoryJobs, car: Uuid, slug: &str) -> Step {
    jobs.list_steps(&JobId::from_uuid(car))
        .await
        .unwrap()
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some(slug))
        .unwrap()
}

async fn review_row(jobs: &InMemoryJobs, car: Uuid) -> Step {
    row(jobs, car, "review").await
}

async fn release_row(jobs: &InMemoryJobs, car: Uuid) -> Step {
    row(jobs, car, "release").await
}

async fn pending_transfer(jobs: &impl JobsRepository, n: u128) -> (Uuid, Uuid) {
    pending_transfer_with_review(
        jobs,
        n,
        json!({"operator_stop": true, "releaser":"emp-david"}),
        &[],
    )
    .await
}

async fn pending_transfer_with_review(
    jobs: &impl JobsRepository,
    n: u128,
    review_metadata: Value,
    review_sign_offs: &[&str],
) -> (Uuid, Uuid) {
    let (car, run) = held_car_at(jobs, n, review_metadata, review_sign_offs).await;
    let mut release = Step::new(JobId::from_uuid(car), "task", "release", 1);
    release.spec_slug = Some("release".into());
    release.status = StepStatus::Pending;
    release.metadata = json!({"eligibility": ["not-latest-editor", "not-the-reviewer"]});
    jobs.add_step_at(&release, t(NOW), &[]).await.unwrap();
    let mut car_row = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
    car_row.metadata["regate_receipt"] = json!({"verdict":"green","head":H1});
    jobs.update_job_at(&car_row, car_row.status, t(NOW), &[])
        .await
        .unwrap();
    let mut run_row = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
    run_row.metadata["packet"] = json!(car.to_string());
    run_row.metadata["step"] = json!("review");
    jobs.update_job_at(&run_row, run_row.status, t(NOW), &[])
        .await
        .unwrap();
    (car, run)
}

async fn transfer(
    app: &Router,
    car: Uuid,
    run: Uuid,
    actor: &str,
    verified: bool,
) -> (StatusCode, Value) {
    use boss_core::machine_gate::{self, MachineGate, Mode, Reading, Slots};
    const TOKEN: &str = "fixture-review-transfer";
    let gate = MachineGate::new(
        "jobs",
        &[],
        Reading::new(Mode::Report, Slots::new(Some(TOKEN.into()), None, None)),
    );
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/jobs/{car}/review-transfer"))
        .header("x-boss-user", caller(actor))
        .header("content-type", "application/json");
    if verified {
        request = request.header(boss_core::machine_token::HEADER, TOKEN);
    }
    let response = machine_gate::gated(app.clone(), Arc::new(gate))
        .oneshot(
            request
                .body(Body::from(json!({"review":run}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
    )
}

#[tokio::test]
async fn the_station_moves_both_phase_rows_without_spending_the_reservation() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer(jobs.as_ref(), 2450).await;
    let actor = format!("rule:{RULE}");
    let (status, body) = release(&app, &caller("emp-david"), car, ask(run)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    for (actor, verified) in [(actor.as_str(), false), ("emp-david", true)] {
        let (status, body) = transfer(&app, car, run, actor, verified).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let (status, body) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let review = review_row(&jobs, car).await;
    assert_eq!(review.status, StepStatus::Completed);
    assert_eq!(review.metadata["agent_run"], run.to_string());
    assert_eq!(review.metadata["hold_sha"], H1);
    let release = release_row(&jobs, car).await;
    assert_eq!(release.status, StepStatus::Ready);
    assert_eq!(release.metadata["hold_sha"], H1);
    assert_eq!(release.assignee_id, None);
    for (key, expected) in [
        ("hold", json!(HOLD)),
        ("operator_stop", json!(true)),
        ("releaser", json!("emp-david")),
    ] {
        assert!(review.metadata.get(key).is_none(), "{key}");
        assert_eq!(release.metadata[key], expected);
    }
    assert!(release.metadata.get("release").is_none());
    assert_transfer_ready_age(jobs.as_ref(), &release, review.completed_at.unwrap()).await;
    let events = jobs.recorded_events().len();
    let (status, replay) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["receipt"], body["receipt"]);
    assert_eq!(jobs.recorded_events().len(), events);
    let mut edited_release = release;
    edited_release.title.push_str(" after the transfer");
    jobs.update_step_at(
        &edited_release,
        review.completed_at.unwrap() + chrono::TimeDelta::seconds(1),
        &[],
    )
    .await
    .unwrap();
    assert_transfer_ready_age(jobs.as_ref(), &edited_release, review.completed_at.unwrap()).await;
}

async fn assert_transfer_ready_age(
    jobs: &impl JobsRepository,
    release: &Step,
    expected: chrono::DateTime<chrono::Utc>,
) {
    let queue = jobs
        .queue_age(&boss_jobs::port::JobScope::All)
        .await
        .unwrap();
    let age = queue.iter().find(|row| row.step_id == release.id).unwrap();
    assert!(age.exact, "Release must have its own ready timestamp");
    assert_eq!(age.since.timestamp_micros(), expected.timestamp_micros());
}

/// F7 of review 047a657c (backlog 74515a2c): the transfer completes
/// Review, so every step its pinned protocol readies on that completion
/// is owed the same promotion an ordinary step write gives it. Until this
/// car the transfer wrote Review and Release alone and left such a step
/// pending until some later write on the packet happened to run the
/// readiness pass. The shape tested: a third step, `board`, whose
/// `ready_when` is `steps.review.done`, beside phased_spec's two.
#[tokio::test]
async fn the_transfer_readies_every_step_its_review_completion_readies() {
    let mut spec = phased_spec();
    spec.steps.push(boss_jobs::StepSpec {
        title: "board".into(),
        kind: "task".into(),
        ready_when: "steps.review.done".into(),
        title_template: "board".into(),
        ..Default::default()
    });
    let (app, jobs) = app_with_protocol(spec);
    let (car, run) = pending_transfer(jobs.as_ref(), 2470).await;
    let mut board = Step::new(JobId::from_uuid(car), "task", "board", 2);
    board.spec_slug = Some("board".into());
    board.status = StepStatus::Pending;
    jobs.add_step_at(&board, t(NOW), &[]).await.unwrap();
    assert_eq!(row(&jobs, car, "board").await.status, StepStatus::Pending);

    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(review_row(&jobs, car).await.status, StepStatus::Completed);
    assert_eq!(release_row(&jobs, car).await.status, StepStatus::Ready);
    assert_eq!(row(&jobs, car, "board").await.status, StepStatus::Ready);
    let board_ready = |jobs: &InMemoryJobs| {
        jobs.recorded_events()
            .iter()
            .filter(|event| {
                event.kind == "step.ready.task" && event.payload["step_id"] == board.id.to_string()
            })
            .count()
    };
    assert_eq!(board_ready(&jobs), 1, "board's ready marker is recorded");

    // A settle the first answer lost is run again by a redelivery, the
    // way a re-sent step write settles (backlog 17bf6f3e): the receipt
    // replays and the step the completion readies is promoted.
    let mut lost = row(&jobs, car, "board").await;
    lost.status = StepStatus::Pending;
    jobs.update_step_at(&lost, t(NOW), &[]).await.unwrap();
    let (status, replay) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["receipt"], body["receipt"]);
    assert_eq!(row(&jobs, car, "board").await.status, StepStatus::Ready);
    assert_eq!(board_ready(&jobs), 2);
}

async fn prior_review_blocker(jobs: &impl JobsRepository, car: Uuid, prior: Uuid) {
    jobs.create_job_at(
        &job(
            "agent-run",
            prior,
            JobStatus::Closed,
            json!({"agent": "agent-prior", "packet": car, "step": "review", "review": {
                "car": car, "branch": "feat/old-name", "reviewed_sha": H2,
                "verdict": "changes", "at": "2026-10-18T10:00:00Z",
                "findings_protocol": "carry-blockers-v1", "findings_items": [{
                    "id": "F1", "severity": "blocking", "claim": "Keep the earlier brake",
                    "reproduce": "Read the held review"
                }]
            }}),
        ),
        t(NOW),
        &[],
    )
    .await
    .unwrap();
}

async fn answer_prior(jobs: &impl JobsRepository, run: Uuid, prior: Uuid) {
    let mut candidate = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
    candidate.metadata["review"]["findings_prior"] = json!([{
        "review_run": prior, "id": "F1", "status": "resolved", "note": "Checked the held review"
    }]);
    jobs.update_job_at(&candidate, candidate.status, t(NOW), &[])
        .await
        .unwrap();
}

#[tokio::test]
async fn the_station_carries_prior_blockers_before_transferring_review() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer(jobs.as_ref(), 2460).await;
    let prior = Uuid::from_u128(0x7ca0);
    prior_review_blocker(jobs.as_ref(), car, prior).await;
    let review = review_row(&jobs, car).await;
    let release = release_row(&jobs, car).await;
    let events = jobs.recorded_events().len();
    let actor = format!("rule:{RULE}");

    let (status, body) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.as_str().unwrap().contains(&prior.to_string()),
        "{body}"
    );
    assert!(body.as_str().unwrap().contains("F1"), "{body}");
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, release);
    assert_eq!(jobs.recorded_events().len(), events);

    answer_prior(jobs.as_ref(), run, prior).await;
    let (status, body) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(review_row(&jobs, car).await.status, StepStatus::Completed);
    assert_eq!(release_row(&jobs, car).await.status, StepStatus::Ready);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_transfer_judges_the_original_verdict_over_its_projection() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::postgres::PgJobs::new(db.pool.clone()));
    let app = postgres_transfer_app(jobs.clone());
    let (car, run) = pending_transfer(jobs.as_ref(), 2461).await;
    let prior = Uuid::from_u128(0x7ca1);
    prior_review_blocker(jobs.as_ref(), car, prior).await;
    let prior_id = JobId::from_uuid(prior);
    let mut prior_row = jobs.get_job(&prior_id).await.unwrap().unwrap();
    let mut building = Step::new(prior_id, "task", "Building", 0);
    building.spec_slug = Some("building".into());
    building.status = StepStatus::Active;
    jobs.add_step_at(&building, t(NOW), &[]).await.unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("fixture-prior-verdict"),
    )
    .with_timestamp("2026-10-18T10:00:00Z".parse().unwrap());
    let original = jobs
        .record_step_metadata_at(
            &building.id,
            boss_jobs::car_release::ORIGINAL_VERDICT_KEY,
            &prior_row.metadata["review"],
            &stamp,
        )
        .await
        .unwrap();
    assert!(matches!(
        original,
        boss_jobs::first_record::FirstRecordResult::Recorded(_)
    ));
    prior_row.metadata["review"]
        .as_object_mut()
        .unwrap()
        .remove("findings_items");
    jobs.update_job_at(&prior_row, prior_row.status, t(NOW), &[])
        .await
        .unwrap();
    let car_id = JobId::from_uuid(car);
    let before = jobs.list_steps(&car_id).await.unwrap();
    let actor = format!("rule:{RULE}");

    let (status, body) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.as_str().unwrap().contains(&prior.to_string()),
        "{body}"
    );
    assert!(body.as_str().unwrap().contains("F1"), "{body}");
    assert_eq!(jobs.list_steps(&car_id).await.unwrap(), before);

    answer_prior(jobs.as_ref(), run, prior).await;
    let (status, body) = transfer(&app, car, run, &actor, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = jobs.list_steps(&car_id).await.unwrap();
    assert_eq!(after[0].status, StepStatus::Completed);
    assert_eq!(after[1].status, StepStatus::Ready);
}

#[tokio::test]
async fn a_new_head_hold_stop_or_reservation_changes_the_station_judgment() {
    for patch in [
        json!({"hold_sha": H2}),
        json!({"hold": "a new operator hold"}),
        json!({"operator_stop": {"reason": "new instruction"}}),
        json!({"releaser": "emp-another"}),
    ] {
        let race = Arc::new(std::sync::Mutex::new(None));
        let (app, jobs) =
            app_with_race_patch(Some(no_aliases()), race.clone(), patch.clone(), None, None);
        let (car, run) = pending_transfer(jobs.as_ref(), 2453).await;
        let review = review_row(&jobs, car).await;
        let destination = release_row(&jobs, car).await;
        *race.lock().unwrap() = Some(review.id);
        let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let after = review_row(&jobs, car).await;
        assert_eq!(after.status, StepStatus::Active);
        for (key, value) in patch.as_object().unwrap() {
            assert_eq!(&after.metadata[key], value);
        }
        assert!(after.metadata.get("review_transfer").is_none());
        assert_eq!(release_row(&jobs, car).await, destination);
    }
}

#[tokio::test]
async fn ordinary_step_writers_cannot_plant_a_transfer_receipt() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer(jobs.as_ref(), 2454).await;
    let review = review_row(&jobs, car).await;
    let destination = release_row(&jobs, car).await;
    let receipt = json!({"review": run, "release_step": destination.id, "head": H1});
    let evidence = json!({"review_transfer": receipt});
    let events = jobs.recorded_events().len();
    for (status, text) in [
        patch(&app, &review, "emp-david", evidence.clone()).await,
        complete_if(&app, &review, "emp-david", evidence).await,
        send(
            &app,
            "POST",
            format!("/api/jobs/{car}/steps/{}/metadata/records", review.id),
            "emp-david",
            json!({"key": "review_transfer", "value": receipt, "expected_absence": true}),
        )
        .await,
    ] {
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("station's transfer door"), "{text}");
    }
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, destination);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[tokio::test]
async fn an_unwritable_release_keeps_review_and_its_events_untouched() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer(jobs.as_ref(), 2451).await;
    let review = review_row(&jobs, car).await;
    let release = release_row(&jobs, car).await;
    jobs.fault_step_write(&release.id, boss_jobs::in_memory::StepWriteFault::Refused);
    let events = jobs.recorded_events().len();
    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, release);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[tokio::test]
async fn review_transfer_preserves_a_review_with_owed_sign_off() {
    let (app, jobs) = app();
    let (car, run) =
        pending_transfer_with_review(jobs.as_ref(), 2457, json!({}), &["platform-admin"]).await;
    let review = review_row(&jobs, car).await;
    assert_eq!(review.sign_offs_required, ["platform-admin"]);
    let release = release_row(&jobs, car).await;
    let events = jobs.recorded_events().len();

    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains("additional completion authority"),
        "{body}"
    );
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, release);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[tokio::test]
async fn review_transfer_preserves_both_phases_during_recovery_hold() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer(jobs.as_ref(), 2458).await;
    let mut packet = jobs.get_job(&JobId::from_uuid(car)).await.unwrap().unwrap();
    packet.metadata["held_days"] = json!(1);
    packet.metadata["recovered_at"] = json!(Utc::now().to_rfc3339());
    jobs.update_job_at(&packet, packet.status, t(NOW), &[])
        .await
        .unwrap();
    let review = review_row(&jobs, car).await;
    let release = release_row(&jobs, car).await;
    let events = jobs.recorded_events().len();

    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;

    assert!(!status.is_success(), "{body}");
    assert!(
        body.to_string().contains("recovery window runs until"),
        "{body}"
    );
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, release);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[cfg(feature = "postgres")]
fn postgres_transfer_app(jobs: Arc<boss_jobs::postgres::PgJobs>) -> Router {
    postgres_app(jobs, no_aliases(), None)
}

#[cfg(feature = "postgres")]
fn postgres_app(
    jobs: Arc<boss_jobs::postgres::PgJobs>,
    agents: Arc<dyn boss_jobs::agents::AgentsRegistry>,
    roster: Option<Arc<dyn boss_jobs::owner_resolution::RosterLookup>>,
) -> Router {
    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    let mut spec = phased_spec();
    spec.steps[1].ready_when = "steps.review.done".into();
    kinds.seed(spec).unwrap();
    let policy = FakePolicyClient::builder()
        .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
        .allow(
            "platform-admin",
            Action::Update,
            Resource::step(),
            Scope::All,
        )
        .build();
    let bus = RecordingEventBus::new();
    router(JobsApiState {
        kind_registry: Some(kinds),
        agents: Some(agents),
        roster,
        ..JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(policy),
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: t(NOW),
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        )
    })
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_commits_the_transfer_once_under_concurrent_redelivery() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::postgres::PgJobs::new(db.pool.clone()));
    let (car, run) = pending_transfer(jobs.as_ref(), 2452).await;
    let app = postgres_transfer_app(jobs.clone());
    let actor = format!("rule:{RULE}");
    let ((status, body), (racing_status, racing_body)) = tokio::join!(
        transfer(&app, car, run, &actor, true),
        transfer(&app, car, run, &actor, true)
    );
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(racing_status, StatusCode::OK, "{racing_body}");
    assert_eq!(body, racing_body);
    let rows = jobs.list_steps(&JobId::from_uuid(car)).await.unwrap();
    assert_eq!(rows[0].status, StepStatus::Completed);
    assert_eq!(rows[1].status, StepStatus::Ready);
    assert_eq!(rows[1].metadata["hold"], HOLD);
    assert_eq!(rows[1].metadata["operator_stop"], true);
    assert_eq!(rows[1].metadata["releaser"], "emp-david");
    assert_eq!(rows[0].metadata["review_transfer"], body["receipt"]);
    let expected = rows[0].completed_at.unwrap();
    assert_transfer_ready_age(jobs.as_ref(), &rows[1], expected).await;
    let mut edited_release = rows[1].clone();
    edited_release.title.push_str(" after the transfer");
    jobs.update_step_at(
        &edited_release,
        expected + chrono::TimeDelta::seconds(1),
        &[],
    )
    .await
    .unwrap();
    assert_transfer_ready_age(jobs.as_ref(), &edited_release, expected).await;
    let ready_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE kind = 'step.ready.task' AND payload->>'job_id' = $1",
    ).bind(car.to_string()).fetch_one(&db.pool).await.unwrap();
    assert_eq!(ready_events, 1);
}

#[tokio::test]
async fn a_review_with_unreadable_resource_claim_does_not_transfer() {
    let (app, jobs) = app();
    let (car, run) = pending_transfer_with_review(
        jobs.as_ref(),
        2455,
        json!({ (boss_jobs::flow_resources::TOKEN_KEY): {} }),
        &[],
    )
    .await;
    let review = review_row(&jobs, car).await;
    let destination = release_row(&jobs, car).await;
    let events = jobs.recorded_events().len();

    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(review_row(&jobs, car).await, review);
    assert_eq!(release_row(&jobs, car).await, destination);
    assert_eq!(jobs.recorded_events().len(), events);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_keeps_a_billed_review_and_its_allocation_on_conflict() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::postgres::PgJobs::new(db.pool.clone()));
    let (car, run) = pending_transfer(jobs.as_ref(), 2456).await;
    let mut before = jobs.list_steps(&JobId::from_uuid(car)).await.unwrap();
    let review = &mut before[0];
    let step_id = *review.id.inner().as_uuid();
    let claim = json!({"id": Uuid::new_v4(), "generation": 1, "holder": REVIEWER});
    review.metadata[boss_jobs::flow_resources::TOKEN_KEY] = claim.clone();
    sqlx::query("UPDATE steps SET metadata = $2 WHERE id = $1")
        .bind(step_id)
        .bind(&review.metadata)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO step_resource_claims (step_id, job_id, generation, holder, active, body)
         VALUES ($1, $2, 1, $3, true, $4)",
    )
    .bind(step_id)
    .bind(car)
    .bind(REVIEWER)
    .bind(&claim)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO step_resource_allocations (step_id, pool, amount) VALUES ($1, 'fixture-vcpu', 1)",
    )
    .bind(step_id)
    .execute(&db.pool)
    .await
    .unwrap();

    let app = postgres_transfer_app(jobs.clone());
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let (status, body) = transfer(&app, car, run, &format!("rule:{RULE}"), true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        jobs.list_steps(&JobId::from_uuid(car)).await.unwrap(),
        before
    );
    let holdings: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM step_resource_claims c
         JOIN step_resource_allocations a USING (step_id)
         WHERE c.step_id = $1 AND c.active AND a.pool = 'fixture-vcpu' AND a.amount = 1",
    )
    .bind(step_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(holdings, 1);
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, events);
}

async fn send(
    app: &Router,
    method: &str,
    uri: String,
    who: &str,
    body: Value,
) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-boss-user", caller(who))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn patch(app: &Router, step: &Step, who: &str, body: Value) -> (StatusCode, String) {
    let uri = format!("/api/jobs/{}/steps/{}/metadata", step.job_id, step.id);
    send(app, "PATCH", uri, who, body).await
}

async fn put_status(app: &Router, step: &Step, who: &str, to: &str) -> (StatusCode, String) {
    let uri = format!("/api/jobs/{}/steps/{}", step.job_id, step.id);
    send(app, "PUT", uri, who, json!({"status": to})).await
}

async fn complete_if(
    app: &Router,
    step: &Step,
    who: &str,
    evidence: Value,
) -> (StatusCode, String) {
    let uri = format!("/api/jobs/{}/steps/{}/complete-if", step.job_id, step.id);
    let body = json!({"operation_id": Uuid::new_v4(), "evidence": evidence,
                      "expected": {"status": "active", "assignee_id": step.assignee_id}});
    send(app, "POST", uri, who, body).await
}

fn forged() -> Value {
    json!({"sha": H1, "review": Uuid::nil().to_string(), "verdict": "release", "by": "emp-david"})
}

/// A refusal a person can act on names the car, what stands on the step
/// and the command (review 7837c8b1 A4).
fn assert_names_the_road(text: &str, branch: &str) {
    for said in [branch, "release step", HOLD, "boss release", "--review"] {
        assert!(text.contains(said), "the refusal must say {said:?}: {text}");
    }
}

#[tokio::test]
async fn the_release_door_records_the_release_and_only_then_the_step_completes() {
    for by_put in [true, false] {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, 2000, json!({"operator_stop": true}), RELEASER).await;
        let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let step = release_row(&jobs, car).await;
        assert!(boss_jobs::stranded::marked(&step.metadata, "hold").is_none());
        assert!(!boss_jobs::car::has_operator_stop(&step.metadata));
        assert_eq!(step.metadata["release"]["sha"], H1);
        assert_eq!(step.metadata["release"]["by"], RELEASER);
        assert!(review_md(&jobs, car).await.get("release").is_none());

        // A second ask says it is released already, not that the step is
        // not held (review cb7b2fa7 F4).
        let events = jobs.recorded_events().len();
        let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("already released"), "{text}");
        assert_eq!(jobs.recorded_events().len(), events);

        let (status, text) = if by_put {
            put_status(&app, &step, RELEASER, "completed").await
        } else {
            complete_if(&app, &step, RELEASER, json!({})).await
        };
        assert!(status.is_success(), "a released step completes: {text}");
        assert_eq!(release_row(&jobs, car).await.status, StepStatus::Completed);
    }
}

/// Each refusal the judge makes for this phase, asked over HTTP: the hold
/// stays, nothing is recorded and no event is written.
#[tokio::test]
async fn the_release_door_refuses_a_release_the_phase_does_not_allow() {
    let rule = format!("automation:rule:{RULE}");
    let cases = [
        (
            2100,
            "another actor holds the step",
            json!({}),
            RELEASER,
            "emp-other",
        ),
        (
            2101,
            "the reviewer holds the step",
            json!({}),
            REVIEWER,
            REVIEWER,
        ),
        (
            2102,
            "the latest editor holds it",
            json!({}),
            "builder@login.example",
            "builder@login.example",
        ),
        (
            2103,
            "reserved for someone else",
            json!({"releaser": "emp-david"}),
            RELEASER,
            RELEASER,
        ),
        (
            2104,
            "reserved for nobody readable",
            json!({"releaser": [RELEASER]}),
            RELEASER,
            RELEASER,
        ),
        (
            2105,
            "an automation over a STOP",
            json!({"operator_stop": true}),
            rule.as_str(),
            rule.as_str(),
        ),
        (
            2106,
            "the row lost a predicate",
            json!({"eligibility": ["not-latest-editor"]}),
            RELEASER,
            RELEASER,
        ),
        (
            2107,
            "the hold names another head",
            json!({"hold_sha": H2}),
            RELEASER,
            RELEASER,
        ),
        (
            2108,
            "nothing holds the step",
            json!({"hold": null}),
            RELEASER,
            RELEASER,
        ),
    ];
    for (n, name, mark, holder, by) in cases {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, n, mark, holder).await;
        let before = release_row(&jobs, car).await;
        let events = jobs.recorded_events().len();
        let (status, text) = release(&app, &caller(by), car, ask(run)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{name}: {text}");
        let after = release_row(&jobs, car).await;
        assert_eq!(after.metadata, before.metadata, "{name}");
        assert_eq!(jobs.recorded_events().len(), events, "{name}");
    }
    for status in [StepStatus::Ready, StepStatus::Pending] {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, 2120, json!({}), RELEASER).await;
        let mut step = release_row(&jobs, car).await;
        step.status = status;
        jobs.update_step_at(&step, t(NOW), &[]).await.unwrap();
        let (answer, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(answer, StatusCode::CONFLICT, "{status:?}: {text}");
        assert!(
            release_row(&jobs, car)
                .await
                .metadata
                .get("release")
                .is_none()
        );
    }
    // The run must be the completed review's own, opened on this car.
    for (key, value) in [
        ("packet", json!(Uuid::nil().to_string())),
        ("step", json!("landed-review")),
    ] {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, 2130, json!({}), RELEASER).await;
        let mut reviewer = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
        reviewer.metadata[key] = value;
        jobs.update_job_at(&reviewer, reviewer.status, t(NOW), &[])
            .await
            .unwrap();
        let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {text}");
        // Later checks refuse such a run too; this one names the reason.
        assert!(
            text.contains("the dispatched run of the car's completed review"),
            "{key}: {text}"
        );
        assert!(
            release_row(&jobs, car)
                .await
                .metadata
                .get("release")
                .is_none()
        );
    }
}

/// The verdict rule passes an agent's reservation on today's review step.
/// The separate phase gives it no such pass.
#[tokio::test]
async fn the_verdict_rule_does_not_pass_an_agents_reservation_on_the_release_step() {
    let actors =
        Arc::new(boss_jobs::agents::InMemoryAgents::new().with_agent("agent-codex", ["c@login"]));
    let (app, jobs) = app_with_actors(Some(actors));
    let rule = format!("automation:rule:{RULE}");
    let (car, run) = phased_car(&jobs, 2140, json!({"releaser": "agent-codex"}), &rule).await;
    let (status, text) = release(&app, &the_rule(), car, ask(run)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("reserved for agent-codex"), "{text}");
    assert!(text.contains("on its release step"), "F4: {text}");
}

/// THE ROW VERSION ALONE. The race writes a key no expectation names, so
/// only the version the door read can refuse the write.
#[tokio::test]
async fn a_release_is_refused_when_its_row_moved_in_a_key_no_expectation_names() {
    let race = Arc::new(std::sync::Mutex::new(None));
    let (app, jobs) = app_with_race_patch(
        Some(no_aliases()),
        race.clone(),
        json!({"noted": "the row moved"}),
        None,
        None,
    );
    let (car, run) = phased_car(&jobs, 2150, json!({}), RELEASER).await;
    *race.lock().unwrap() = Some(release_row(&jobs, car).await.id);
    let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
    assert!(race.lock().unwrap().is_none(), "the race ran");
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    let md = release_row(&jobs, car).await.metadata;
    assert_eq!(md["noted"], "the row moved");
    assert_still_held(&md);
}

#[tokio::test]
async fn no_ordinary_write_lifts_a_brake_or_records_a_release_on_the_release_step() {
    let marks = json!({"operator_stop": true, "releaser": "emp-david"});
    for who in [STRANGER, RELEASER, "emp-david", REVIEWER] {
        for body in [
            json!({"hold": null}),
            json!({"hold": " "}),
            json!({"operator_stop": null}),
            json!({"release": forged()}),
            json!({"release": null}),
            json!({"hold": "still held", "release": forged()}),
            json!({"hold": null, "operator_stop": null, "release": forged()}),
        ] {
            let (app, jobs) = app();
            let (car, _) = phased_car(&jobs, 2200, marks.clone(), RELEASER).await;
            let step = release_row(&jobs, car).await;
            let events = jobs.recorded_events().len();
            let (status, text) = patch(&app, &step, who, body.clone()).await;
            assert_eq!(status, StatusCode::CONFLICT, "{who} {body}: {text}");
            assert_names_the_road(&text, "feat/car-2200");
            let (status, text) = complete_if(&app, &step, who, body.clone()).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "complete-if {who} {body}: {text}"
            );
            assert_eq!(release_row(&jobs, car).await, step, "{who} {body}");
            assert_eq!(jobs.recorded_events().len(), events, "{who} {body}");
        }
    }
}

#[tokio::test]
async fn a_release_authority_key_is_never_an_immutable_first_record() {
    for key in ["release", "releaser", "hold", "hold_sha", "operator_stop"] {
        for slug in ["release", "review"] {
            let (app, jobs) = app();
            let car = if slug == "release" {
                phased_car(&jobs, 2210, json!({}), RELEASER).await.0
            } else {
                held_car(&jobs, 2210, json!({})).await.0
            };
            let step = row(&jobs, car, slug).await;
            let uri = format!("/api/jobs/{car}/steps/{}/metadata/records", step.id);
            let value = step.metadata.get(key).cloned().unwrap_or(json!("x"));
            let body = json!({"key": key, "value": value, "expected_absence": true});
            let (status, text) = send(&app, "POST", uri, STRANGER, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{slug} {key}: {text}");
            assert!(text.contains("feat/car-2210"), "{text}");
            assert_eq!(row(&jobs, car, slug).await.metadata, step.metadata);
        }
    }
}

/// The reservation is its owner's, read off the row being written, and a
/// STOP alone protects it as a hold does.
#[tokio::test]
async fn the_release_steps_reservation_is_moved_only_by_its_owner() {
    let held = json!({"releaser": "emp-david"});
    let stop_only = json!({"hold": null, "operator_stop": true, "releaser": "emp-david"});
    for (who, mark, to, moves) in [
        (STRANGER, &held, json!(null), false),
        (STRANGER, &held, json!(STRANGER), false),
        (RELEASER, &held, json!(null), false),
        (STRANGER, &stop_only, json!(null), false),
        (STRANGER, &stop_only, json!(STRANGER), false),
        ("emp-david", &held, json!(null), true),
        ("emp-david", &stop_only, json!(null), true),
    ] {
        let (app, jobs) = app();
        let (car, _) = phased_car(&jobs, 2220, mark.clone(), RELEASER).await;
        let step = release_row(&jobs, car).await;
        let (status, text) = patch(&app, &step, who, json!({"releaser": to})).await;
        assert_eq!(status.is_success(), moves, "{who} {mark} -> {to}: {text}");
        let after = release_row(&jobs, car).await.metadata;
        assert_eq!(after == step.metadata, !moves, "{who} {mark} -> {to}");
    }
}

/// A1 (review 7837c8b1): the step is held at H2 and the review read H1. A
/// stranger moved `hold_sha` back to H1 and the holder's release was then
/// granted at a head nobody reviewed for it.
#[tokio::test]
async fn the_head_a_release_hold_was_judged_at_does_not_move_under_it() {
    for to in [json!(H1), json!(null), json!("")] {
        for mark in [
            json!({"hold_sha": H2}),
            json!({"hold_sha": H2, "hold": null, "operator_stop": true}),
        ] {
            let (app, jobs) = app();
            let (car, run) = phased_car(&jobs, 2300, mark.clone(), RELEASER).await;
            let step = release_row(&jobs, car).await;
            for body in [
                json!({"hold_sha": to}),
                json!({"hold": HOLD, "hold_sha": to}),
            ] {
                let (status, text) = patch(&app, &step, STRANGER, body.clone()).await;
                assert_eq!(status, StatusCode::CONFLICT, "{mark} {body}: {text}");
                let (status, text) = complete_if(&app, &step, STRANGER, body.clone()).await;
                assert_eq!(status, StatusCode::CONFLICT, "{mark} {body}: {text}");
                assert_eq!(release_row(&jobs, car).await, step);
            }
            let (status, _) = release(&app, &caller(RELEASER), car, ask(run)).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "no release at an unreviewed head"
            );
        }
    }
    // An unbound hold is bound by nobody either, and a bare head is not
    // laid ahead of the hold it would bind.
    for mark in [
        json!({"hold_sha": null}),
        json!({"hold_sha": null, "hold": null}),
    ] {
        let (app, jobs) = app();
        let (car, _) = phased_car(&jobs, 2301, mark.clone(), RELEASER).await;
        let step = release_row(&jobs, car).await;
        let (status, text) = patch(&app, &step, STRANGER, json!({"hold_sha": H1})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{mark}: {text}");
    }
    // The hold's own writer places it and its head together, and a re-send
    // of the stored head changes nothing.
    let (app, jobs) = app();
    let (car, run) = phased_car(
        &jobs,
        2302,
        json!({"hold": null, "hold_sha": null}),
        RELEASER,
    )
    .await;
    let step = release_row(&jobs, car).await;
    let placed = json!({"hold": HOLD, "hold_sha": H1});
    for body in [placed.clone(), placed, json!({"hold_sha": H1})] {
        let (status, text) = patch(&app, &step, STRANGER, body).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    }
    let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
}

/// A2 (review 7837c8b1): a held, stopped, reserved Release step went to
/// `completed` with no release, by PUT (204) and by complete-if (200).
#[tokio::test]
async fn a_release_step_leaves_the_open_states_only_on_its_judged_release() {
    let released = |sha: &str| json!({"sha": sha, "review": Uuid::nil().to_string(), "verdict": "release", "by": RELEASER});
    for mark in [
        json!({"releaser": "emp-david", "operator_stop": true}),
        json!({}),
        json!({"hold": null}),
        json!({"hold": null, "operator_stop": true, "release": released(H1)}),
        json!({"release": released(H1)}),
        json!({"hold": null, "release": released(H2)}),
        json!({"hold": null, "hold_sha": null, "release": released(H1)}),
        json!({"hold": null, "release": true}),
        json!({"hold": null, "release": {"sha": H1}}),
    ] {
        for who in [STRANGER, RELEASER, "emp-david"] {
            let (app, jobs) = app();
            let (car, _) = phased_car(&jobs, 2400, mark.clone(), RELEASER).await;
            let step = release_row(&jobs, car).await;
            let events = jobs.recorded_events().len();
            for to in ["completed", "skipped"] {
                let (status, text) = put_status(&app, &step, who, to).await;
                assert_eq!(status, StatusCode::CONFLICT, "{who} {to} {mark}: {text}");
            }
            let (status, text) = put_status(&app, &step, who, "completed").await;
            assert_eq!(status, StatusCode::CONFLICT, "{text}");
            for said in ["feat/car-2400", "boss release"] {
                assert!(text.contains(said), "{said}: {text}");
            }
            let (status, text) = complete_if(&app, &step, who, json!({})).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "complete-if {who} {mark}: {text}"
            );
            assert_eq!(release_row(&jobs, car).await, step);
            assert_eq!(jobs.recorded_events().len(), events);
        }
    }
    // Evidence cannot hold the step in the act that completes it.
    let (app, jobs) = app();
    let mark = json!({"hold": null, "release": released(H1)});
    let (car, _) = phased_car(&jobs, 2401, mark, RELEASER).await;
    let step = release_row(&jobs, car).await;
    let (status, text) = complete_if(&app, &step, RELEASER, json!({"hold": "wait"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    // Handing the step back is not completing it.
    let (car, _) = phased_car(&jobs, 2402, json!({}), RELEASER).await;
    let step = release_row(&jobs, car).await;
    let uri = format!("/api/jobs/{car}/steps/{}", step.id);
    let back = json!({"status": "ready", "assignee_id": null});
    let (status, text) = send(&app, "PUT", uri, RELEASER, back).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
}

/// The bodies that brake a step a release has freed: a hold at no head
/// (what `car::hold_body` writes over a release), a hold over the head the
/// release kept, a STOP alone, and a hold laid at a head of its own.
fn brakes() -> [Value; 5] {
    [
        json!({"hold": "wait", "hold_sha": null}),
        json!({"hold": "wait"}),
        json!({"operator_stop": true}),
        json!({"hold": "wait", "hold_sha": H2}),
        json!({"hold": true, "operator_stop": false}),
    ]
}

/// A RELEASED STEP TAKES NO NEW BRAKE (backlog cb0edde1, carried by
/// 74515a2c). Anyone with step-update rights could PATCH one on after the
/// release (204), and no door lifted it: an ordinary write never clears a
/// Release step's brakes, the release door releases a car once, and the
/// step does not complete under them.
#[tokio::test]
async fn a_released_step_takes_no_hold_or_stop_and_still_completes() {
    for who in [
        STRANGER,
        RELEASER,
        "emp-david",
        "automation:train-conductor",
    ] {
        for (n, body) in brakes().into_iter().enumerate() {
            let (app, jobs) = app();
            let (car, run) = phased_car(&jobs, 2500, json!({}), RELEASER).await;
            let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
            assert_eq!(status, StatusCode::OK, "{text}");
            let step = release_row(&jobs, car).await;
            let events = jobs.recorded_events().len();
            for (door, (status, text)) in [
                ("patch", patch(&app, &step, who, body.clone()).await),
                (
                    "complete-if",
                    complete_if(&app, &step, who, body.clone()).await,
                ),
            ] {
                assert_eq!(status, StatusCode::CONFLICT, "{door} {who} {body}: {text}");
                for said in ["feat/car-2500", "release step", "already records a release"] {
                    assert!(text.contains(said), "{door} {body} {said}: {text}");
                }
                // The release door refuses a second release, so the
                // refusal does not send anyone there.
                assert!(!text.contains("--review"), "{door} {body}: {text}");
                assert!(text.contains("completing the step"), "{door}: {text}");
            }
            assert_eq!(release_row(&jobs, car).await, step, "{who} {body}");
            assert_eq!(jobs.recorded_events().len(), events, "{who} {body}");
            let (status, text) = if n % 2 == 0 {
                put_status(&app, &step, RELEASER, "completed").await
            } else {
                complete_if(&app, &step, RELEASER, json!({})).await
            };
            assert!(status.is_success(), "{who} {body}: {text}");
            assert_eq!(release_row(&jobs, car).await.status, StepStatus::Completed);
        }
    }
}

/// A release nobody can read is no leave to brake the step again.
#[tokio::test]
async fn an_unreadable_release_record_takes_no_new_brake_either() {
    for record in [json!(true), json!({}), json!({"sha": H2})] {
        for body in brakes() {
            let (app, jobs) = app();
            let mark = json!({"hold": null, "release": record});
            let (car, _) = phased_car(&jobs, 2505, mark, RELEASER).await;
            let step = release_row(&jobs, car).await;
            let (status, text) = patch(&app, &step, STRANGER, body.clone()).await;
            assert_eq!(status, StatusCode::CONFLICT, "{record} {body}: {text}");
            assert_eq!(release_row(&jobs, car).await, step, "{record} {body}");
        }
    }
}

/// Before the release the same bodies are what brakes a car: each still
/// lands on a held step, and a note lands on a released one.
#[tokio::test]
async fn a_step_not_yet_released_is_still_braked_and_a_released_one_noted() {
    let (app, jobs) = app();
    let (car, run) = phased_car(&jobs, 2510, json!({}), RELEASER).await;
    let step = release_row(&jobs, car).await;
    for body in [
        json!({"hold": "David reads this first"}),
        json!({"operator_stop": true}),
    ] {
        let (status, text) = patch(&app, &step, STRANGER, body.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}: {text}");
    }
    let mut asked = ask(run);
    asked["hold"]["reason"] = json!("David reads this first");
    let (status, text) = release(&app, &caller(RELEASER), car, asked).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let step = release_row(&jobs, car).await;
    for body in [
        json!({"noted": "the train left"}),
        json!({"hold_sha": H1, "agent_run": null}),
    ] {
        let (status, text) = patch(&app, &step, STRANGER, body.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}: {text}");
    }
}

/// A refusal names `boss release --review` exactly where that door can
/// act: on a held step that names its head and records no release. Each
/// release below is the one the door records, on the completed review.
#[tokio::test]
async fn a_refusal_names_the_release_command_only_where_it_can_act() {
    for (mark, released, says, acts) in [
        (json!({}), false, "--review", true),
        (json!({"operator_stop": true}), false, "--review", true),
        (json!({"hold": null}), false, "laid together", false),
        (json!({"hold_sha": null}), false, "No door releases", false),
        (
            json!({"hold": null, "operator_stop": true}),
            false,
            "No door releases",
            false,
        ),
        (json!({"hold": null}), true, "completing the step", false),
        (json!({}), true, "No door releases", false),
        (
            json!({"hold": null, "hold_sha": H2}),
            true,
            "No door releases",
            false,
        ),
    ] {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, 2520, mark.clone(), RELEASER).await;
        let step = release_row(&jobs, car).await;
        if released {
            let record = json!({"sha": H1, "review": run.to_string(), "verdict": "release",
                                "by": RELEASER});
            merge(&jobs, &step.id, json!({"release": record})).await;
        }
        let case = format!("{mark} released={released}");
        let (status, text) = patch(&app, &step, STRANGER, json!({"release": forged()})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {text}");
        assert!(text.contains(says), "{case}: {text}");
        assert_eq!(text.contains("--review"), acts, "{case}: {text}");
        let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(status.is_success(), acts, "{case}: {text}");
    }
}

// -- the head of a held Release step (backlog 74515a2c, 2026-12-16) --------

const PARKER: &str = "rule:auto-park-a-green-gate";
const EARLY: &str = "2026-10-18T10:00:00Z";
const LATE: &str = "2026-10-18T11:30:00Z";

/// A gate-run of `branch` whose verdict step reads `verdict` for `head`,
/// recorded at `at`, as the gate writes it: the receipt is a JSON string.
async fn gated(jobs: &InMemoryJobs, branch: &str, head: &str, verdict: &str, at: Option<&str>) {
    let id = Uuid::new_v4();
    let run = job(
        "gate-run",
        id,
        JobStatus::Closed,
        json!({"branch": branch, "sha": head}),
    );
    jobs.create_job_at(&run, t(NOW), &[]).await.unwrap();
    let mut step = Step::new(JobId::from_uuid(id), "task", "Record the gate verdict", 1);
    step.spec_slug = Some("record-verdict".into());
    step.status = StepStatus::Completed;
    step.completed_at = at.map(t);
    step.metadata = json!({"verdict": verdict,
                           "receipt": json!({"head": head, "verdict": verdict}).to_string()});
    jobs.add_step_at(&step, t(NOW), &[]).await.unwrap();
}

/// THE REFRESH. A re-gate moved the branch to H2, so the held Release step
/// follows it there, as today's review hold does, and nothing else on the
/// step moves. It frees nothing: the review read H1, and the old head does
/// not come back.
#[tokio::test]
async fn a_held_release_steps_head_moves_to_its_branchs_newest_green() {
    for (who, mark) in [
        (PARKER, json!({})),
        ("agent-claude", json!({"operator_stop": true})),
        (STRANGER, json!({"releaser": "emp-david"})),
    ] {
        let (app, jobs) = app();
        let (car, run) = phased_car(&jobs, 2600, mark.clone(), RELEASER).await;
        gated(&jobs, "feat/car-2600", H1, "green", Some(EARLY)).await;
        gated(&jobs, "feat/car-2600", H2, "green", Some(LATE)).await;
        let before = release_row(&jobs, car).await;
        let moved = boss_jobs::car::hold_follows_head(&before.metadata, H2).unwrap();
        let (status, text) = patch(&app, &before, who, moved).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{who} {mark}: {text}");
        let after = release_row(&jobs, car).await;
        let mut want = before.metadata.clone();
        want["hold_sha"] = json!(H2);
        assert_eq!(after.metadata, want, "{who}: the head moves alone");
        assert_eq!(after.status, before.status);

        // The reviewed head does not come back by the same road (A1).
        let (status, text) = patch(&app, &after, who, json!({"hold_sha": H1})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{who}: {text}");
        assert!(text.contains("newest green"), "{text}");
        // And no head here is released on a review of another one.
        for head in [H1, H2] {
            let mut body = ask(run);
            body["hold"]["sha"] = json!(head);
            let (status, text) = release(&app, &caller(RELEASER), car, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{head}: {text}");
        }
        assert_eq!(release_row(&jobs, car).await.metadata, want);
    }
}

/// Everything that is not that refresh: nothing is written.
#[tokio::test]
async fn the_head_of_a_release_hold_moves_on_no_other_evidence() {
    type Gate = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
    );
    let ours = "feat/car-2610";
    let green: Gate = (ours, H2, "green", Some(LATE));
    let cases: Vec<(&str, Value, Vec<Gate>, Value)> = vec![
        ("no gate", json!({}), vec![], json!({"hold_sha": H2})),
        (
            "a red gate",
            json!({}),
            vec![(ours, H2, "failed", Some(LATE))],
            json!({"hold_sha": H2}),
        ),
        (
            "another branch's green",
            json!({}),
            vec![("feat/other", H2, "green", Some(LATE))],
            json!({"hold_sha": H2}),
        ),
        (
            "a green that is not the newest",
            json!({}),
            vec![
                (ours, H2, "green", Some(EARLY)),
                (ours, H1, "green", Some(LATE)),
            ],
            json!({"hold_sha": H2}),
        ),
        (
            "two greens at one instant",
            json!({}),
            vec![green, (ours, H1, "green", Some(LATE))],
            json!({"hold_sha": H2}),
        ),
        (
            "a green with no instant",
            json!({}),
            vec![green, (ours, H1, "green", None)],
            json!({"hold_sha": H2}),
        ),
        (
            "a shortened head",
            json!({}),
            vec![green],
            json!({"hold_sha": &H2[..12]}),
        ),
        (
            "the head beside a new hold",
            json!({}),
            vec![green],
            json!({"hold": "other words", "hold_sha": H2}),
        ),
        (
            "the head beside a lift",
            json!({}),
            vec![green],
            json!({"hold": null, "hold_sha": H2}),
        ),
        (
            "the head beside a reservation",
            json!({}),
            vec![green],
            json!({"releaser": STRANGER, "hold_sha": H2}),
        ),
        (
            "a step nothing holds",
            json!({"hold": null}),
            vec![green],
            json!({"hold_sha": H2}),
        ),
        (
            "a step already released",
            json!({"hold": null, "release": forged()}),
            vec![green],
            json!({"hold_sha": H2}),
        ),
    ];
    for (name, mark, gates, body) in cases {
        let (app, jobs) = app();
        let (car, _) = phased_car(&jobs, 2610, mark, RELEASER).await;
        for (branch, head, verdict, at) in gates {
            gated(&jobs, branch, head, verdict, at).await;
        }
        let step = release_row(&jobs, car).await;
        let events = jobs.recorded_events().len();
        for who in [PARKER, RELEASER, "emp-david"] {
            let (status, text) = patch(&app, &step, who, body.clone()).await;
            assert_eq!(status, StatusCode::CONFLICT, "{name} {who}: {text}");
            let (status, text) = complete_if(&app, &step, who, body.clone()).await;
            assert_eq!(status, StatusCode::CONFLICT, "{name} {who}: {text}");
        }
        assert_eq!(release_row(&jobs, car).await, step, "{name}");
        assert_eq!(jobs.recorded_events().len(), events, "{name}");
    }
}

/// A BRAKE NO DOOR RELEASES IS NOT LAID. The release door acts on a hold
/// that names its head; a hold at none, or a STOP alone, on a free step
/// landed (204) and stayed for good.
#[tokio::test]
async fn a_free_release_step_takes_a_brake_only_with_the_head_it_binds() {
    let free = json!({"hold": null, "hold_sha": null});
    for body in [
        json!({"hold": "wait"}),
        json!({"hold": true}),
        json!({"hold": "wait", "hold_sha": null}),
        json!({"hold": "wait", "hold_sha": ""}),
        json!({"hold": "wait", "hold_sha": &H1[..12]}),
        json!({"hold": "wait", "hold_sha": 7}),
        json!({"operator_stop": true}),
        json!({"operator_stop": false}),
        json!({"hold": "wait", "operator_stop": true}),
    ] {
        for status in [StepStatus::Active, StepStatus::Ready, StepStatus::Pending] {
            let (app, jobs) = app();
            let (car, _) = phased_car(&jobs, 2620, free.clone(), RELEASER).await;
            let mut step = release_row(&jobs, car).await;
            step.status = status;
            jobs.update_step_at(&step, t(NOW), &[]).await.unwrap();
            let step = release_row(&jobs, car).await;
            for who in [STRANGER, RELEASER, "emp-david"] {
                let (answer, text) = patch(&app, &step, who, body.clone()).await;
                assert_eq!(
                    answer,
                    StatusCode::CONFLICT,
                    "{status:?} {who} {body}: {text}"
                );
                assert!(text.contains("hold_sha"), "it says what is missing: {text}");
            }
            assert_eq!(release_row(&jobs, car).await, step, "{status:?} {body}");
        }
    }
    // Laid whole it lands, and the release door lifts all of it.
    let (app, jobs) = app();
    let (car, run) = phased_car(&jobs, 2621, free, RELEASER).await;
    let step = release_row(&jobs, car).await;
    let whole = json!({"hold": HOLD, "hold_sha": H1, "operator_stop": true});
    let (status, text) = patch(&app, &step, STRANGER, whole).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
}

/// TODAY'S CARS RIDE THROUGH THE SAME DOOR. On a car with no Release step
/// each body refused above still lands on its review, with no gate-run in
/// the store to ask.
#[tokio::test]
async fn every_brake_and_head_a_release_step_refuses_still_lands_on_todays_review() {
    for body in [
        json!({"hold": "wait"}),
        json!({"hold": "wait", "hold_sha": null}),
        json!({"hold": "wait", "hold_sha": &H1[..12]}),
        json!({"operator_stop": true}),
        json!({"operator_stop": false}),
        json!({"hold_sha": H2}),
    ] {
        for mark in [json!({"hold": null, "hold_sha": null}), json!({})] {
            let (app, jobs) = app();
            let (car, _) = held_car(&jobs, 2630, mark.clone()).await;
            let step = review_row(&jobs, car).await;
            let (status, text) = patch(&app, &step, STRANGER, body.clone()).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{mark} {body}: {text}");
            let after = review_md(&jobs, car).await;
            for (key, value) in body.as_object().unwrap() {
                assert_eq!(after.get(key).unwrap_or(&json!(null)), value, "{mark}");
            }
        }
    }
}

/// F2 of review 2e203f89: `boss release --review` also needs a completed
/// review free of brakes and a step somebody holds. A refusal names what is
/// missing, and the command only where the door would act.
#[tokio::test]
async fn a_refusal_names_the_step_that_is_really_missing() {
    let cases = [
        (
            "held by someone",
            "active",
            Some(RELEASER),
            "completed",
            json!({}),
            RELEASER,
            true,
        ),
        (
            "claimed by nobody",
            "ready",
            None,
            "completed",
            json!({}),
            "claims it",
            false,
        ),
        (
            "active for nobody",
            "active",
            None,
            "completed",
            json!({}),
            "claims it",
            false,
        ),
        (
            "review open",
            "pending",
            None,
            "active",
            json!({}),
            "review step is active",
            false,
        ),
        (
            "review stopped",
            "active",
            Some(RELEASER),
            "completed",
            json!({"operator_stop": true}),
            "review step still carries",
            false,
        ),
        (
            "review reserved",
            "active",
            Some(RELEASER),
            "completed",
            json!({"releaser": "emp-david"}),
            "review step still carries",
            false,
        ),
        (
            "review names no run",
            "active",
            Some(RELEASER),
            "completed",
            json!({"agent_run": null}),
            "names no dispatched run",
            false,
        ),
    ];
    let status_of = |word: &str| serde_json::from_value::<StepStatus>(json!(word)).unwrap();
    for (name, release_is, holder, review_is, review_mark, says, acts) in cases {
        let (app, jobs) = app();
        let (car, run) = held_car(&jobs, 2640, json!({"hold": null})).await;
        merge(&jobs, &review_row(&jobs, car).await.id, review_mark).await;
        let mut review = review_row(&jobs, car).await;
        review.status = status_of(review_is);
        jobs.update_step_at(&review, t(NOW), &[]).await.unwrap();
        let mut step = Step::new(JobId::from_uuid(car), "task", "release", 1);
        step.spec_slug = Some("release".into());
        step.status = status_of(release_is);
        step.assignee_id = holder.map(str::to_owned);
        step.metadata = json!({"hold": HOLD, "hold_sha": H1,
                               "eligibility": ["not-latest-editor", "not-the-reviewer"]});
        jobs.add_step_at(&step, t(NOW), &[]).await.unwrap();
        let mut reviewer = jobs.get_job(&JobId::from_uuid(run)).await.unwrap().unwrap();
        reviewer.metadata["packet"] = json!(car.to_string());
        reviewer.metadata["step"] = json!("review");
        jobs.update_job_at(&reviewer, reviewer.status, t(NOW), &[])
            .await
            .unwrap();

        let uri = format!("/api/jobs/{car}/steps/{}/metadata/records", step.id);
        let record = json!({"key": "release", "value": "x", "expected_absence": true});
        for (door, (status, text)) in [
            (
                "merge",
                patch(&app, &step, STRANGER, json!({"hold": null})).await,
            ),
            ("record", send(&app, "POST", uri, STRANGER, record).await),
            (
                "complete",
                put_status(&app, &step, STRANGER, "completed").await,
            ),
        ] {
            assert_eq!(status, StatusCode::CONFLICT, "{name} {door}: {text}");
            assert!(text.contains(says), "{name} {door}: {text}");
            assert_eq!(text.contains("--review"), acts, "{name} {door}: {text}");
        }
        let (status, text) = release(&app, &caller(RELEASER), car, ask(run)).await;
        assert_eq!(status.is_success(), acts, "{name}: {text}");
    }
}
