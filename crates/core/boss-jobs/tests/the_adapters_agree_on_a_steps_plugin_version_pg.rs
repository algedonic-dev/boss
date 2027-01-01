//! Both adapters stamp a new step with the plugin version that serves
//! its kind (backlog 82448947).
//!
//! The Pg step INSERT has always snapshotted `step_plugins`' active
//! version into a step written with `step_plugin_version = 0`, so a
//! plugin republished later does not change which bundle an open step
//! renders against. The port stated none of it and the in-memory
//! adapter stored the caller's zero, so a test against the port saw a
//! different step than production wrote. One body of assertions, run
//! against each adapter over the step-plugin registry it reads, so the
//! two cannot drift apart again without this file naming which one
//! moved (CLAUDE.md §9a).

use std::sync::Arc;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{STEP_CREATED, step_state_payload};
use boss_jobs::{
    InMemoryJobs, InMemoryStepPlugins, JobsRepository, PgJobs, PgStepPlugins, StepPluginRegistry,
    StepPluginSpec,
};
use boss_testing::TestDb;
use chrono::{NaiveDate, Utc};
use uuid::Uuid;

/// A jobs adapter beside the step-plugin registry it reads.
type Stamping<R> = (R, Arc<dyn StepPluginRegistry>);

boss_testing::adapters_agree! {
    adapters {
        in_memory => {
            let registry = Arc::new(InMemoryStepPlugins::new());
            let repo = InMemoryJobs::new().with_step_plugins(registry.clone());
            ((repo, registry as Arc<dyn StepPluginRegistry>), ())
        },
        postgres => {
            let db = TestDb::new().await;
            let registry: Arc<dyn StepPluginRegistry> =
                Arc::new(PgStepPlugins::new(db.pool.clone()));
            ((PgJobs::new(db.pool.clone()), registry), db)
        },
    }
    cases {
        a_new_step_is_stamped_with_the_version_that_serves_its_kind,
    }
}

/// A kind a plugin is published for in the test, and one nothing
/// serves — neither exists in the migrations' own plugin rows.
const SERVED: &str = "emerald-inspection";
const UNSERVED: &str = "a-kind-no-plugin-serves";

fn job(id: JobId) -> Job {
    Job {
        id,
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "field-service",
            Subject::new("asset", "SYS-1"),
            "Inspect",
            "emp-owner",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 25).unwrap(),
        )
    }
}

fn author() -> ActorId {
    ActorId::Human("emp-cto".into())
}

async fn publish_a_version(registry: &dyn StepPluginRegistry) -> i32 {
    let spec = StepPluginSpec::draft(
        SERVED,
        "Emerald inspection",
        "qa",
        "emerald-inspection.js",
        serde_json::json!({}),
    );
    registry
        .create_draft(spec, &author(), Utc::now())
        .await
        .expect("draft");
    registry
        .publish(SERVED, &author(), Utc::now())
        .await
        .expect("publish")
        .version
}

async fn stored_version<R: JobsRepository>(repo: &R, step: &Step) -> i32 {
    repo.get_step(&step.id)
        .await
        .expect("read step")
        .expect("step exists")
        .step_plugin_version
}

async fn a_new_step_is_stamped_with_the_version_that_serves_its_kind<R: JobsRepository>(
    (repo, registry): &Stamping<R>,
    adapter: &str,
) {
    let registry = registry.as_ref();
    // Two published versions, so the stamp cannot pass as a default 1.
    publish_a_version(registry).await;
    let active = publish_a_version(registry).await;
    assert_eq!(active, 2, "{adapter}: the fixture publishes v2");

    // Admission: the whole-packet path.
    let job_id = JobId::from_uuid(Uuid::new_v4());
    let admitted = Step::new(job_id, SERVED, "Inspect at admission", 0);
    let unserved = Step::new(job_id, UNSERVED, "Nothing serves this kind", 1);
    let mut chosen = Step::new(job_id, SERVED, "Carries its own version", 2);
    chosen.step_plugin_version = 7;
    let steps = vec![admitted.clone(), unserved.clone(), chosen.clone()];
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into()));
    let step_events: Vec<_> = steps
        .iter()
        .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
        .collect();
    let job = job(job_id);
    let birth = stamp.event(
        boss_jobs::events::JOB_CREATED,
        serde_json::to_value(&job).expect("job birth"),
    );
    let admission = repo
        .create_job_with_steps_at(&job, &steps, Utc::now(), &[birth], &step_events)
        .await
        .expect("admit the packet");
    assert_eq!(admission, boss_jobs::Admission::Admitted);

    assert_eq!(
        stored_version(repo, &admitted).await,
        active,
        "{adapter}: a step written at version 0 is stamped with the active plugin version"
    );
    assert_eq!(
        stored_version(repo, &unserved).await,
        0,
        "{adapter}: a kind no plugin serves stays at 0"
    );
    assert_eq!(
        stored_version(repo, &chosen).await,
        7,
        "{adapter}: a caller-supplied non-zero version wins over the lookup"
    );

    // The single-step path writes through the same rule.
    let added = Step::new(job_id, SERVED, "Added after admission", 3);
    repo.add_step_at(&added, Utc::now(), &[])
        .await
        .expect("add step");
    assert_eq!(
        stored_version(repo, &added).await,
        active,
        "{adapter}: add_step_at stamps as admission does"
    );

    // The stamp is a snapshot: retiring the plugin moves no existing
    // step, and a step written after it finds nothing to stamp.
    registry
        .retire(SERVED, &author(), Utc::now())
        .await
        .expect("retire");
    let after_retire = Step::new(job_id, SERVED, "Added after the retire", 4);
    repo.add_step_at(&after_retire, Utc::now(), &[])
        .await
        .expect("add step");
    assert_eq!(
        stored_version(repo, &admitted).await,
        active,
        "{adapter}: a stamped step keeps its version when the plugin moves"
    );
    assert_eq!(
        stored_version(repo, &after_retire).await,
        0,
        "{adapter}: with no active plugin the step is written at 0"
    );
}
