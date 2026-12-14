//! The retained audit and outbox sources through the real PostgreSQL adapter.
#![cfg(feature = "postgres")]

use boss_jobs::{JobsRepository, PgJobs};

#[path = "support/delivery_evidence_fixture.rs"]
mod delivery_evidence_fixture;
use delivery_evidence_fixture::{admit_delivery_fixture, delivery_job};

#[tokio::test(flavor = "multi_thread")]
async fn delivery_evidence_history_counts_the_audit_and_outbox_copies_once() {
    use boss_core::partition::Partition;
    use boss_jobs::agent_runs::evidence_only::{DeliveryEvidence, classify_delivery};
    use serde_json::json;

    let db = boss_testing::TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let run = delivery_job("agent-run", json!({"profile": "builder"}));
    let run_id = run.id.to_string();
    let prefixed = format!("{run_id}-{}", "x".repeat(4096));
    // Backlog c6a95b41: the indexed lookup keys on a bounded prefix, so
    // retained lookalikes may share its key with the exact run; only exact
    // identity counts. The shadow and legacy simulated partitions keep
    // histories of their own, and another kind is not a car.
    for (kind, payload) in [
        (
            "jobs.job.created",
            json!({"id": prefixed, "kind": "agent-run"}),
        ),
        (
            "jobs.job.updated",
            json!({
                "id": uuid::Uuid::new_v4(),
                "kind": "ship-a-change",
                "metadata": {"agent_run": prefixed},
            }),
        ),
        (
            "jobs.job.updated",
            json!({
                "id": uuid::Uuid::new_v4(),
                "kind": "ship-a-change",
                "metadata": {"agent_run": [run_id]},
            }),
        ),
        (
            "jobs.job.updated",
            json!({
                "id": uuid::Uuid::new_v4(),
                "kind": "ship-a-change",
                "_partition": "shadow",
                "metadata": {"agent_run": run_id},
            }),
        ),
        (
            "jobs.job.updated",
            json!({
                "id": uuid::Uuid::new_v4(),
                "kind": "ship-a-change",
                "_simulated": true,
                "metadata": {"agent_run": run_id},
            }),
        ),
        (
            "jobs.job.updated",
            json!({
                "id": uuid::Uuid::new_v4(),
                "kind": "gate-run",
                "metadata": {"agent_run": run_id},
            }),
        ),
    ] {
        sqlx::query(
            "INSERT INTO event_outbox(event_id,timestamp,source,kind,payload)
             VALUES(gen_random_uuid(), now(), 'jobs', $1, $2)",
        )
        .bind(kind)
        .bind(payload)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    assert_eq!(
        classify_delivery(&jobs, &run).await.evidence,
        DeliveryEvidence::Unread
    );
    admit_delivery_fixture(&jobs, &run).await;
    let read = classify_delivery(&jobs, &run).await;
    assert_eq!(read.evidence, DeliveryEvidence::Absent, "{read:?}");
    for partition in [Partition::Shadow, Partition::Simulated] {
        let mut partitioned_run = run.clone();
        partitioned_run.partition = partition;
        let read = classify_delivery(&jobs, &partitioned_run).await;
        assert_eq!(read.evidence, DeliveryEvidence::Present, "{read:?}");
    }
    let mut missing_simulated = delivery_job("agent-run", json!({"profile": "builder"}));
    missing_simulated.partition = Partition::Simulated;
    admit_delivery_fixture(&jobs, &missing_simulated).await;
    let read = classify_delivery(&jobs, &missing_simulated).await;
    assert_eq!(read.evidence, DeliveryEvidence::Unread, "{read:?}");

    let mut car = delivery_job("ship-a-change", json!({"agent_run": run.id.to_string()}));
    let birth_id = admit_delivery_fixture(&jobs, &car).await;
    car.metadata["agent_run"] = json!(uuid::Uuid::new_v4());
    jobs.update_job(&car)
        .await
        .expect("current builder changed");

    let counted = |reading| {
        let reading = serde_json::to_value(reading).unwrap();
        assert_eq!(reading["evidence"], "present");
        assert_eq!(reading["sources"]["cars"]["count"], 0);
        assert_eq!(reading["sources"]["car_history"]["count"], 1);
    };
    counted(classify_delivery(&jobs, &run).await);
    sqlx::query(
        "INSERT INTO audit_log(event_id,timestamp,source,kind,payload)
         SELECT event_id,timestamp,source,kind,payload FROM event_outbox WHERE event_id=$1",
    )
    .bind(birth_id)
    .execute(&db.pool)
    .await
    .unwrap();
    counted(classify_delivery(&jobs, &run).await);
}
