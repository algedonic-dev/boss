//! The kept count of the log's rows (backlog aad6c5db): whatever it has
//! counted, `/api/events/stats` answers what a count of the whole log
//! answers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use boss_core::audit::AuditWriter;
use boss_core::event::Event;
use boss_events::log_counts::{self, Counted, Difference};
use boss_events::tail_http::{AuditStats, audit_stats};
use boss_events::{PgAuditWriter, tail_http};
use boss_testing::TestDb;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn newest() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 31, 12, 34, 56).unwrap()
}

fn event(kind: &str, at: DateTime<Utc>) -> Event {
    Event {
        id: Uuid::new_v4(),
        timestamp: at,
        source: "jobs".into(),
        kind: kind.into(),
        payload: serde_json::json!({}),
    }
}

async fn write(pool: &PgPool, events: &[Event]) {
    PgAuditWriter::new(pool.clone())
        .write_batch(events)
        .await
        .unwrap();
}

/// 40 days of rows in no order of time, among them the first instant of
/// each window, the one before it, and both ends of each part hour.
fn forty_days() -> Vec<Event> {
    let mut rows: Vec<Event> = (0..400i64)
        .map(|n| {
            let back = TimeDelta::seconds((n * 7_919_317) % (40 * 86_400));
            event(&format!("k{}", n % 5), newest() - back)
        })
        .collect();
    let least = TimeDelta::microseconds(1);
    for days in [1, 7, 30] {
        let start = newest() - TimeDelta::days(days);
        let hour = start - TimeDelta::seconds(34 * 60 + 56);
        let next = hour + TimeDelta::hours(1);
        for at in [hour, start - least, start, next - least, next] {
            rows.push(event("edge", at));
        }
    }
    rows.insert(200, event("k0", newest()));
    rows
}

/// What the read answered before it had a count to use: everything from
/// the log itself, by the statement of car 96900fd7.
async fn from_the_log(pool: &PgPool) -> serde_json::Value {
    let cells: Vec<(String, String, i64, i64, i64)> = sqlx::query_as(
        "WITH head AS (SELECT MAX(timestamp) AS newest FROM audit_log) \
         SELECT to_char(timestamp AT TIME ZONE 'UTC', 'YYYY-MM-DD'), kind, COUNT(*), \
         COUNT(*) FILTER (WHERE timestamp >= newest - INTERVAL '24 hours'), \
         COUNT(*) FILTER (WHERE timestamp >= newest - INTERVAL '7 days') \
         FROM audit_log, head WHERE timestamp >= newest - INTERVAL '30 days' GROUP BY 1, 2",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let (total, oldest, newest): (i64, Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT COUNT(*), MIN(timestamp), MAX(timestamp) FROM audit_log")
            .fetch_one(pool)
            .await
            .unwrap();
    let (mut days, mut kinds) = (BTreeMap::new(), BTreeMap::new());
    let (mut last_day, mut last_week) = (0, 0);
    for (day, kind, rows, in_day, in_week) in cells {
        *days.entry(day).or_insert(0) += rows;
        *kinds.entry(kind).or_insert(0) += rows;
        last_day += in_day;
        last_week += in_week;
    }
    serde_json::json!({
        "total": total, "oldest": oldest, "newest": newest,
        "last_day": last_day, "last_week": last_week, "days": days, "kinds": kinds,
    })
}

fn answered(stats: &AuditStats) -> serde_json::Value {
    let days: BTreeMap<_, _> = stats.per_day.iter().map(|d| (&d.day, d.rows)).collect();
    let kinds: BTreeMap<_, _> = stats.top_kinds.iter().map(|k| (&k.kind, k.rows)).collect();
    serde_json::json!({
        "total": stats.total_rows, "oldest": stats.oldest_at, "newest": stats.newest_at,
        "last_day": stats.rows_last_24h, "last_week": stats.rows_last_7d,
        "days": days, "kinds": kinds,
    })
}

async fn assert_the_log(pool: &PgPool, when: &str) {
    let read = answered(&tail_http::audit_stats(pool).await.unwrap());
    assert_eq!(read, from_the_log(pool).await, "{when}");
}

async fn count(pool: &PgPool, piece: i64, pieces: u32) -> Counted {
    log_counts::catch_up(pool, piece, pieces, Duration::ZERO)
        .await
        .unwrap()
}

async fn count_all(pool: &PgPool) -> Counted {
    count(pool, log_counts::PIECE, u32::MAX).await
}

async fn kept(pool: &PgPool) -> Vec<(DateTime<Utc>, String, i64)> {
    sqlx::query_as("SELECT hour, kind, rows FROM audit_log_hours ORDER BY hour, kind")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Nothing counted, part counted, all counted, and rows since: each
/// answer is the log's own.
#[tokio::test(flavor = "multi_thread")]
async fn the_read_answers_the_log_however_far_the_count_has_got() {
    let db = TestDb::new().await;
    assert_eq!(
        count_all(&db.pool).await,
        Counted {
            level: true,
            ..Counted::default()
        },
        "an empty log is counted"
    );
    let rows = forty_days();
    write(&db.pool, &rows).await;
    assert_the_log(&db.pool, "nothing counted").await;
    let mut counted = 0;
    loop {
        let run = count(&db.pool, 23, 1).await;
        assert_the_log(&db.pool, &format!("counted through {}", run.through_id)).await;
        counted += run.events_processed;
        if run.level {
            break;
        }
        assert_eq!(run.events_processed, 23, "a piece is as long as asked");
    }
    assert_eq!(counted, rows.len() as u64);

    // Rows for hours already counted, before the oldest, and at a new head.
    let day = TimeDelta::days(1);
    let later = [
        event("k1", newest() - day * 3),
        event("late", newest() - day * 29),
        event("k1", newest() - day * 60),
        event("k2", newest() + TimeDelta::minutes(50)),
    ];
    write(&db.pool, &later).await;
    assert_the_log(&db.pool, "backdated rows past the count").await;
    assert_eq!(count_all(&db.pool).await.events_processed, 4);
    assert_the_log(&db.pool, "backdated rows counted").await;
    assert_eq!(log_counts::differences(&db.pool).await.unwrap(), []);
}

/// The read takes counted rows from the count, not from the log; a count
/// that is wrong is named by the check, and a rebuild puts it right.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_count_is_named_and_a_rebuild_gives_the_logs_own() {
    let db = TestDb::new().await;
    write(&db.pool, &forty_days()).await;
    assert!(count(&db.pool, 37, u32::MAX).await.level);
    let right = kept(&db.pool).await;
    assert!(!right.is_empty());

    let (hour, kind, rows) = right.last().unwrap().clone();
    sqlx::query("UPDATE audit_log_hours SET rows = rows + 1000 WHERE hour = $1 AND kind = $2")
        .bind(hour)
        .bind(&kind)
        .execute(&db.pool)
        .await
        .unwrap();
    let gone = right[0].clone();
    sqlx::query("DELETE FROM audit_log_hours WHERE hour = $1 AND kind = $2")
        .bind(gone.0)
        .bind(&gone.1)
        .execute(&db.pool)
        .await
        .unwrap();
    let logged: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let read = audit_stats(&db.pool).await.unwrap();
    assert_eq!(read.total_rows, logged + 1000 - gone.2);
    let named = |(hour, kind, _): &(DateTime<Utc>, String, i64), kept, logged| Difference {
        hour: *hour,
        kind: kind.clone(),
        kept,
        logged,
    };
    assert_eq!(
        log_counts::differences(&db.pool).await.unwrap(),
        [
            named(&gone, 0, gone.2),
            named(&(hour, kind, rows), rows + 1000, rows)
        ]
    );

    // On sessions half an hour off UTC: the hours are the log's all the
    // same. (Set after connecting: sqlx connects every session in UTC.)
    let elsewhere = PgPoolOptions::new()
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET TIME ZONE 'Asia/Kolkata'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let rebuilt = log_counts::rebuild(&elsewhere).await.unwrap();
    assert_eq!((rebuilt.events_processed, rebuilt.level), (415 + 1, true));
    assert_eq!(kept(&db.pool).await, right);
    assert_eq!(log_counts::differences(&elsewhere).await.unwrap(), []);
    assert_the_log(&elsewhere, "read on that session").await;
}

/// A row that has its id and has not committed holds every later writer
/// back, so the count cannot pass it; and an id nobody committed is passed.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_that_commits_late_is_counted_once() {
    let db = TestDb::new().await;
    write(&db.pool, &forty_days()).await;
    let insert = "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) \
                  VALUES (gen_random_uuid(), $1, 'jobs', $2, '{}')";
    let mut late = db.pool.begin().await.unwrap();
    sqlx::query(insert)
        .bind(newest() - TimeDelta::days(2))
        .bind("late")
        .execute(&mut *late)
        .await
        .unwrap();
    let pool = db.pool.clone();
    let after = tokio::spawn(async move { write(&pool, &[event("after", newest())]).await });
    let before = count_all(&db.pool).await;
    assert!(before.level);
    assert_eq!(before.events_processed, 416);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!after.is_finished(), "a later id would be visible first");
    assert_the_log(&db.pool, "with a row not committed").await;
    late.commit().await.unwrap();
    after.await.unwrap();
    assert_the_log(&db.pool, "after it committed").await;
    assert_eq!(count_all(&db.pool).await.events_processed, 2);
    assert_the_log(&db.pool, "and was counted").await;

    let mut never = db.pool.begin().await.unwrap();
    sqlx::query(insert)
        .bind(newest())
        .bind("never")
        .execute(&mut *never)
        .await
        .unwrap();
    never.rollback().await.unwrap();
    write(&db.pool, &[event("next", newest())]).await;
    assert_eq!(count_all(&db.pool).await.events_processed, 1);
    assert_the_log(&db.pool, "past an id that was given up").await;
    assert_eq!(log_counts::differences(&db.pool).await.unwrap(), []);
}

/// A run stops at its bound, says it is behind, and the next goes on; two
/// at once share the rows between them.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_is_bounded_and_two_at_once_count_each_row_once() {
    let db = TestDb::new().await;
    write(&db.pool, &forty_days()).await;
    let first = count(&db.pool, 50, 2).await;
    assert_eq!((first.events_processed, first.level), (100, false));
    let (a, b) = tokio::join!(count(&db.pool, 7, u32::MAX), count(&db.pool, 11, u32::MAX));
    assert_eq!(a.events_processed + b.events_processed, 316);
    assert!(a.level && b.level);
    assert_eq!(log_counts::differences(&db.pool).await.unwrap(), []);
    let again = count_all(&db.pool).await;
    assert_eq!((again.events_processed, again.level), (0, true));
    assert_eq!(again.through_id, a.through_id.max(b.through_id));
}

/// While rows are written and counted, one answer's numbers agree: every
/// row is inside the thirty days, so its total is the sum of its days and
/// of its kinds.
#[tokio::test(flavor = "multi_thread")]
async fn one_answer_agrees_with_itself_while_the_count_moves() {
    let db = TestDb::new().await;
    write(&db.pool, &[event("k0", newest())]).await;
    let pool = db.pool.clone();
    let busy = tokio::spawn(async move {
        for n in 0..150i64 {
            let at = newest() - TimeDelta::hours(n);
            write(&pool, &[event("k0", at), event("k1", at)]).await;
            count(&pool, 3, 1).await;
        }
    });
    let mut reads = 0;
    while !busy.is_finished() || reads == 0 {
        let read = audit_stats(&db.pool).await.unwrap();
        let days: i64 = read.per_day.iter().map(|d| d.rows).sum();
        let kinds: i64 = read.top_kinds.iter().map(|k| k.rows).sum();
        assert_eq!((days, kinds), (read.total_rows, read.total_rows));
        reads += 1;
    }
    busy.await.unwrap();
    assert!(kept(&db.pool).await.len() > 100, "the count moved");
}

/// How far the count goes is read in the answer's own snapshot. On the
/// reader's one connection, a row is written and counted the first time it
/// is given back: a read in two sittings would mix the two, and one that
/// asks for a second connection gets none.
#[tokio::test(flavor = "multi_thread")]
async fn the_count_and_the_log_are_read_in_one_snapshot() {
    let db = TestDb::new().await;
    write(&db.pool, &[event("k0", newest()), event("k1", newest())]).await;
    assert_eq!(count_all(&db.pool).await.events_processed, 2);
    let pending = Arc::new(AtomicBool::new(true));
    let writer = db.pool.clone();
    let reader = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .after_release(move |_, _| {
            let (pending, writer) = (Arc::clone(&pending), writer.clone());
            Box::pin(async move {
                if pending.swap(false, Ordering::SeqCst) {
                    write(&writer, &[event("k0", newest())]).await;
                    count_all(&writer).await;
                }
                Ok(true)
            })
        })
        .connect_lazy_with((*db.pool.connect_options()).clone());
    for rows in [2, 3] {
        let read = audit_stats(&reader).await.unwrap();
        let days: i64 = read.per_day.iter().map(|d| d.rows).sum();
        assert_eq!(
            (read.total_rows, days, read.rows_last_24h),
            (rows, rows, rows)
        );
    }
}

/// Rows cut from the end of the log take the count's last row with them:
/// the read turns to the log, and the count starts again.
#[tokio::test(flavor = "multi_thread")]
async fn a_count_whose_last_row_is_gone_is_not_used() {
    let db = TestDb::new().await;
    write(&db.pool, &forty_days()).await;
    let through = count_all(&db.pool).await.through_id;
    let cut = format!(
        "ALTER TABLE audit_log DISABLE TRIGGER USER; \
         DELETE FROM audit_log WHERE id > {}; \
         ALTER TABLE audit_log ENABLE TRIGGER USER;",
        through - 100
    );
    sqlx::raw_sql(&cut).execute(&db.pool).await.unwrap();
    assert_the_log(&db.pool, "the count goes past the log's end").await;
    write(&db.pool, &[event("k9", newest())]).await;
    assert_the_log(&db.pool, "the log has grown past it again").await;
    assert_eq!(count_all(&db.pool).await.events_processed, 317);
    assert_the_log(&db.pool, "counted again").await;
    assert_eq!(log_counts::differences(&db.pool).await.unwrap(), []);
}
