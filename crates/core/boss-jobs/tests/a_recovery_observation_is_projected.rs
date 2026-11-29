//! The two assignment projections carry bounded facts, not whole packets.
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_jobs::{InMemoryJobs, JobsRepository};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

async fn projection<R: JobsRepository>(repo: &R) {
    let now: DateTime<Utc> = "2026-11-23T00:00:00Z".parse().unwrap();
    for (title, metadata, expected) in [
        ("ordinary", Value::Null, None),
        ("object", json!({"private_brief":"never project"}), None),
        (
            "relapse",
            json!({"held_days":null,"recovered_at":null}),
            None,
        ),
        (
            "waiting",
            json!({"held_days":7,"recovered_at":"2026-11-22T00:00:00Z","private_brief":"never project"}),
            Some("waiting"),
        ),
        (
            "elapsed",
            json!({"held_days":7,"recovered_at":"2026-11-16T00:00:00Z"}),
            Some("elapsed"),
        ),
        ("missing instant", json!({"held_days":7}), Some("unknown")),
        (
            "malformed window",
            json!({"held_days":"7","recovered_at":"2026-11-22T00:00:00Z"}),
            Some("unknown"),
        ),
        (
            "contradictory end",
            json!({"held_days":7,"recovered_at":"2026-11-22T00:00:00Z","hold_ended":"already taken"}),
            Some("unknown"),
        ),
        ("string", json!("malformed"), Some("unknown")),
        ("array", json!([]), Some("unknown")),
    ] {
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "observation"),
            title,
            "reader",
            Priority::Scheduled,
            now.date_naive(),
        );
        job.status = JobStatus::Open;
        job.metadata = metadata;
        repo.create_job_at(&job, now, &[]).await.unwrap();
        for (order, status) in [(0, StepStatus::Ready), (1, StepStatus::Active)] {
            let mut step = Step::new(job.id, "task", "Observe", order).with_assignee("reader");
            step.status = status;
            repo.add_step(&step).await.unwrap();
        }
        let selected = repo
            .list_assignments(Some("reader"), &[], 100)
            .await
            .unwrap();
        let bulk = repo.list_assigned_workable(100).await.unwrap();
        for rows in [selected, bulk] {
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|row| row.job_id == job.id)
                .collect();
            assert_eq!(
                rows.len(),
                2,
                "{title}: neither ready nor active work disappears"
            );
            for row in rows {
                assert_eq!(row.step.assignee_id.as_deref(), Some("reader"));
                let actual = row
                    .recovery_window
                    .as_ref()
                    .map(|window| window.reading(Some(now)));
                assert_eq!(
                    actual.as_ref().and_then(|value| value["state"].as_str()),
                    expected,
                    "{title}"
                );
                let encoded = serde_json::to_string(&row).unwrap();
                assert!(!encoded.contains("never project"));
                assert!(
                    !encoded.contains("\"held_days\":"),
                    "raw recovery metadata is not the wire contract"
                );
            }
        }
    }
}

#[tokio::test]
async fn memory_projects_recovery_without_changing_assignment_membership() {
    projection(&InMemoryJobs::new()).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_projects_recovery_without_changing_assignment_membership() {
    let db = boss_testing::TestDb::new().await;
    projection(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}
