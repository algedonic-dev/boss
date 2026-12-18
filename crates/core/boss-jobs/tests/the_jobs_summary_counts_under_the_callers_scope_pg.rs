//! `JobsRepository::count_jobs_by_kind` against Postgres counts under
//! the caller's scope, and its counts are `list_jobs`'s totals.
//!
//! WHY IT EXISTS (backlog 19f08bd6, 2026-09-26). `/api/jobs/summary`
//! counted every packet for any caller because the port took no scope.
//! It now takes the list's `JobScope`, and the Postgres adapter spells
//! the scope as its own SQL — a second statement of the rule, so it is
//! pinned here against the first: for every scope shape and status, the
//! per-kind counts equal what `list_jobs` totals under the same scope.

use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::partition::Partition;
use boss_jobs::port::{JobFilter, JobScope, JobsRepository};
use boss_testing::TestDb;
use chrono::NaiveDate;
use uuid::Uuid;

/// `(kind, owner, subject_kind, subject_id, status)`.
const PACKETS: &[(&str, &str, &str, &str, JobStatus)] = &[
    ("brew-day", "emp-a", "asset", "FV-1", JobStatus::Open),
    ("brew-day", "emp-a", "asset", "FV-1", JobStatus::Closed),
    ("sale", "emp-a", "account", "acct-1", JobStatus::Open),
    ("brew-day", "emp-b", "asset", "FV-2", JobStatus::Open),
    ("sale", "emp-b", "account", "acct-2", JobStatus::Closed),
    ("sale", "emp-c", "account", "acct-1", JobStatus::Open),
    (
        "cellar-check",
        "emp-c",
        "employee",
        "emp-a",
        JobStatus::Open,
    ),
];

fn job(n: usize, (kind, owner, sk, sid, status): (&str, &str, &str, &str, JobStatus)) -> Job {
    let id = Uuid::parse_str(&format!("19f08bd6-0000-0000-0001-{n:012}")).expect("uuid");
    Job {
        id: JobId::from_uuid(id),
        status,
        closed_on: (status == JobStatus::Closed)
            .then(|| NaiveDate::from_ymd_opt(2026, 9, 21).expect("day")),
        metadata: serde_json::Value::Null,
        ..Job::new(
            kind.to_string(),
            Subject::new(sk, sid),
            format!("packet {n}"),
            owner,
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 20).expect("day"),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_counts_by_kind_are_the_lists_totals_under_every_scope_in_postgres() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    for (n, p) in PACKETS.iter().enumerate() {
        repo.create_job(&job(n, *p)).await.expect("create");
    }

    let scopes = [
        JobScope::All,
        JobScope::None,
        JobScope::OwnerIs("emp-a".into()),
        JobScope::OwnerIn(vec!["emp-b".into(), "emp-c".into()]),
        JobScope::AccountIn(vec!["acct-1".into(), "emp-a".into()]),
    ];
    for scope in scopes {
        for status in [None, Some(JobStatus::Open), Some(JobStatus::Closed)] {
            let counts = repo
                .count_jobs_by_kind(status, &scope)
                .await
                .expect("count");
            let total: i64 = counts.iter().map(|(_, n)| *n).sum();
            let filter = JobFilter {
                status,
                scope: scope.clone(),
                ..Default::default()
            };
            let (_, list_total) = repo.list_jobs(&filter, 1, 0).await.expect("list");
            assert_eq!(total, list_total, "{scope:?} {status:?}: {counts:?}");
            for (kind, n) in &counts {
                let by_kind = JobFilter {
                    kind: Some(kind.clone()),
                    ..filter.clone()
                };
                let (_, list_n) = repo.list_jobs(&by_kind, 1, 0).await.expect("list");
                assert_eq!(*n, list_n, "{scope:?} {status:?} {kind}");
            }
        }
    }

    // The fixture's own answer, so equality with the list cannot pass
    // by both being empty.
    let own = repo
        .count_jobs_by_kind(None, &JobScope::OwnerIs("emp-a".into()))
        .await
        .expect("count");
    assert_eq!(own, [("brew-day".into(), 2), ("sale".into(), 1)]);
    let territory = repo
        .count_jobs_by_kind(
            Some(JobStatus::Open),
            &JobScope::AccountIn(vec!["acct-1".into(), "emp-a".into()]),
        )
        .await
        .expect("count");
    assert_eq!(territory, [("cellar-check".into(), 1), ("sale".into(), 2)]);
    let all = repo
        .count_jobs_by_kind(None, &JobScope::All)
        .await
        .expect("count");
    assert_eq!(
        all.iter().map(|(_, n)| n).sum::<i64>(),
        PACKETS.len() as i64
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn daily_flow_matches_the_scoped_list_fold() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let since = NaiveDate::from_ymd_opt(2026, 9, 20).expect("day");
    let through = NaiveDate::from_ymd_opt(2026, 9, 22).expect("day");
    for (n, p) in PACKETS.iter().enumerate() {
        let mut packet = job(n, *p);
        match n {
            // UTC admission overrides the earlier business day.
            0 => {
                packet.opened_on = since.pred_opt().expect("day");
                packet.opened_at = Some("2026-09-20T00:00:01Z".parse().expect("stamp"));
            }
            // A past admission can still close inside the window.
            1 => packet.opened_on = since.pred_opt().expect("day"),
            3 => packet.partition = Partition::Shadow,
            _ => {}
        }
        packet.metadata = match n {
            0..=3 => serde_json::json!({"opened_by": "agent-brewing"}),
            _ => serde_json::Value::Null,
        };
        repo.create_job(&packet).await.expect("create");
    }
    let old_packet = job(PACKETS.len(), PACKETS[0]);
    repo.create_job(&old_packet).await.expect("legacy packet");
    let mut old_packet = job(PACKETS.len() + 1, PACKETS[0]);
    old_packet.metadata = serde_json::json!({"opened_by": ["agent-brewing"]});
    repo.create_job(&old_packet).await.expect("malformed filer");
    let scopes = [
        JobScope::All,
        JobScope::None,
        JobScope::OwnerIs("emp-a".into()),
        JobScope::OwnerIn(vec!["emp-b".into(), "emp-c".into()]),
        JobScope::AccountIn(vec!["acct-1".into(), "emp-a".into()]),
    ];
    for scope in scopes {
        for partition in [None, Some(Partition::Real), Some(Partition::Shadow)] {
            let filter = JobFilter {
                kind: Some("brew-day".into()),
                scope: scope.clone(),
                partition,
                ..Default::default()
            };
            let (jobs, _) = repo.list_jobs(&filter, 100, 0).await.expect("list");
            for opened_by in [None, Some("agent-brewing"), Some("agent-brew")] {
                let matching: Vec<_> = jobs
                    .iter()
                    .filter(|job| {
                        opened_by.is_none_or(|id| job.metadata["opened_by"].as_str() == Some(id))
                    })
                    .cloned()
                    .collect();
                let expected = boss_jobs::port::job_flow_from_jobs(&matching, since, through);
                let actual = repo
                    .job_daily_flow("brew-day", partition, &scope, since, through, opened_by)
                    .await
                    .expect("daily flow");
                assert_eq!(actual, expected, "{scope:?} {partition:?} {opened_by:?}");
            }
        }
    }
    let own = repo
        .job_daily_flow(
            "brew-day",
            Some(Partition::Real),
            &JobScope::OwnerIs("emp-a".into()),
            since,
            through,
            Some("agent-brewing"),
        )
        .await
        .expect("daily flow");
    assert_eq!(
        own.iter()
            .map(|row| (row.filed, row.closed))
            .collect::<Vec<_>>(),
        [(1, 0), (0, 1), (0, 0)]
    );
}
