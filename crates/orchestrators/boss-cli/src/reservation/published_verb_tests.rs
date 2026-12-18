//! The published command lines against the real jobs router (backlog
//! c3e83668's finish line): the shipped protocols, the login door, an
//! agents registry and a people roster, all in memory. Until this fixture
//! nothing called `request`, so a wrong path or packet kind in it passed
//! every test (review 6c16c04e, A1). Only the founder's passkey ceremony
//! is stood in for: its stamp is written to the store.

use super::*;
use boss_core::job::{Assurance, Job, JobId, JobStatus, SignOffStamp, Step, StepStatus};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobFilter, JobsRepository, WorkflowRegistry};
use clap::Parser;
use std::sync::{Arc, Mutex};

const ALIAS: &str = "codex@algedonic.dev";
const OWNER: &str = "agent-codex";
const FOUNDER: &str = "emp-david";
const HOLD: &str = "Hold for `x`.\n  Two spaces, \"quotes\" and a tail. ";
const LATER: &str = "2099-01-01T00:00:00Z";

struct People;

#[async_trait::async_trait]
impl boss_jobs::owner_resolution::RosterLookup for People {
    async fn active_holders(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(vec![FOUNDER.into()])
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == FOUNDER)
    }
    async fn native_person_exists(&self, id: &str) -> Result<bool, String> {
        Ok(id == FOUNDER)
    }
    async fn person_holds_address(&self, address: &str, _: &str) -> Result<bool, String> {
        Ok(address == "david@algedonic.dev")
    }
}

/// Every request that is not a read, as the server received it.
type Writes = Arc<Mutex<Vec<(String, Value)>>>;

async fn keep_writes(
    axum::extract::State(writes): axum::extract::State<Writes>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    if parts.method != Method::GET {
        writes.lock().unwrap().push((
            format!("{} {}", parts.method, parts.uri),
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ));
    }
    next.run(axum::extract::Request::from_parts(parts, bytes.into()))
        .await
}

struct Estate {
    jobs: Arc<InMemoryJobs>,
    wire: Wire,
    writes: Writes,
    car: Uuid,
}

impl Estate {
    /// One open car whose review step is held and reserved for the alias.
    async fn with_a_legacy_reservation() -> Self {
        let jobs = Arc::new(InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
        let kinds = Arc::new(InMemoryWorkflows::for_fixture());
        for spec in boss_jobs::registry::seedable_platform_workflows() {
            kinds.seed(spec).expect("seed platform kind");
        }
        let agents = Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-claude", ["claude@algedonic.dev"])
                .with_agent(OWNER, [ALIAS]),
        );
        let state = boss_jobs::http::JobsApiState {
            kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
            agents: Some(agents.clone()),
            roster: Some(Arc::new(People)),
            ..boss_jobs::http::JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher.clone(),
                Arc::new(
                    boss_policy_client::FakePolicyClient::builder()
                        .with_default_rules()
                        .build(),
                ),
                Arc::new(boss_clock_client::WallClockClient),
            )
        };
        let door = Arc::new(boss_jobs::agents::LoginDoor::new(agents, publisher));
        let writes = Writes::default();
        let app = boss_jobs::http::router(state)
            .layer(axum::middleware::from_fn_with_state(
                door,
                boss_jobs::agents::resolve_login,
            ))
            .layer(axum::middleware::from_fn_with_state(
                writes.clone(),
                keep_writes,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let wire = Wire::at(
            base,
            Some(crate::identity::Caller {
                id: ALIAS.into(),
                source: crate::identity::Source::Env,
            }),
        )
        .unwrap();
        let car = held_car(&jobs).await;
        Self {
            jobs,
            wire,
            writes,
            car,
        }
    }

    /// Run one `boss reservation …` line as clap reads it. The whole CLI's
    /// parser is larger in a debug build than what a test thread's stack
    /// has left under an async test, so it parses on a thread of its own.
    async fn boss(&self, args: &[&str]) -> Result<String> {
        let line: Vec<String> = ["boss", "reservation"]
            .iter()
            .chain(args)
            .map(ToString::to_string)
            .collect();
        let action = std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(move || match crate::Cli::try_parse_from(line)?.command {
                crate::Commands::Reservation(Cmd::Reservation { action }) => anyhow::Ok(action),
                _ => bail!("the line is not a reservation verb"),
            })?
            .join()
            .expect("the line parses")?;
        Box::pin(run(&self.wire, action)).await
    }

    async fn request(&self, expires_at: &str) -> Result<String> {
        self.boss(&[
            "request",
            &self.car.to_string(),
            "--new-releaser",
            OWNER,
            "--expires-at",
            expires_at,
            "--why",
            "It names a login.",
        ])
        .await
    }

    async fn apply(&self, approval: Uuid) -> Result<String> {
        let (car, approval) = (self.car.to_string(), approval.to_string());
        self.boss(&["apply", &car, "--approval", &approval]).await
    }

    /// The writes the server has received since this was last asked.
    fn written(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.writes.lock().unwrap())
    }

    /// The one write `apply` may send, refused or not.
    fn only_the_approval(&self, approval: Uuid) -> Vec<(String, Value)> {
        vec![(
            format!(
                "POST /api/jobs/{}/release-reservation/corrections",
                self.car
            ),
            json!({ "approval": approval }),
        )]
    }

    async fn review(&self) -> Step {
        self.jobs
            .list_steps(&JobId::from_uuid(self.car))
            .await
            .unwrap()
            .remove(0)
    }

    async fn packets(&self) -> Vec<Job> {
        let (jobs, _) = self
            .jobs
            .list_jobs(&JobFilter::default(), 50, 0)
            .await
            .unwrap();
        jobs.into_iter()
            .filter(|job| job.kind == CORRECTION_KIND)
            .collect()
    }

    async fn put(&self, step: &Step) {
        let (_, version) = self
            .jobs
            .get_step_versioned(&step.id)
            .await
            .unwrap()
            .unwrap();
        self.jobs
            .update_step_if_unchanged_at(step, version, Utc::now(), &[])
            .await
            .unwrap();
    }

    /// The founder's passkey stamp over the approve step the filing made.
    async fn sign(&self, packet: &Job) {
        let mut step = self
            .jobs
            .list_steps(&packet.id)
            .await
            .unwrap()
            .into_iter()
            .find(|step| step.spec_slug.as_deref() == Some("approve"))
            .unwrap();
        step.metadata["decision"] = json!("approved");
        self.put(&step).await;
        let stamp = SignOffStamp {
            authority_id: FOUNDER.into(),
            role: "platform-admin".into(),
            stamped_at: Utc::now(),
            shape_hash: boss_core::job::step_shape_hash(&step.title, &step.metadata),
            assurance: Assurance::Presence,
            presence_nonce: Some("nonce".into()),
            voided_at: None,
            voided_by_event: None,
        };
        self.jobs
            .append_sign_off(&step.id, &stamp, &fixture_stamp(), &[])
            .await
            .unwrap();
        let mut step = self.jobs.get_step(&step.id).await.unwrap().unwrap();
        step.status = StepStatus::Completed;
        self.put(&step).await;
        let mut packet = packet.clone();
        packet.status = JobStatus::Closed;
        self.jobs
            .update_job_at(&packet, JobStatus::Open, Utc::now(), &[])
            .await
            .unwrap();
    }
}

fn fixture_stamp() -> boss_core::publisher::EventStamp {
    let by = boss_core::actor::ActorId::Automation("fixture".into());
    boss_core::publisher::EventStamp::new("jobs", by)
}

async fn held_car(jobs: &InMemoryJobs) -> Uuid {
    let id = Uuid::new_v4();
    let mut car = Job::new(
        "ship-a-change",
        boss_core::job::Subject::new("custom", "bosspipeline"),
        "a held car",
        FOUNDER,
        boss_core::job::Priority::Standard,
        Utc::now().date_naive(),
    );
    car.id = JobId::from_uuid(id);
    car.status = JobStatus::Open;
    car.metadata = json!({ "branch": "feat/held" });
    let step: Step = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "job_id": id, "title": boss_jobs::car::REVIEW,
        "spec_slug": boss_jobs::car::REVIEW_SLUG, "status": "ready",
        "metadata": { "hold": HOLD, HOLD_SHA: "a".repeat(40), RELEASER: ALIAS },
    }))
    .unwrap();
    let stamp = fixture_stamp();
    let _ = jobs
        .create_job_with_steps_at(
            &car,
            std::slice::from_ref(&step),
            stamp.timestamp,
            &[stamp.event(
                boss_jobs::events::JOB_CREATED,
                serde_json::to_value(&car).unwrap(),
            )],
            &[stamp.event(
                boss_jobs::events::STEP_CREATED,
                boss_jobs::events::step_state_payload(&step),
            )],
        )
        .await
        .unwrap();
    id
}

fn id_of(packet: &Job) -> Uuid {
    *packet.id.inner().as_uuid()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_published_verb_files_the_packet_and_applies_only_its_signed_approval() {
    let estate = Estate::with_a_legacy_reservation().await;
    let before = estate.review().await;
    let path = format!("/api/jobs/{}/steps/{}/version", estate.car, before.id);
    let fence = estate.wire.call(Method::GET, &path, None).await.unwrap();

    let report = estate.request(LATER).await.unwrap();
    let packets = estate.packets().await;
    let [packet] = packets.as_slice() else {
        panic!("one packet is filed: {packets:?}");
    };
    let filed: Vec<String> = estate.written().into_iter().map(|(to, _)| to).collect();
    assert_eq!(filed, ["POST /api/jobs"], "a request writes one packet");
    assert_eq!(estate.review().await, before, "and nothing on the car");
    for (key, word) in [
        ("car_id", json!(estate.car)),
        ("review_step_id", json!(before.id)),
        ("old_releaser", json!(ALIAS)),
        ("hold_reason", json!(HOLD)),
        ("hold_sha", json!("a".repeat(40))),
        ("step_version", fence.unwrap()["version"].clone()),
        ("new_releaser", json!(OWNER)),
        ("expires_at", json!(LATER)),
    ] {
        assert_eq!(packet.metadata[key], word, "{key}");
    }
    let approval = id_of(packet);
    assert!(report.contains(&approval.to_string()), "{report}");
    assert!(report.contains("passkey"), "{report}");

    let refusal = format!("{:#}", estate.apply(approval).await.unwrap_err());
    assert!(refusal.contains("409"), "{refusal}");
    assert!(refusal.contains("Nothing was written"), "{refusal}");
    assert_eq!(estate.written(), estate.only_the_approval(approval));
    assert_eq!(estate.review().await, before, "unsigned, it moves nothing");

    estate.sign(packet).await;
    let receipt: Value = serde_json::from_str(&estate.apply(approval).await.unwrap()).unwrap();
    assert_eq!(estate.written(), estate.only_the_approval(approval));
    assert_eq!(receipt["replayed"], false);
    assert_eq!(receipt["record"]["approved_by"], json!([FOUNDER]));
    assert_eq!(receipt["record"]["corrected_by"], OWNER);
    let after = estate.review().await;
    assert_eq!(after.metadata[RELEASER], OWNER);
    assert_eq!(after.metadata["hold"], HOLD, "the hold stays");
    assert_eq!(after.metadata[HOLD_SHA], before.metadata[HOLD_SHA]);
    assert_eq!(after.status, before.status);

    // A step takes one correction, so a second ask would spend the
    // founder's passkey on an approval the door can never honour (A2).
    let refusal = format!("{:#}", estate.request(LATER).await.unwrap_err());
    assert!(refusal.contains("already corrected"), "{refusal}");
    assert!(refusal.contains(&approval.to_string()), "{refusal}");
    assert_eq!(estate.written(), [], "and it is refused before filing");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_approval_of_a_step_that_moved_is_refused_and_nothing_else_is_sent() {
    let estate = Estate::with_a_legacy_reservation().await;
    estate.request(LATER).await.unwrap();
    let packet = estate.packets().await.remove(0);
    estate.sign(&packet).await;
    let mut moved = estate.review().await;
    moved.metadata["note"] = json!("written since the request");
    estate.put(&moved).await;
    let before = estate.review().await;
    estate.written();

    let approval = id_of(&packet);
    let refusal = format!("{:#}", estate.apply(approval).await.unwrap_err());
    assert!(refusal.contains("names the step version"), "{refusal}");
    assert_eq!(estate.written(), estate.only_the_approval(approval));
    assert_eq!(estate.review().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_approval_has_expired_is_refused_before_filing() {
    let estate = Estate::with_a_legacy_reservation().await;
    let refusal = format!(
        "{:#}",
        estate.request("2020-01-01T00:00:00Z").await.unwrap_err()
    );
    assert!(refusal.contains("--expires-at"), "{refusal}");
    assert_eq!(estate.written(), []);
    assert!(estate.packets().await.is_empty());
}
