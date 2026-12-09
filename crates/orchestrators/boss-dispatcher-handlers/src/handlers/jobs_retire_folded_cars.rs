//! `jobs.retire_folded_cars` — a train arrived: every car folded into a
//! car aboard it is retired `landed-twin` (design 2f75d67d D2, car 2 of
//! the plan; backlog 6e6ab9ac).
//!
//! ## The case
//!
//! Two changes that must land together ride as ONE car: `boss car fold
//! <car> --into <carrier>` proves the carrier's branch holds every commit
//! of the car, marks it `folded_into` and holds it, and no release lifts
//! that hold (car 1, f82e386f). What car 1 left to a person was the end:
//! once the carrier landed, the folded car stood held at the dock until
//! someone ran `boss car retire <car> --carried-by <carrier>`. The design
//! decided a dispatcher rule retires it, because the retirement `boss car
//! retire` writes already covers the terminal — so this handler writes exactly
//! [`boss_jobs::car_retire::retire_writes`]'s plan, in the order `boss car
//! retire` sends it (`boss-cli/src/car_retire.rs` `apply_via`).
//!
//! ## Why the train's arrival, not the carrier's merge marker
//!
//! A pr-train closing `arrived` is the first moment every car aboard is
//! both merged and converged, and the moment no merge-lost arm can still
//! unland it (design d812f1b7) — the same moment `jobs.run-car-probes`
//! takes for the same reason. A carrier's `merged` marker alone fires on
//! every later update of the car and before main has proved it kept the
//! squash. The folded car stays held until then, which is what it was.
//!
//! ## What proves the carriage
//!
//! No new git read: the fold bound its patch-id proof to the full carrier
//! head, and the carrier boarded that head or the conductor would have
//! refused it. [`boss_jobs::car_fold::carried_home`] is the judgement, and
//! a car it refuses is left folded and held, the reason logged.
//!
//! ## Resumable
//!
//! Each write is the plan [`boss_jobs::car_retire::retire_writes`] makes
//! of a FRESH read, and every write is idempotent or judged: a redelivery
//! after any of them finds the car part-way and sends what is still owed.
//! The unfold is judged on the fold as read, the hold lift on the hold as
//! read with no fold standing, and a marker that RETURNS an error puts the
//! hold back before the error goes back for redelivery.
//!
//! ## A pass killed part-way (landed review 2e45592d F1/F2)
//!
//! The hold must come off before the marker (the marker can close the
//! car, freezing its review step — `boss_jobs::car_retire`), so a pass
//! killed between those two writes — kill -9, OOM, node loss, where no
//! in-process restore runs — leaves the car unfolded, UNHELD and open.
//! Until 2026-12-03 only a redelivery of that same arrival could find it,
//! and none would once the event was acked or dead-lettered or its
//! carrier closed (`jobs.run-car-probes` closes it on the same arrival):
//! the car stood unheld at the dock for good. Now EVERY arrival also
//! visits each [`boss_jobs::car_fold::stopped_retirement`] among the open
//! cars, reads the carrier its unfold named by id, open or closed, and
//! finishes the retirement when the carriage still judges, or puts the
//! hold back ([`boss_jobs::car_fold::stopped_retirement_hold`]) when it
//! cannot — ONCE per stopped retirement, so a person's release of that
//! hold is final (review 0700203c B1).
//!
//! What remains is the window itself, and only a redelivery bounds it:
//! from the kill to the redelivery of the same arrival (the consumer's
//! 30 s ack wait) the car is unheld, and a train departing inside it
//! could board it. A LATER arrival is no bound — it comes after the next
//! departure, which can board the unheld car, and once the car is aboard
//! an arrival neither finishes nor holds it (it is the train's). An
//! arrival dead-lettered inside the window leaves the car boardable
//! (review 0700203c N1).
//!
//! Rule shape:
//! ```toml
//! on_event = "jobs.job.closed"
//! when = 'kind = "pr-train" AND outcome = "arrived"'
//! [[rule.do]]
//! handler = "jobs.retire_folded_cars"
//! ```

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::{car, car_fold, car_retire};
use serde_json::{Value, json};
use std::sync::Arc;

use super::common::{
    Judged, api_client, get_json, row_or_refuse, write_json, write_json_expecting,
};
use super::jobs_auto_park::list_open_cars;
use super::jobs_run_car_probes::arrived_train;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.retire_folded_cars";

pub struct JobsRetireFoldedCars {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

fn md<'a>(job: &'a Value, key: &str) -> &'a str {
    job.pointer(&format!("/metadata/{key}"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

impl JobsRetireFoldedCars {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    async fn read_car(&self, id: &str, rule: &str) -> Result<Value, HandlerError> {
        let c = get_json(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await?;
        row_or_refuse(c, &format!("GET /api/jobs/{id}")).map_err(HandlerError::Downstream)
    }

    /// Retire every car folded into a car that landed on `train`. Returns
    /// the ids of the cars this pass closed through `landed-twin`.
    pub(crate) async fn retire_carried(
        &self,
        train: &str,
        rule: &str,
    ) -> Result<Vec<String>, HandlerError> {
        let cars = list_open_cars(&self.client, self.base(), true, rule).await?;
        let mut done = Vec::new();
        for carrier in cars
            .iter()
            .filter(|c| md(c, "train") == train && md(c, "merged") == "true")
        {
            for id in car_fold::carries(carrier) {
                // FROM THE RECORD, NOT THE LIST: the plan is made of a read
                // taken now, so a redelivery plans only what is still owed.
                let folded = self.read_car(&id, rule).await?;
                if !car::is_open(&folded) {
                    continue;
                }
                let retirement = match car_fold::carried_home(&folded, carrier) {
                    Ok(r) => r,
                    Err(why) => {
                        tracing::info!(rule = %rule, car = %id, "left folded: {why}");
                        continue;
                    }
                };
                let w = match car_retire::retire_writes(&folded, &retirement) {
                    Ok(w) => w,
                    Err(why) => {
                        tracing::info!(rule = %rule, car = %id, "left folded: {why}");
                        continue;
                    }
                };
                if self.apply(&id, &folded, &w, rule).await? {
                    done.push(id);
                }
            }
        }
        // EVERY ARRIVAL FINISHES A RETIREMENT STOPPED PART-WAY, OR HOLDS IT
        // AGAIN (landed review 2e45592d F1/F2). The loop above finds a car
        // only through a carrier aboard THIS train and still open; a pass
        // killed between the hold lift and the marker left a car no later
        // arrival would visit, unheld at the dock, once its own arrival
        // was acked or its carrier closed.
        for id in cars
            .iter()
            .filter(|c| car_fold::stopped_retirement(c).is_some())
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .filter(|id| !done.iter().any(|d| d == id))
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            if self.finish_stopped(&id, rule).await? {
                done.push(id);
            }
        }
        Ok(done)
    }

    /// A [`car_fold::stopped_retirement`], from a FRESH read: retired when
    /// the carrier its unfold named — read by id, open or closed — still
    /// judges the carriage, else held again if it stands unheld. `true`
    /// once retired.
    async fn finish_stopped(&self, id: &str, rule: &str) -> Result<bool, HandlerError> {
        let read = self.read_car(id, rule).await?;
        let Some(from) = car_fold::stopped_retirement(&read) else {
            return Ok(false);
        };
        // An unreadable carrier is no evidence the carriage holds: the car
        // is held, not left unheld waiting on a read that may never answer.
        let judged = match self.read_car(&from, rule).await {
            Ok(carrier) => car_fold::carried_home(&read, &carrier)
                .and_then(|r| car_retire::retire_writes(&read, &r)),
            Err(e) => Err(format!("its carrier car {from} could not be read: {e}")),
        };
        let why = match judged {
            Ok(w) => return self.apply(id, &read, &w, rule).await,
            Err(why) => why,
        };
        let Some(hold) = car_fold::stopped_retirement_hold(&read, &why) else {
            tracing::info!(rule = %rule, car = %id, "a retirement stopped part-way is left as it \
                stands (held, a person's, aboard a train, or held again once already): {why}");
            return Ok(false);
        };
        let held = write_json_expecting(
            &self.client,
            reqwest::Method::PATCH,
            &format!(
                "{}/api/jobs/{id}/steps/{}/metadata",
                self.base(),
                hold.review_step
            ),
            &hold.body,
            &hold.expect,
            rule,
        )
        .await?;
        tracing::warn!(rule = %rule, car = %id, "a retirement stopped part-way left the car \
            unheld and cannot be finished ({why}); holding it again answered {held:?}");
        Ok(false)
    }

    /// `w`'s writes, in `retire_writes`' order; `true` once the car reads
    /// its `landed-twin` terminal completed.
    async fn apply(
        &self,
        id: &str,
        read: &Value,
        w: &car_retire::RetireWrites,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let base = self.base();
        let slug = car_retire::LANDED_TWIN_SLUG;
        write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{base}{}", w.outcome.merge_path(id)),
            &w.outcome.metadata,
            rule,
        )
        .await?;
        if let Some(unfold) = &w.unfold {
            let path = format!("{base}/api/jobs/{id}/steps/{}/metadata", unfold.review_step);
            let landed = write_json_expecting(
                &self.client,
                reqwest::Method::PATCH,
                &path,
                &unfold.body,
                &unfold.expect,
                rule,
            )
            .await?;
            if landed == Judged::Moved {
                tracing::info!(rule = %rule, car = %id, "its fold changed since this read — \
                    undone, or folded again — so it is not retired; the evidence on `{slug}` \
                    is all that was written");
                return Ok(false);
            }
        }
        if let Some(review) = &w.held_review {
            // Judged on the hold as read and on NO fold standing — the one
            // just ended, or none — so a fold committed since keeps its hold
            // (review 8d84d014 F2, as `boss car retire` judges it).
            let mut expect = boss_jobs::car_release::release_write_expectation(read);
            expect.insert(car_fold::FOLDED_INTO.into(), Value::Null);
            let lifted = write_json_expecting(
                &self.client,
                reqwest::Method::PATCH,
                &format!("{base}/api/jobs/{id}/steps/{review}/metadata"),
                &json!({ "hold": Value::Null }),
                &expect,
                rule,
            )
            .await?;
            if lifted == Judged::Moved {
                tracing::info!(rule = %rule, car = %id, "its hold changed since this read, so \
                    it was not lifted and the car is not retired yet");
                return Ok(false);
            }
        }
        if let Err(e) = write_json(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{base}/api/jobs/{id}/metadata"),
            &w.marker,
            rule,
        )
        .await
        {
            // PUT THE BRAKE BACK: an unheld, unfolded car whose commits are
            // already on main would board the next train on an empty diff.
            // Judged on the step as this pass left it; a redelivery then
            // resumes from the record the unfold left.
            self.put_hold_back(id, read, w, rule).await;
            return Err(e);
        }
        let marked = self.read_car(id, rule).await?;
        let done = |c: &Value| {
            car::find_step(c, slug, car_retire::LANDED_TWIN)
                .and_then(|s| s.get("status"))
                .and_then(Value::as_str)
                == Some("completed")
        };
        if !done(&marked) {
            write_json(
                &self.client,
                reqwest::Method::PUT,
                &format!("{base}{}", w.outcome.status_path(id)),
                &w.outcome.status_body,
                rule,
            )
            .await?;
        }
        let after = self.read_car(id, rule).await?;
        if !done(&after) {
            return Err(HandlerError::Downstream(format!(
                "car {id}: every write was answered but its `{slug}` terminal does not read \
                 completed — redelivering to finish it"
            )));
        }
        tracing::info!(rule = %rule, car = %id, "retired landed-twin: its carrier landed");
        Ok(true)
    }

    async fn put_hold_back(
        &self,
        id: &str,
        read: &Value,
        w: &car_retire::RetireWrites,
        rule: &str,
    ) {
        let Some(review) = &w.held_review else {
            return;
        };
        let review_md = car::find_step(read, car::REVIEW_SLUG, car::REVIEW)
            .and_then(|s| s.get("metadata"))
            .cloned()
            .unwrap_or(Value::Null);
        let Some(reason) = boss_jobs::stranded::marked(&review_md, "hold") else {
            return;
        };
        let expect = serde_json::Map::from_iter([
            ("hold".to_string(), Value::Null),
            (car_fold::FOLDED_INTO.to_string(), Value::Null),
        ]);
        let back = write_json_expecting(
            &self.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{id}/steps/{review}/metadata", self.base()),
            &json!({ "hold": reason }),
            &expect,
            rule,
        )
        .await;
        tracing::warn!(rule = %rule, car = %id, "the landed-twin marker failed after the hold \
            was lifted; putting the hold back answered {back:?}");
    }
}

#[async_trait]
impl Handler for JobsRetireFoldedCars {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        // Any other close on the shared topic is not an arrival; the
        // rule's `when` filters it, and this re-checks on its own terms.
        let Some(train) = arrived_train(&ctx.event_payload) else {
            return Ok(());
        };
        self.retire_carried(train, &ctx.rule_name).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::JobsRepository as _;

    const TRAIN: &str = "7a1e0000-0000-4000-8000-000000000001";
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    const SRC: &str = "5555555555555555555555555555555555555555";
    const CARRIER_BRANCH: &str = "fix/bun-cache-on-the-seed-volume";

    struct Served {
        base: String,
        jobs: Arc<boss_jobs::InMemoryJobs>,
        car: boss_core::job::JobId,
        carrier: boss_core::job::JobId,
        review: boss_core::job::StepId,
        twin: boss_core::job::StepId,
    }

    fn step(
        job: boss_core::job::JobId,
        title: &str,
        slug: &str,
        order: i32,
        status: boss_core::job::StepStatus,
    ) -> boss_core::job::Step {
        let mut s = boss_core::job::Step::new(job, "task", title, order);
        s.spec_slug = Some(slug.into());
        s.status = status;
        s
    }

    fn job(branch: &str, metadata: Value) -> boss_core::job::Job {
        let mut j = boss_core::job::Job::new(
            "ship-a-change",
            boss_core::job::Subject::new("custom", branch),
            "a car",
            "emp-owner",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
        );
        j.status = boss_core::job::JobStatus::Open;
        j.metadata = metadata;
        j
    }

    /// A carrier that landed at `boarded` aboard TRAIN, and the car folded
    /// into it at the dock — held, marked, its proof bound to H1 — as
    /// `boss car fold` leaves them, behind the real jobs router.
    async fn folded_into_a_carrier_boarded_at(boarded: &str) -> Served {
        use boss_core::job::StepStatus::{Completed, Pending, Ready};
        use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let folded = job(
            "fix/the-gate-builds-the-web-app-once",
            json!({
                "branch": "fix/the-gate-builds-the-web-app-once",
            }),
        );
        let carrier = job(
            CARRIER_BRANCH,
            json!({
                "branch": CARRIER_BRANCH,
                "train": TRAIN,
                "merged": "true",
                "boarded_head": boarded,
            }),
        );
        jobs.create_job(&folded).await.unwrap();
        jobs.create_job(&carrier).await.unwrap();

        let build = step(folded.id, car::BUILD, car::BUILD_SLUG, 2, Completed);
        let mut review = step(folded.id, car::REVIEW, car::REVIEW_SLUG, 4, Ready);
        review.metadata = json!({
            "hold": format!("folded into car {}", &carrier.id.to_string()[..8]),
            (car_fold::FOLDED_INTO): carrier.id.to_string(),
            (car_fold::FOLD_EVIDENCE): "1 commit(s) carried by car a4d3f84e",
            (car_fold::FOLD_CLAIM): "t1",
            (car_fold::FOLD_HEADS): {"source": SRC, "carrier": H1},
        });
        let mut twin = step(
            folded.id,
            car_retire::LANDED_TWIN,
            car_retire::LANDED_TWIN_SLUG,
            9,
            Pending,
        );
        twin.kind = "outcome".into();
        let mut carrier_review = step(carrier.id, car::REVIEW, car::REVIEW_SLUG, 4, Completed);
        carrier_review.metadata = json!({
            (car_fold::CARRIES): {
                (folded.id.to_string()): {
                    "branch": "fix/the-gate-builds-the-web-app-once",
                    "claims": ["t1"],
                    "head": H1,
                }
            }
        });
        for s in [&build, &review, &twin, &carrier_review] {
            jobs.add_step(s).await.unwrap();
        }
        let mut policy = FakePolicyClient::builder();
        for (action, resource) in [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ] {
            policy = policy.allow("platform-admin", action, resource, Scope::All);
        }
        let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Served {
            base,
            jobs,
            car: folded.id,
            carrier: carrier.id,
            review: review.id,
            twin: twin.id,
        }
    }

    async fn job_md(s: &Served) -> Value {
        s.jobs.get_job(&s.car).await.unwrap().unwrap().metadata
    }

    async fn read_step(s: &Served, id: &boss_core::job::StepId) -> boss_core::job::Step {
        s.jobs.get_step(id).await.unwrap().unwrap()
    }

    /// DESIGN 2f75d67d D2: the carrier's train arrived, so the car folded
    /// into it closes through `landed-twin` — carrier and proof on the
    /// terminal and the job, the fold ended on the record, the hold off.
    #[tokio::test]
    async fn an_arrived_carrier_retires_the_car_folded_into_it() {
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let retired = JobsRetireFoldedCars::new(&s.base)
            .retire_carried(TRAIN, "test")
            .await
            .unwrap();
        assert_eq!(retired, vec![s.car.to_string()]);

        let twin = read_step(&s, &s.twin).await;
        assert_eq!(twin.status, boss_core::job::StepStatus::Completed);
        assert_eq!(twin.metadata[car_retire::CARRIED_BY], CARRIER_BRANCH);
        let evidence = twin.metadata[car_retire::EVIDENCE].as_str().unwrap();
        assert!(
            evidence.contains("1 commit(s) carried by car a4d3f84e"),
            "{evidence}"
        );
        assert!(evidence.contains(H1), "{evidence}");

        let md = job_md(&s).await;
        assert_eq!(md[car_retire::LANDED_TWIN_MARKER], "true", "{md}");
        assert_eq!(md[car_retire::CARRIED_BY], CARRIER_BRANCH, "{md}");

        let review = read_step(&s, &s.review).await.metadata;
        assert!(review.get(car_fold::FOLDED_INTO).is_none(), "{review}");
        assert!(review.get("hold").is_none(), "{review}");
        assert_eq!(
            review[car_fold::UNFOLDED]["heads"]["carrier"],
            H1,
            "{review}"
        );

        // A redelivery finds nothing left to do, and changes nothing.
        let again = JobsRetireFoldedCars::new(&s.base)
            .retire_carried(TRAIN, "test")
            .await
            .unwrap();
        assert!(again.is_empty(), "{again:?}");
    }

    /// No evidence is not a pass: another train's arrival, or a carrier
    /// that boarded a head the fold never proved, leaves the car folded
    /// and held exactly as it was.
    #[tokio::test]
    async fn a_car_whose_carriage_is_unproven_stays_folded_and_held() {
        for (boarded, train) in [(H1, "7a1e0000-0000-4000-8000-0000000000ff"), (H2, TRAIN)] {
            let s = folded_into_a_carrier_boarded_at(boarded).await;
            let before = read_step(&s, &s.review).await.metadata;
            let retired = JobsRetireFoldedCars::new(&s.base)
                .retire_carried(train, "test")
                .await
                .unwrap();
            assert!(retired.is_empty(), "{boarded} on {train}: {retired:?}");
            assert_eq!(read_step(&s, &s.review).await.metadata, before);
            assert_eq!(
                read_step(&s, &s.twin).await.status,
                boss_core::job::StepStatus::Pending
            );
            assert!(
                job_md(&s)
                    .await
                    .get(car_retire::LANDED_TWIN_MARKER)
                    .is_none()
            );
        }
    }

    /// The record a pass killed part-way leaves (kill -9, OOM, node loss —
    /// no in-process restore runs): the retirement's unfold landed, and
    /// when `lifted`, its hold lift too, but never the marker.
    async fn killed_after_its_unfold(s: &Served, h: &JobsRetireFoldedCars, lifted: bool) {
        let read = h.read_car(&s.car.to_string(), "test").await.unwrap();
        let unfold = car_fold::retire_unfold(&read, car_retire::LANDED_TWIN_SLUG).unwrap();
        let path = format!(
            "{}/api/jobs/{}/steps/{}/metadata",
            s.base, s.car, unfold.review_step
        );
        let wrote = write_json_expecting(
            &h.client,
            reqwest::Method::PATCH,
            &path,
            &unfold.body,
            &unfold.expect,
            "test",
        )
        .await
        .unwrap();
        assert_eq!(wrote, Judged::Written);
        if lifted {
            write_json(
                &h.client,
                reqwest::Method::PATCH,
                &path,
                &json!({"hold": null}),
                "t",
            )
            .await
            .unwrap();
        }
        assert!(
            job_md(s)
                .await
                .get(car_retire::LANDED_TWIN_MARKER)
                .is_none()
        );
    }

    /// The carrier as `jobs.run-car-probes` can leave it on the same
    /// arrival: closed, so no open-car read lists it again — and, when
    /// `unlanded`, with the merge-lost arm's marker on it.
    async fn carrier_closes(s: &Served, unlanded: bool) {
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.status = boss_core::job::JobStatus::Closed;
        if unlanded {
            c.metadata["unlanded"] = json!("true");
        }
        s.jobs.update_job(&c).await.unwrap();
    }

    /// Held or retired, never neither: the invariant a killed pass must
    /// not break (landed review 2e45592d F1).
    async fn held_or_retired(s: &Served) -> (bool, bool) {
        let held = read_step(s, &s.review)
            .await
            .metadata
            .get("hold")
            .and_then(Value::as_str)
            .is_some_and(|h| !h.trim().is_empty());
        let retired = read_step(s, &s.twin).await.status == boss_core::job::StepStatus::Completed;
        assert!(held || retired, "the car stands unheld and unretired");
        (held, retired)
    }

    /// RESUMABLE: a retirement stopped after its unfold and hold lift (the
    /// car reads unfolded and unheld) is finished by a REDELIVERY of the
    /// same arrival, its carrier still open, from the record the unfold
    /// left. (A later arrival, or a carrier closed since, is the next
    /// test's: the carriers this pass lists are the arriving train's.)
    #[tokio::test]
    async fn a_retirement_stopped_after_its_unfold_is_finished() {
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        killed_after_its_unfold(&s, &h, true).await;

        let retired = h.retire_carried(TRAIN, "test").await.unwrap();
        assert_eq!(retired, vec![s.car.to_string()]);
        assert_eq!(
            read_step(&s, &s.twin).await.status,
            boss_core::job::StepStatus::Completed
        );
        assert_eq!(job_md(&s).await[car_retire::LANDED_TWIN_MARKER], "true");
    }

    /// LANDED REVIEW 2e45592d F1 + F2: a pass killed between the hold lift
    /// and the marker, its carrier then closed (so no open-car read lists
    /// it) and its arrival acked or dead-lettered — the car stood unheld
    /// at the dock for good. Any later arrival now finishes it, from the
    /// carrier its unfold named, read by id. Killed before the hold lift
    /// (still held) it is finished the same way.
    #[tokio::test]
    async fn a_retirement_killed_before_its_marker_is_finished_by_a_later_arrival() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000002";
        for lifted in [true, false] {
            let s = folded_into_a_carrier_boarded_at(H1).await;
            let h = JobsRetireFoldedCars::new(&s.base);
            killed_after_its_unfold(&s, &h, lifted).await;
            carrier_closes(&s, false).await;

            let retired = h.retire_carried(LATER, "test").await.unwrap();
            assert_eq!(retired, vec![s.car.to_string()], "lifted {lifted}");
            let (_, done) = held_or_retired(&s).await;
            assert!(done, "lifted {lifted}");
            let md = job_md(&s).await;
            assert_eq!(md[car_retire::LANDED_TWIN_MARKER], "true", "{md}");
            assert_eq!(md[car_retire::CARRIED_BY], CARRIER_BRANCH, "{md}");
            let review = read_step(&s, &s.review).await.metadata;
            assert!(review.get("hold").is_none(), "{review}");
        }
    }

    /// LANDED REVIEW 2e45592d F1: killed between the hold lift and the
    /// marker, and the carriage can no longer be judged (the carrier was
    /// unlanded): the next pass puts the brake back, with the reason and
    /// the road by hand, and a pass after that writes nothing more. Once
    /// the carriage judges again, a pass retires it, lifting that hold.
    #[tokio::test]
    async fn a_killed_retirement_that_cannot_be_finished_is_held_again() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000003";
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        killed_after_its_unfold(&s, &h, true).await;
        carrier_closes(&s, true).await;

        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let (held, done) = held_or_retired(&s).await;
        assert!(held && !done);
        let review = read_step(&s, &s.review).await.metadata;
        let hold = review["hold"].as_str().unwrap().to_string();
        for needle in ["unlanded", "boss car retire"] {
            assert!(hold.contains(needle), "{needle}: {hold}");
        }

        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        assert_eq!(read_step(&s, &s.review).await.metadata, review);

        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = Value::Null;
        s.jobs.update_job(&c).await.unwrap();
        let retired = h.retire_carried(LATER, "test").await.unwrap();
        assert_eq!(retired, vec![s.car.to_string()]);
        let (_, done) = held_or_retired(&s).await;
        assert!(done);
        assert!(
            read_step(&s, &s.review)
                .await
                .metadata
                .get("hold")
                .is_none()
        );
    }

    /// REVIEW 0700203c B1: held again once, and a person releases that
    /// hold — the release door's own write, which keeps no releaser —
    /// because the carrier was unlanded and the car's commits must board
    /// on their own. No later arrival puts the brake back over it.
    #[tokio::test]
    async fn a_persons_release_of_the_hold_put_back_is_final() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000004";
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        killed_after_its_unfold(&s, &h, true).await;
        carrier_closes(&s, true).await;
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let (held, _) = held_or_retired(&s).await;
        assert!(held);

        write_json(
            &h.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{}/steps/{}/metadata", s.base, s.car, s.review),
            &json!({"hold": null, "operator_stop": null,
                "release": {"by": "emp-david", "sha": H1}}),
            "t",
        )
        .await
        .unwrap();
        let released = read_step(&s, &s.review).await.metadata;

        for _ in 0..2 {
            assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
            let review = read_step(&s, &s.review).await.metadata;
            assert!(
                review.get("hold").is_none(),
                "held over a release: {review}"
            );
            assert_eq!(review, released);
        }
    }
}
