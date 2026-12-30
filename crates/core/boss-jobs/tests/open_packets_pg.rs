//! The open packets the Postgres adapter keeps between reads are the ones
//! the database holds at each read (backlog 527fd56d): after any write, by
//! any road, the next read answers what a reader with no memory answers,
//! and a packet that did not move is not loaded again.

use std::sync::Arc;

use boss_core::job::{Job, JobId, JobStatus, Priority, Step, Subject};
use boss_jobs::port::{JobScope, JobsRepository};
use boss_jobs::{PgJobs, selection_population::Packet, station_window::WindowPacket};
use boss_testing::TestDb;
use chrono::{DateTime, Days, NaiveDate, Utc};
use uuid::Uuid;

fn id(n: u128) -> JobId {
    JobId::from_uuid(Uuid::from_u128(n))
}

async fn admit(repo: &PgJobs, n: u128, owner: &str) {
    let opened = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap() + Days::new((n % 3) as u64);
    let job = Job {
        id: id(n),
        status: JobStatus::Open,
        metadata: serde_json::json!({"n": n.to_string()}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "p"),
            format!("packet {n}"),
            owner,
            Priority::Standard,
            opened,
        )
    };
    repo.create_job_at(&job, Utc::now(), &[]).await.unwrap();
    for order in [2, 1] {
        let step = Step::new(job.id, "task", format!("step {order}"), order);
        repo.add_step_at(&step, Utc::now(), &[]).await.unwrap();
    }
}

async fn read(repo: &PgJobs, scope: &JobScope) -> Vec<Packet> {
    let packets = repo.open_packets(scope).await.unwrap();
    packets.iter().map(|p| Packet::clone(p)).collect()
}

/// What the list and the step batch answer, which keep nothing.
async fn unkept(repo: &PgJobs, scope: &JobScope) -> Vec<Packet> {
    let filter = boss_jobs::port::JobFilter {
        status: Some(JobStatus::Open),
        scope: scope.clone(),
        ..Default::default()
    };
    let jobs = boss_jobs::list_every::list_every(repo, &filter, 1000)
        .await
        .unwrap();
    let mut out = Vec::new();
    for job in jobs {
        let steps = repo.list_steps_for_jobs(&[job.id]).await.unwrap();
        out.push((job, steps));
    }
    out
}

#[tokio::test]
async fn a_read_after_any_write_is_the_database_and_loads_only_what_moved() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    for n in 1..=6 {
        admit(&repo, n, if n % 2 == 0 { "emp-even" } else { "emp-odd" }).await;
    }
    let all = JobScope::All;
    assert_eq!(read(&repo, &all).await, unkept(&repo, &all).await);
    assert_eq!(
        repo.open_packets_checked().await.1,
        6,
        "a cold read loads all"
    );
    read(&repo, &all).await;
    assert_eq!(repo.open_packets_checked().await.1, 0, "nothing moved");

    // Each write past the adapter's own doors, so nothing but the row
    // versions can say it happened: (the write, packets it makes load).
    let two = Uuid::from_u128(2);
    for (write, loads) in [
        ("UPDATE jobs SET metadata = '{\"a\": 1}' WHERE id = $1", 1),
        (
            "UPDATE steps SET metadata = '{\"b\": 2}' WHERE job_id = $1 AND sort_order = 2",
            1,
        ),
        (
            "UPDATE steps SET sort_order = sort_order + 5 WHERE job_id = $1",
            1,
        ),
        (
            "INSERT INTO steps (id, job_id, kind, title, sort_order) VALUES (gen_random_uuid(), $1, 'task', 'late', 9)",
            1,
        ),
        ("DELETE FROM steps WHERE job_id = $1 AND title = 'late'", 1),
        (
            "UPDATE jobs SET status = 'closed', closed_on = opened_on WHERE id = $1",
            0,
        ),
        (
            "UPDATE jobs SET status = 'open', closed_on = NULL WHERE id = $1",
            1,
        ),
        ("UPDATE jobs SET opened_on = '2026-12-20' WHERE id = $1", 1),
        ("DELETE FROM steps WHERE job_id = $1", 1),
    ] {
        sqlx::query(write)
            .bind(two)
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            read(&repo, &all).await,
            unkept(&repo, &all).await,
            "{write}"
        );
        assert_eq!(repo.open_packets_checked().await.1, loads, "{write}");
    }

    // One population is kept, and each scope is given its own part of it.
    for scope in [
        JobScope::OwnerIs("emp-odd".into()),
        JobScope::OwnerIn(vec!["emp-even".into()]),
        JobScope::AccountIn(vec!["p".into()]),
        JobScope::None,
    ] {
        assert_eq!(
            read(&repo, &scope).await,
            unkept(&repo, &scope).await,
            "{scope:?}"
        );
    }
    assert_eq!(
        read(&repo, &JobScope::OwnerIs("emp-odd".into()))
            .await
            .len(),
        3
    );
}

#[tokio::test]
async fn a_failed_check_is_an_error_and_the_next_read_is_whole() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    admit(&repo, 1, "emp-odd").await;
    read(&repo, &JobScope::All).await;
    admit(&repo, 2, "emp-even").await;
    sqlx::raw_sql("ALTER TABLE steps RENAME TO hidden_steps")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(repo.open_packets(&JobScope::All).await.is_err());
    sqlx::raw_sql("ALTER TABLE hidden_steps RENAME TO steps")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        read(&repo, &JobScope::All).await,
        unkept(&repo, &JobScope::All).await
    );
}

/// Readers that ask together share a check, and none of them is answered
/// from before it asked.
#[tokio::test]
async fn readers_that_ask_together_share_a_check() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    admit(&repo, 1, "emp-odd").await;
    read(&repo, &JobScope::All).await;
    admit(&repo, 2, "emp-even").await;
    let (before, _) = repo.open_packets_checked().await;
    let mut readers = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let repo = repo.clone();
        readers.spawn(async move { repo.open_packets(&JobScope::All).await.unwrap().len() });
    }
    while let Some(seen) = readers.join_next().await {
        assert_eq!(seen.unwrap(), 2);
    }
    // One for the first to arrive, and one begun after the rest had asked;
    // a slow host may let a few arrive later still.
    let (after, _) = repo.open_packets_checked().await;
    assert!(
        after - before < 10,
        "each of ten readers made its own check"
    );
}

/// The live population's size, for the numbers rather than a limit.
#[tokio::test]
async fn a_warm_read_of_a_full_backlog_loads_the_one_packet_that_moved() {
    let db = TestDb::new().await;
    sqlx::raw_sql(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, opened_on)
           SELECT md5(g::text)::uuid, 'backlog-item', 'custom', g::text, 'item', 'emp-1', 'open',
                  'standard', DATE '2026-10-23' FROM generate_series(1, 1900) g;
         INSERT INTO steps (id, job_id, kind, title, sort_order, metadata)
           SELECT md5(j.id::text || n::text)::uuid, j.id, 'task', 'step', n,
                  jsonb_build_object('procedure', (
                      SELECT string_agg(md5(j.id::text || n::text || k::text), '')
                      FROM generate_series(1, 90) k))
           FROM jobs j CROSS JOIN generate_series(0, 10) n;
         ANALYZE jobs; ANALYZE steps;",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let repo = PgJobs::new(db.pool.clone());
    let timed = || async {
        let start = std::time::Instant::now();
        let read = repo.open_packets(&JobScope::All).await.unwrap().len();
        (read, start.elapsed())
    };
    let (cold, cold_took) = timed().await;
    sqlx::query("UPDATE jobs SET title = 'moved' WHERE subject_id = '7'")
        .execute(&db.pool)
        .await
        .unwrap();
    let (warm, warm_took) = timed().await;
    eprintln!("1900 packets, 20900 steps: cold {cold_took:?}, warm {warm_took:?}");
    assert_eq!((cold, warm), (1900, 1900));
    assert_eq!(repo.open_packets_checked().await.1, 1);
}

/// The flow window's packets by id, each with its steps' ready flips.
async fn window(repo: &PgJobs, days: i64, scope: &JobScope) -> Vec<WindowPacket> {
    let since = now() - chrono::Duration::days(days);
    let packets = repo.station_window_packets(since, scope).await.unwrap();
    let mut packets: Vec<_> = packets.iter().map(|p| WindowPacket::clone(p)).collect();
    packets.sort_by_key(|p| *p.job.id.inner().as_uuid());
    packets
}

fn now() -> DateTime<Utc> {
    "2026-12-27T00:00:00Z".parse().unwrap()
}

/// The yard map's and the flow door's windows read one kept population
/// (backlog aad6c5db): each write reaches the next read of either, and a
/// packet only the wider one holds is not dropped by the narrower.
#[tokio::test]
async fn a_flow_window_read_loads_only_the_packets_that_moved() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    for n in 1..=4 {
        admit(&repo, n, if n % 2 == 0 { "emp-even" } else { "emp-odd" }).await;
    }
    // Packet 1 moved today, 2 three days ago, 3 completed today with no
    // recorded flip, and 4 never.
    sqlx::raw_sql(
        "UPDATE steps SET became_ready_at = NULL, completed_at = NULL;
         UPDATE steps SET became_ready_at = '2026-12-26T12:00:00Z'
           WHERE sort_order = 1 AND job_id = '00000000-0000-0000-0000-000000000001';
         UPDATE steps SET became_ready_at = '2026-12-24T00:00:00Z'
           WHERE sort_order = 1 AND job_id = '00000000-0000-0000-0000-000000000002';
         UPDATE steps SET completed_at = '2026-12-26T18:00:00Z'
           WHERE sort_order = 2 AND job_id = '00000000-0000-0000-0000-000000000003';",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let all = JobScope::All;
    let ids =
        |packets: &[WindowPacket]| -> Vec<JobId> { packets.iter().map(|p| p.job.id).collect() };
    let wide = window(&repo, 5, &all).await;
    assert_eq!(ids(&wide), [id(1), id(2), id(3)]);
    assert_eq!(repo.window_packets_loaded().await, 3);
    // Every step of a touched packet is there, each with its own flip.
    let flips: Vec<_> = wide[0]
        .steps
        .iter()
        .map(|s| (s.step.sort_order, s.ready_at))
        .collect();
    assert_eq!(
        flips,
        [
            (1, Some("2026-12-26T12:00:00Z".parse().unwrap())),
            (2, None)
        ]
    );

    assert_eq!(ids(&window(&repo, 1, &all).await), [id(1), id(3)]);
    assert_eq!(repo.window_packets_loaded().await, 0, "a narrower window");
    assert_eq!(window(&repo, 5, &all).await, wide);
    assert_eq!(
        repo.window_packets_loaded().await,
        0,
        "and the wider one after it"
    );
    assert_eq!(
        ids(&window(&repo, 5, &JobScope::OwnerIs("emp-even".into())).await),
        [id(2)]
    );
    assert!(window(&repo, 5, &JobScope::None).await.is_empty());

    let two = Uuid::from_u128(2);
    for (write, loads) in [
        (
            "UPDATE jobs SET status = 'closed', closed_on = opened_on WHERE id = $1",
            1,
        ),
        (
            "UPDATE steps SET metadata = '{\"b\": 2}' WHERE job_id = $1 AND sort_order = 2",
            1,
        ),
        (
            "UPDATE steps SET became_ready_at = '2026-12-25T00:00:00Z' WHERE job_id = $1 AND sort_order = 1",
            1,
        ),
        (
            "UPDATE steps SET became_ready_at = '2026-12-01T00:00:00Z' WHERE job_id = $1 AND sort_order = 1",
            0,
        ),
    ] {
        sqlx::query(write)
            .bind(two)
            .execute(&db.pool)
            .await
            .unwrap();
        let cold = window(&PgJobs::new(db.pool.clone()), 5, &all).await;
        assert_eq!(window(&repo, 5, &all).await, cold, "{write}");
        assert_eq!(repo.window_packets_loaded().await, loads, "{write}");
    }
    assert_eq!(ids(&window(&repo, 5, &all).await), [id(1), id(3)]);
}

/// Packets 1 and 2, whose only recorded moves are at 12:00:00 and 12:00:40.
async fn two_moved_a_minute_apart(repo: &PgJobs, db: &TestDb) {
    admit(repo, 1, "emp-odd").await;
    admit(repo, 2, "emp-even").await;
    sqlx::raw_sql(
        "UPDATE steps SET became_ready_at = NULL, completed_at = NULL;
         UPDATE steps SET became_ready_at = '2026-12-26T12:00:00Z'
           WHERE sort_order = 1 AND job_id = '00000000-0000-0000-0000-000000000001';
         UPDATE steps SET completed_at = '2026-12-26T12:00:40Z'
           WHERE sort_order = 1 AND job_id = '00000000-0000-0000-0000-000000000002';",
    )
    .execute(&db.pool)
    .await
    .unwrap();
}

/// Window readers that ask together share a check, though each counts back
/// from its own instant, and each is answered from its own start (backlog
/// 529307bc). One runtime thread: all ten have asked before the first
/// check's first answer comes back, so the second check serves the rest.
#[tokio::test]
async fn window_readers_that_ask_together_share_a_check() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    two_moved_a_minute_apart(&repo, &db).await;
    let noon: DateTime<Utc> = "2026-12-26T12:00:30Z".parse().unwrap();
    // The last reader starts before packet 1 moved, the others after it.
    let mut readers = tokio::task::JoinSet::new();
    for n in 0..10 {
        let repo = repo.clone();
        let (since, sees) = if n == 9 {
            (noon - chrono::Duration::seconds(30), 2)
        } else {
            (noon - chrono::Duration::milliseconds(n), 1)
        };
        readers.spawn(async move {
            let read = repo.station_window_packets(since, &JobScope::All).await;
            (read.unwrap().len(), sees)
        });
    }
    while let Some(read) = readers.join_next().await {
        let (seen, sees) = read.unwrap();
        assert_eq!(seen, sees);
    }
    let (checks, _) = repo.window_packets_checked().await;
    assert!(checks <= 2, "ten readers together made {checks} checks");
}

/// A reader that waited behind a narrower window is not answered from it.
#[tokio::test]
async fn a_wider_window_is_not_answered_from_a_narrower_check() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    two_moved_a_minute_apart(&repo, &db).await;
    let mut readers = tokio::task::JoinSet::new();
    for (since, sees) in [
        ("2026-12-26T12:05:00Z", 0),
        ("2026-12-26T12:05:00Z", 0),
        ("2026-12-26T11:00:00Z", 2),
    ] {
        let repo = repo.clone();
        let since: DateTime<Utc> = since.parse().unwrap();
        readers.spawn(async move {
            let read = repo.station_window_packets(since, &JobScope::All).await;
            (read.unwrap().len(), sees)
        });
    }
    while let Some(read) = readers.join_next().await {
        let (seen, sees) = read.unwrap();
        assert_eq!(seen, sees);
    }
}

/// A packet nobody asks for leaves memory with no further read.
#[tokio::test]
async fn a_window_packet_nobody_asks_for_is_let_go() {
    let db = TestDb::new().await;
    let unasked = std::time::Duration::from_millis(200);
    let repo = PgJobs::letting_window_packets_go_after(db.pool.clone(), unasked);
    two_moved_a_minute_apart(&repo, &db).await;
    for _ in 0..2 {
        assert_eq!(window(&repo, 5, &JobScope::All).await.len(), 2);
        let waited = std::time::Instant::now();
        while repo.window_packets_checked().await.1 > 0 {
            assert!(
                waited.elapsed() < std::time::Duration::from_secs(20),
                "the packets are still kept"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
