//! THE WRITE THAT TIES A RUN TO A PULLED STEP PROVES THE PULL STILL HOLDS
//! IT (design 928cb553 D2, backlog eb0a3925 F2).
//!
//! `boss dispatch --next` claims at the station, then files a run, then
//! writes the run's edge onto the step. Until this, that write asked
//! nothing: a second dispatch on the same request, or one whose claim had
//! been given back and taken again, put its own run over the one already
//! working. Any read made before the write has the same hole however
//! fresh it is, so the write itself carries what the claim's original
//! recorded ([`boss_jobs::agent_runs::claim_request::tie_expectation`]),
//! and the server judges it under the row's lock.
//!
//! A step claimed by NAME has no original to hold it to, and is tied as
//! it always was.

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use boss_jobs::agent_runs::EDGE_KEY;
use boss_jobs::agent_runs::claim_request::CLAIM_REQUEST_KEY;

/// Tie `run_id` to the pulled step, landing only where the step still
/// reads as the pull's original recorded it (`stands`).
///
/// A LOST ANSWER IS READ BACK. The write may have landed with its answer
/// lost, and the transport may have sent it again: the second send then
/// meets this run's own edge and is refused as a race this dispatch won.
/// So any failure reads the step, and a step that names this run is tied.
/// Every other failure stands, and the caller ends the run.
pub(crate) async fn tie_pulled_run(
    http: &crate::machine_http::MachineClient,
    base: &str,
    actor: &str,
    packet: &str,
    step_id: &str,
    run_id: &str,
    stands: &Map<String, Value>,
) -> Result<()> {
    let signed = || crate::identity::Signature::As(actor.to_string());
    let judged = crate::sor_client::expectation_value(stands)?;
    let sent = crate::sor_client::api_at_signed_with(
        http,
        base,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{packet}/steps/{step_id}/metadata"),
        Some(crate::dispatch::executing_run_patch(run_id)),
        signed(),
        &[(boss_jobs::step_metadata_write::EXPECT_HEADER, judged)],
    )
    .await;
    let Err(refused) = sent else {
        return Ok(());
    };
    let read = crate::sor_client::api_at_signed(
        http,
        base,
        reqwest::Method::GET,
        &format!("/api/jobs/{packet}"),
        None,
        signed(),
    )
    .await;
    let step = match read {
        Ok(Some(packet)) => crate::envelope::steps(&packet)
            .into_iter()
            .find(|step| step["id"].as_str() == Some(step_id))
            .cloned(),
        _ => None,
    };
    let Some(step) = step else {
        return Err(refused
            .context("the step could not be read back to say whether its run edge was written"));
    };
    let held = |key: &str| step["metadata"][key].as_str();
    if held(EDGE_KEY) == Some(run_id) {
        crate::dispatch_launch::say!(
            "boss dispatch: run {}'s edge reads back on its step though the write answered \
             otherwise ({refused:#}) — tied",
            &run_id[..8.min(run_id.len())]
        );
        return Ok(());
    }
    if !crate::dispatch::lost_the_step_race(&refused) {
        return Err(refused);
    }
    Err(refused).with_context(|| {
        format!(
            "the station claim this run was filed for no longer stands, so the run starts nothing \
             (design 928cb553): the step is {}, {}, {}",
            step["status"].as_str().unwrap_or("?"),
            held(EDGE_KEY).map_or("names no run".to_string(), |run| format!("names run {run}")),
            held(CLAIM_REQUEST_KEY)
                .map_or("and is held under no station request".to_string(), |r| {
                    format!("and is held under station request {r}")
                }),
        )
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
    use boss_jobs::JobsRepository;
    use boss_jobs::agent_runs::claim_request::tie_expectation;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use serde_json::json;
    use std::sync::Arc;

    const ACTOR: &str = "claude@algedonic.dev";

    /// The real jobs router over real PostgreSQL, holding one packet whose
    /// `build` step a station pull claimed under `request`.
    pub(crate) async fn served(request: uuid::Uuid) -> (boss_testing::TestDb, String, Step) {
        let db = boss_testing::TestDb::new().await;
        let repo = boss_jobs::PgJobs::new(db.pool.clone());
        let job = Job {
            status: JobStatus::Open,
            ..Job::new(
                "backlog-item",
                Subject::new("custom", "/it/backlog"),
                "Two dispatches on one request",
                "emp-owner",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
            )
        };
        let mut step = Step::new(job.id, "task", "Build it", 0);
        step.spec_slug = Some("build".into());
        step.status = StepStatus::Active;
        step.assignee_id = Some("agent-claude".into());
        step.metadata = json!({ CLAIM_REQUEST_KEY: request });
        repo.create_job(&job).await.unwrap();
        repo.add_step(&step).await.unwrap();

        let mut policy = FakePolicyClient::builder();
        for role in ["platform-admin", "guest", "worker"] {
            policy = policy
                .allow(role, Action::Read, Resource::job(), Scope::All)
                .allow(role, Action::Update, Resource::job(), Scope::All)
                .allow(role, Action::Update, Resource::step(), Scope::All);
        }
        let bus = boss_testing::RecordingEventBus::new();
        let event_bus: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            Arc::new(repo),
            bus,
            boss_core::publisher::DomainPublisher::new(event_bus, "jobs"),
            Arc::new(policy.build()),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (db, base, step)
    }

    pub(crate) async fn row(db: &boss_testing::TestDb, step: &Step) -> Value {
        let repo = boss_jobs::PgJobs::new(db.pool.clone());
        repo.get_step(&step.id).await.unwrap().unwrap().metadata
    }

    /// TWO DISPATCHES ON ONE REQUEST, AT ONCE, THROUGH THE REAL DOOR AND
    /// REAL POSTGRESQL: exactly one is tied. The other is told which run
    /// holds the step. Then the winner's own re-send, as after an answer
    /// that was lost, is no refusal.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_two_dispatches_on_one_request_exactly_one_is_tied() {
        let (db, base, step) = served(uuid::Uuid::new_v4()).await;
        let http = crate::sor_client::machine_client().unwrap();
        let (packet, id) = (step.job_id.to_string(), step.id.to_string());
        let stands = tie_expectation(&json!(step));
        for round in 0..10 {
            let runs = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()].map(|r| r.to_string());
            let tie = |run: &str| {
                let run = run.to_string();
                let (http, base, packet, id, stands) = (&http, &base, &packet, &id, &stands);
                async move { tie_pulled_run(http, base, ACTOR, packet, id, &run, stands).await }
            };
            let (a, b) = tokio::join!(tie(&runs[0]), tie(&runs[1]));
            let (won, lost) = match (a, b) {
                (Ok(()), Err(e)) => (&runs[0], e),
                (Err(e), Ok(())) => (&runs[1], e),
                both => panic!("round {round}: exactly one is tied: {both:?}"),
            };
            assert_eq!(row(&db, &step).await[EDGE_KEY], json!(won));
            let said = format!("{lost:#}");
            assert!(said.contains("no longer stands"), "{said}");
            assert!(said.contains(&format!("names run {won}")), "{said}");
            tie(won).await.expect("its own re-send is not a refusal");
            assert_eq!(row(&db, &step).await[EDGE_KEY], json!(won));
            sqlx::query("UPDATE steps SET metadata = $2 WHERE id = $1")
                .bind(*step.id.inner().as_uuid())
                .bind(&step.metadata)
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }

    /// A RELEASE BY A CLI THAT NEVER HEARD OF THE KEY, AND A NEW PULL, both
    /// between this pull and its tie. The release takes the request off;
    /// the next pull's is another's; the tie is refused under either.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_claim_given_back_and_taken_again_is_not_tied_to_the_first_pulls_run() {
        let (db, base, step) = served(uuid::Uuid::new_v4()).await;
        let http = crate::sor_client::machine_client().unwrap();
        let (packet, id) = (step.job_id.to_string(), step.id.to_string());
        let stands = tie_expectation(&json!(step));
        let run = uuid::Uuid::new_v4().to_string();
        crate::sor_client::api_at_signed(
            &http,
            &base,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{packet}/steps/{id}/metadata"),
            Some(crate::steps::release_patch(
                &json!(step),
                "its robot died",
                Some(ACTOR),
                "2026-12-16T02:00:00Z",
            )),
            crate::identity::Signature::As(ACTOR.into()),
        )
        .await
        .unwrap();
        assert!(row(&db, &step).await.get(CLAIM_REQUEST_KEY).is_none());
        let given_back = tie_pulled_run(&http, &base, ACTOR, &packet, &id, &run, &stands)
            .await
            .expect_err("given back");
        assert!(
            format!("{given_back:#}").contains("held under no station request"),
            "{given_back:#}"
        );
        let next = uuid::Uuid::new_v4();
        sqlx::query("UPDATE steps SET metadata = metadata || $2 WHERE id = $1")
            .bind(*step.id.inner().as_uuid())
            .bind(json!({ CLAIM_REQUEST_KEY: next }))
            .execute(&db.pool)
            .await
            .unwrap();
        let taken = tie_pulled_run(&http, &base, ACTOR, &packet, &id, &run, &stands)
            .await
            .expect_err("taken again");
        assert!(
            format!("{taken:#}").contains(&format!("station request {next}")),
            "{taken:#}"
        );
        assert!(row(&db, &step).await.get(EDGE_KEY).is_none());
    }
}
