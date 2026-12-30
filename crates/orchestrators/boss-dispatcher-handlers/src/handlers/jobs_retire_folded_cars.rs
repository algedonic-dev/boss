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
//! retire` writes already covers the terminal — so this handler sends exactly
//! [`boss_jobs::car_retire::retire_writes`]'s plan, in the plan's own order
//! ([`boss_jobs::car_retire::RetireWrites::in_order`]), which is the order
//! `boss car retire` walks too (`boss-cli/src/car_retire.rs` `apply_via`).
//! It sends it, and the hold's put-back, as
//! [`boss_jobs::car_retire::Retirer::Machine`]: until 2026-12-12 each
//! caller built those writes and their order by hand and the two had
//! drifted (backlog 6e6ab9ac (c)).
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
//! The arrival is a moment, not a list: a carrier `jobs.run-car-probes`
//! closed on that same arrival before this pass listed the open cars, or
//! one whose arrival was acked or dead-lettered before its pass retired
//! anything, is found from the other end — each open folded car's carrier
//! read by id, retired once that carrier's train reads arrived
//! (`retire_by_its_carrier`, backlog 6e6ab9ac, 2026-12-11).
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
//! hold is final (review 0700203c B1). The pass that finishes it lifts
//! that hold itself, and that lift — the machine's, not a person's —
//! re-arms the once-mark ([`boss_jobs::car_fold::retirement_hold_lift`]),
//! so a pass killed after it is held again too (review 36e38740 M1).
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
use serde_json::Value;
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
        let aboard: Vec<&Value> = cars
            .iter()
            .filter(|c| md(c, "train") == train && md(c, "merged") == "true")
            .collect();
        for carrier in aboard.iter().copied() {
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
        // A CARRIER THAT CLOSED BEFORE THIS PASS LISTED IT, OR WHOSE OWN
        // ARRIVAL WAS NEVER ANSWERED (car 2's follow-up (1), backlog
        // 6e6ab9ac, 2026-12-11). The loop above reaches a folded car only
        // through a carrier listed OPEN aboard THIS train, and
        // `jobs.run-car-probes` closes a carrier on the same arrival: when
        // it ran first, the folded car stood held at the dock until a
        // person ran `boss car retire --carried-by`, and an arrival acked
        // or dead-lettered before its pass retired the car left it to no
        // later arrival. So every arrival also reads, by id, the carrier of
        // each open folded car the loop above did not judge.
        let carriers: Vec<&str> = aboard
            .iter()
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .collect();
        for id in cars
            .iter()
            .filter(|c| car_fold::folded_into(c).is_some_and(|into| !carriers.contains(&&*into)))
            .filter_map(|c| c.get("id").and_then(Value::as_str))
            .filter(|id| !done.iter().any(|d| d == id))
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            if self.retire_by_its_carrier(&id, train, rule).await? {
                done.push(id);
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

    /// A car still folded into a carrier this arrival did not list aboard
    /// it, from a FRESH read: retired when its carrier — read by id, open
    /// or closed — rode a train that reads ARRIVED on the record (this
    /// one, or an earlier one by its own row: [`car_fold::train_arrived`]) and
    /// [`car_fold::carried_home`] judges the carriage, exactly as the
    /// carriers aboard this train are judged. `true` once retired.
    ///
    /// The arrival, not the merge marker, for the reason the module says:
    /// it is the moment no merge-lost arm can still unland the carrier
    /// (design d812f1b7). Anything unread or unjudged leaves the car as
    /// it stands — folded and held, its hold one no release lifts — and is
    /// logged rather than returned, so one carrier or train that cannot
    /// be read does not stop the cars after it. Only a write that fails
    /// part-way is the pass's error, for a redelivery to resume.
    async fn retire_by_its_carrier(
        &self,
        id: &str,
        train: &str,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let judged = async {
            let folded = self
                .read_car(id, rule)
                .await
                .map_err(|e| format!("it could not be read again: {e}"))?;
            if !car::is_open(&folded) {
                return Err("it is closed already".to_string());
            }
            let into = car_fold::folded_into(&folded)
                .ok_or_else(|| "it is no longer folded".to_string())?;
            let carrier = self
                .read_car(&into, rule)
                .await
                .map_err(|e| format!("its carrier car {into} could not be read: {e}"))?;
            let rode = md(&carrier, "train");
            if rode.is_empty() {
                return Err(format!("its carrier car {into} names no train"));
            }
            if rode != train {
                let t = self
                    .read_car(rode, rule)
                    .await
                    .map_err(|e| format!("its carrier's train {rode} could not be read: {e}"))?;
                if !car_fold::train_arrived(&t) {
                    return Err(format!("its carrier's train {rode} has not arrived"));
                }
            }
            let r = car_fold::carried_home(&folded, &carrier)?;
            let w = car_retire::retire_writes(&folded, &r)?;
            Ok((folded, w))
        };
        match judged.await {
            Ok((folded, w)) => self.apply(id, &folded, &w, rule).await,
            Err(why) => {
                tracing::info!(rule = %rule, car = %id, "left folded: {why}");
                Ok(false)
            }
        }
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

    /// `w`'s writes, in the plan's one order
    /// ([`car_retire::RetireWrites::in_order`]); `true` once the car reads
    /// its `landed-twin` terminal completed.
    async fn apply(
        &self,
        id: &str,
        read: &Value,
        w: &car_retire::RetireWrites,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        use car_retire::RetireWrite;
        let base = self.base();
        let slug = car_retire::LANDED_TWIN_SLUG;
        let patch = reqwest::Method::PATCH;
        let mut lifted = None;
        for write in w.in_order(read, car_retire::Retirer::Machine) {
            match write {
                RetireWrite::Evidence(outcome) => {
                    let url = format!("{base}{}", outcome.merge_path(id));
                    write_json(&self.client, patch.clone(), &url, &outcome.metadata, rule).await?;
                }
                RetireWrite::Unfold(unfold) => {
                    if self.send_judged(id, &unfold, rule).await? == Judged::Moved {
                        tracing::info!(rule = %rule, car = %id, "its fold changed since this \
                            read — undone, or folded again — so it is not retired; the evidence \
                            on `{slug}` is all that was written");
                        return Ok(false);
                    }
                }
                RetireWrite::LiftHold(lift) => {
                    if self.send_judged(id, &lift, rule).await? == Judged::Moved {
                        tracing::info!(rule = %rule, car = %id, "its hold changed since this \
                            read, so it was not lifted and the car is not retired yet");
                        return Ok(false);
                    }
                    lifted = Some(lift);
                }
                RetireWrite::Marker(marker) => {
                    let url = format!("{base}/api/jobs/{id}/metadata");
                    if let Err(e) =
                        write_json(&self.client, patch.clone(), &url, marker, rule).await
                    {
                        // PUT THE BRAKE BACK: an unheld, unfolded car whose
                        // commits are already on main would board the next
                        // train on an empty diff. Judged on the step as this
                        // pass left it; a redelivery then resumes from the
                        // record the unfold left.
                        self.put_hold_back(id, read, w, lifted.as_ref(), rule).await;
                        return Err(e);
                    }
                }
                RetireWrite::Complete(outcome) => {
                    if !w.completed(&self.read_car(id, rule).await?) {
                        let url = format!("{base}{}", outcome.status_path(id));
                        let put = reqwest::Method::PUT;
                        write_json(&self.client, put, &url, &outcome.status_body, rule).await?;
                    }
                }
            }
        }
        if !w.completed(&self.read_car(id, rule).await?) {
            return Err(HandlerError::Downstream(format!(
                "car {id}: every write was answered but its `{slug}` terminal does not read \
                 completed — redelivering to finish it"
            )));
        }
        tracing::info!(rule = %rule, car = %id, "retired landed-twin: its carrier landed");
        Ok(true)
    }

    /// One judged merge of the plan's onto the step it names — the fold's
    /// end, the hold lift, or its put-back.
    async fn send_judged(
        &self,
        id: &str,
        w: &car_fold::FoldWrites,
        rule: &str,
    ) -> Result<Judged, HandlerError> {
        write_json_expecting(
            &self.client,
            reqwest::Method::PATCH,
            &format!(
                "{}/api/jobs/{id}/steps/{}/metadata",
                self.base(),
                w.review_step
            ),
            &w.body,
            &w.expect,
            rule,
        )
        .await
    }

    /// What `lift` took off — the hold, and a once-mark it re-armed —
    /// judged on the step as the lift left it (review 36e38740 M1). The
    /// machine's put-back leaves the fold ended, so a redelivery resumes
    /// from the unfold record ([`car_retire::Retirer::Machine`]).
    async fn put_hold_back(
        &self,
        id: &str,
        read: &Value,
        w: &car_retire::RetireWrites,
        lift: Option<&car_fold::FoldWrites>,
        rule: &str,
    ) {
        let Some(back) = w.put_back(read, lift, car_retire::Retirer::Machine) else {
            return;
        };
        let back = self.send_judged(id, &back, rule).await;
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
    use serde_json::json;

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

    /// A car reserved for a person or stopped by one is left exactly as it
    /// was found, its proof and its carrier's landing both good: no write
    /// on it is refused half way (backlog 36845335).
    #[tokio::test]
    async fn a_reserved_or_stopped_car_gets_no_write_when_its_carrier_arrives() {
        for (key, value) in [
            (car::RELEASER, json!("emp-david")),
            (car::OPERATOR_STOP, json!(true)),
        ] {
            let s = folded_into_a_carrier_boarded_at(H1).await;
            let mut review = read_step(&s, &s.review).await;
            review.metadata[key] = value;
            s.jobs.update_step(&review).await.unwrap();
            let before = (job_md(&s).await, read_step(&s, &s.twin).await.metadata);
            let retired = JobsRetireFoldedCars::new(&s.base)
                .retire_carried(TRAIN, "test")
                .await
                .unwrap();
            assert!(retired.is_empty(), "{key}: {retired:?}");
            assert_eq!(read_step(&s, &s.review).await.metadata, review.metadata);
            assert_eq!(
                (job_md(&s).await, read_step(&s, &s.twin).await.metadata),
                before,
                "{key}"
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
                "hold_released": {"by": "emp-david"}}),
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

    /// REVIEW 36e38740 M1 (on landed car d8f532f0): the once-mark was
    /// spent with no person releasing. Held again once, the carriage
    /// judged again, and the pass finishing the retirement lifted that
    /// hold and was killed before its marker; the carriage then could not
    /// be judged, and no arrival would hold the car again — it stood
    /// unheld at the dock for good. The machine's own lift re-arms the
    /// mark, so the brake goes back on, and a person's release of THAT
    /// hold is still final.
    #[tokio::test]
    async fn a_finishing_pass_killed_after_its_hold_lift_is_held_again() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000005";
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        killed_after_its_unfold(&s, &h, true).await;
        carrier_closes(&s, true).await;
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let (held, _) = held_or_retired(&s).await;
        assert!(held);

        // The carriage judges again; the finishing pass lifts the hold
        // and dies before its marker (no in-process restore runs).
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = Value::Null;
        s.jobs.update_job(&c).await.unwrap();
        let read = h.read_car(&s.car.to_string(), "test").await.unwrap();
        let lift = car_fold::retirement_hold_lift(
            &read,
            &s.review.to_string(),
            car_retire::Retirer::Machine,
        );
        let lifted = h
            .send_judged(&s.car.to_string(), &lift, "test")
            .await
            .unwrap();
        assert_eq!(lifted, Judged::Written);

        // The carriage cannot be judged again: the brake goes back on.
        carrier_closes(&s, true).await;
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let (held, done) = held_or_retired(&s).await;
        assert!(held && !done);

        // A person's release of that hold stays final.
        write_json(
            &h.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{}/steps/{}/metadata", s.base, s.car, s.review),
            &json!({"hold": null, "operator_stop": null,
                "hold_released": {"by": "emp-david"}}),
            "t",
        )
        .await
        .unwrap();
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let review = read_step(&s, &s.review).await.metadata;
        assert!(
            review.get("hold").is_none(),
            "held over a release: {review}"
        );
    }

    /// REVIEW 9f330d3b F1 (on car 48e5a452): held again once, then folded
    /// again — the fold writes only its own keys, so the old unfold record
    /// and its held-again mark stand beside the new fold. On the carrier's
    /// arrival the pass's unfold replaces that record, and a hold lift
    /// judged on the pass's FIRST read expected the old record, answered
    /// `step_changed` and left the car unretired with no writer competing.
    /// The lift is judged on the step as the unfold left it, in ONE pass.
    #[tokio::test]
    async fn a_car_folded_again_after_it_was_held_again_retires_on_one_arrival() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000006";
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        killed_after_its_unfold(&s, &h, true).await;
        // The carriage cannot be judged — the carrier reads unlanded — so
        // the next arrival holds the car again, marking its unfold record.
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = json!("true");
        s.jobs.update_job(&c).await.unwrap();
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let (held, _) = held_or_retired(&s).await;
        assert!(held);

        // The carrier stands landed again, and the held car is folded into
        // it again: the fold's own keys, its hold and old record kept. A
        // claim of its own, so the record the retirement's unfold writes
        // differs from the one it replaces even with the held-again mark
        // carried into it (review 71ad5a3d F2).
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = Value::Null;
        s.jobs.update_job(&c).await.unwrap();
        write_json(
            &h.client,
            reqwest::Method::PATCH,
            &format!("{}/api/jobs/{}/steps/{}/metadata", s.base, s.car, s.review),
            &json!({
                (car_fold::FOLDED_INTO): s.carrier.to_string(),
                (car_fold::FOLD_EVIDENCE): "1 commit(s) carried by car a4d3f84e",
                (car_fold::FOLD_CLAIM): "t2",
                (car_fold::FOLD_HEADS): {"source": SRC, "carrier": H1},
            }),
            "t",
        )
        .await
        .unwrap();
        let refolded = read_step(&s, &s.review).await.metadata;
        assert!(
            refolded[car_fold::UNFOLDED]
                .get(car_fold::HELD_AGAIN)
                .is_some(),
            "the shape the review named: {refolded}"
        );

        let retired = h.retire_carried(TRAIN, "test").await.unwrap();
        assert_eq!(retired, vec![s.car.to_string()], "one arrival retires it");
        let (_, done) = held_or_retired(&s).await;
        assert!(done);
        let review = read_step(&s, &s.review).await.metadata;
        assert!(review.get("hold").is_none(), "{review}");
        assert!(review.get(car_fold::FOLDED_INTO).is_none(), "{review}");
        assert_eq!(job_md(&s).await[car_retire::LANDED_TWIN_MARKER], "true");
    }

    /// REVIEW 71ad5a3d F2 (on car 48e5a452): held again once, folded
    /// again, and the retirement through the new fold lifted the hold and
    /// then its marker RETURNED an error. The put-back restored the
    /// held-again hold, but the retirement's unfold had written a fresh
    /// record without its mark — so a person's release of that same hold,
    /// which the hold's own reason promises is final, was held over by the
    /// next arrival that could not judge the carrier. The mark rides with
    /// its hold into the new record, comes off with it on the machine's
    /// lift, and goes back with it on the put-back.
    #[tokio::test]
    async fn a_persons_release_after_a_refolded_retirements_marker_error_is_final() {
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000007";
        const LAST: &str = "7a1e0000-0000-4000-8000-000000000008";
        let s = folded_into_a_carrier_boarded_at(H1).await;
        let h = JobsRetireFoldedCars::new(&s.base);
        let id = s.car.to_string();
        killed_after_its_unfold(&s, &h, true).await;
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = json!("true");
        s.jobs.update_job(&c).await.unwrap();
        assert!(h.retire_carried(LATER, "test").await.unwrap().is_empty());
        let held_again = read_step(&s, &s.review).await.metadata["hold"].clone();
        assert!(held_again.is_string(), "held again once");

        // Landed again, and folded again over the held-again hold.
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["unlanded"] = Value::Null;
        s.jobs.update_job(&c).await.unwrap();
        let review_path = format!("{}/api/jobs/{}/steps/{}/metadata", s.base, s.car, s.review);
        write_json(
            &h.client,
            reqwest::Method::PATCH,
            &review_path,
            &json!({
                (car_fold::FOLDED_INTO): s.carrier.to_string(),
                (car_fold::FOLD_EVIDENCE): "1 commit(s) carried by car a4d3f84e",
                (car_fold::FOLD_CLAIM): "t2",
                (car_fold::FOLD_HEADS): {"source": SRC, "carrier": H1},
            }),
            "t",
        )
        .await
        .unwrap();

        // The retirement's unfold and hold lift land; its marker returns
        // an error (the door refuses a body that is not an object).
        let read = h.read_car(&id, "test").await.unwrap();
        let carrier = h.read_car(&s.carrier.to_string(), "test").await.unwrap();
        let mut w = car_fold::carried_home(&read, &carrier)
            .and_then(|r| car_retire::retire_writes(&read, &r))
            .unwrap();
        w.marker = json!("not an object");
        assert!(h.apply(&id, &read, &w, "test").await.is_err());
        let restored = read_step(&s, &s.review).await.metadata;
        assert_eq!(
            restored["hold"], held_again,
            "the brake is back: {restored}"
        );
        assert!(restored.get(car_fold::FOLDED_INTO).is_none(), "{restored}");
        assert_eq!(
            restored[car_fold::UNFOLDED]["heads"]["carrier"],
            H1,
            "the new fold's proof is kept: {restored}"
        );

        // A person releases that hold with the bare `boss release`.
        write_json(
            &h.client,
            reqwest::Method::PATCH,
            &review_path,
            &json!({"hold": null, "operator_stop": null,
                "hold_released": {"by": "emp-david"}}),
            "t",
        )
        .await
        .unwrap();
        let released = read_step(&s, &s.review).await.metadata;

        // The carrier cannot be judged; no arrival holds the car again.
        carrier_closes(&s, true).await;
        for _ in 0..2 {
            assert!(h.retire_carried(LAST, "test").await.unwrap().is_empty());
            let review = read_step(&s, &s.review).await.metadata;
            assert!(
                review.get("hold").is_none(),
                "held over a person's release: {review}"
            );
            assert_eq!(review, released);
        }
    }

    /// A pr-train packet in `status`, closed through `outcome` when it
    /// has one, and the carrier moved aboard it: the train a later
    /// arrival reads by id to judge whether the carrier's landing is the
    /// one no merge-lost arm can still undo.
    async fn carrier_aboard_a_train(
        s: &Served,
        status: boss_core::job::JobStatus,
        outcome: Option<&str>,
    ) -> String {
        let mut t = boss_core::job::Job::new(
            "pr-train",
            boss_core::job::Subject::new("custom", "train/2026-12-11-2113"),
            "a train",
            "automation:train-conductor",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
        );
        t.status = status;
        t.metadata = outcome.map_or_else(|| json!({}), |o| json!({"outcome": o}));
        s.jobs.create_job(&t).await.unwrap();
        let mut c = s.jobs.get_job(&s.carrier).await.unwrap().unwrap();
        c.metadata["train"] = json!(t.id.to_string());
        s.jobs.update_job(&c).await.unwrap();
        t.id.to_string()
    }

    /// CAR 2's FOLLOW-UP (1), backlog 6e6ab9ac (2026-12-11):
    /// `jobs.run-car-probes` closes a carrier on the SAME arrival this
    /// handler answers, and this pass found folded cars only through
    /// carriers listed OPEN — so when the probes ran first, the folded car
    /// stood held at the dock until a person ran `boss car retire
    /// --carried-by`. The arrival now reads that carrier by id.
    #[tokio::test]
    async fn a_carrier_closed_before_the_pass_listed_it_still_retires_its_folded_car() {
        let s = folded_into_a_carrier_boarded_at(H1).await;
        carrier_closes(&s, false).await;

        let retired = JobsRetireFoldedCars::new(&s.base)
            .retire_carried(TRAIN, "test")
            .await
            .unwrap();
        assert_eq!(retired, vec![s.car.to_string()]);
        let (_, done) = held_or_retired(&s).await;
        assert!(done);
        let md = job_md(&s).await;
        assert_eq!(md[car_retire::LANDED_TWIN_MARKER], "true", "{md}");
        assert_eq!(md[car_retire::CARRIED_BY], CARRIER_BRANCH, "{md}");
        let review = read_step(&s, &s.review).await.metadata;
        assert!(review.get(car_fold::FOLDED_INTO).is_none(), "{review}");
        assert!(review.get("hold").is_none(), "{review}");
    }

    /// FOLLOW-UP (1)'s other half: an arrival acked or dead-lettered
    /// before its pass retired the folded car left it to no later arrival.
    /// A later arrival now retires it once the carrier's own train reads
    /// ARRIVED on the record — the carrier open or closed.
    #[tokio::test]
    async fn a_later_arrival_retires_a_car_whose_carriers_train_arrived() {
        use boss_core::job::JobStatus::Closed;
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000006";
        for closed in [false, true] {
            let s = folded_into_a_carrier_boarded_at(H1).await;
            carrier_aboard_a_train(&s, Closed, Some("arrived")).await;
            if closed {
                carrier_closes(&s, false).await;
            }
            let retired = JobsRetireFoldedCars::new(&s.base)
                .retire_carried(LATER, "test")
                .await
                .unwrap();
            assert_eq!(retired, vec![s.car.to_string()], "closed {closed}");
            let (_, done) = held_or_retired(&s).await;
            assert!(done, "closed {closed}");
        }
    }

    /// No evidence is not a pass: a carrier whose train is still in
    /// transit, was cancelled, or cannot be read, leaves its folded car
    /// folded and HELD exactly as it was — and the pass answers, so one
    /// unread train does not stop the cars after it.
    #[tokio::test]
    async fn a_carrier_whose_train_has_not_arrived_leaves_its_car_folded_and_held() {
        use boss_core::job::JobStatus::{Closed, Open};
        const LATER: &str = "7a1e0000-0000-4000-8000-000000000007";
        for (status, outcome) in [
            (Some(Open), None),
            (Some(Closed), Some("cancelled")),
            (None, None),
        ] {
            let s = folded_into_a_carrier_boarded_at(H1).await;
            if let Some(status) = status {
                carrier_aboard_a_train(&s, status, outcome).await;
            }
            carrier_closes(&s, false).await;
            let before = read_step(&s, &s.review).await.metadata;
            let retired = JobsRetireFoldedCars::new(&s.base)
                .retire_carried(LATER, "test")
                .await
                .unwrap();
            assert!(retired.is_empty(), "{status:?} {outcome:?}: {retired:?}");
            assert_eq!(read_step(&s, &s.review).await.metadata, before);
            let (held, done) = held_or_retired(&s).await;
            assert!(held && !done, "{status:?} {outcome:?}");
        }
    }
}
