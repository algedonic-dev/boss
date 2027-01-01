//! The kept count of `audit_log`'s rows, per UTC hour and kind (backlog
//! aad6c5db).
//!
//! `/api/events/stats` counted thirty days of the log on every read, 4 to
//! 6 s on 2026-12-28. The log is append-only, so a counted row stays
//! counted: `audit_log_hours` holds the count, `audit_log_counted` the id
//! it goes up to, and [`crate::tail_http::audit_stats`] adds what the log
//! holds past that id.
//!
//! WHY AN ID AND NOT "FINISHED DAYS". A day of the log is never finished:
//! a row can be written for any past instant, and can commit late. Its id
//! is not like that. `audit_log_compute_row_hash` draws it under an
//! advisory lock the writing transaction holds to its end, so ids rise in
//! commit order: once a row can be seen, every row with a lower id is
//! committed too or never will be. The count up to a visible id is final,
//! and a backdated or late row is always past it.
//!
//! WHO KEEPS IT. `boss-views-catchup`, every five minutes, through
//! [`catch_up`], a piece at a time. Nothing depends on its being on time:
//! the further behind it is, the more of the answer is read from the log.
//! Each piece holds [`REBUILD_LOCK_KEY`] for its own transaction, so two
//! runs share the work and never count a row twice.
//!
//! WHAT CAN MAKE IT WRONG is a row leaving the log below the counted id.
//! The triggers refuse that; the demo's epoch restart does it on purpose
//! and calls [`forget`] in the same transaction. A hand that drops the
//! triggers is found by [`differences`], nightly in
//! `boss-audit-integrity-check`, and repaired by [`rebuild`]
//! (`boss-rebuild-all --only log-counts`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

const REBUILD_LOCK_KEY: i64 = boss_core::rebuild::lock_key("log-counts");

/// Rows one transaction counts: a short read of neighbouring rows.
pub const PIECE: i64 = 10_000;
/// Pieces one catch-up counts at most. The log of 2026-12-28 (9.8 million
/// rows) takes 25 runs, about two hours; a run reads an eighth of what one
/// `/api/events/stats` read until then.
pub const PIECES_A_RUN: u32 = 40;
/// The rest between two pieces of a catch-up.
pub const PAUSE: Duration = Duration::from_millis(250);

/// What a [`catch_up`] or a [`rebuild`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counted {
    /// Rows of the log counted by this run. Named as every rebuilder's
    /// report names it, for `boss-rebuild-all`'s tally.
    pub events_processed: u64,
    /// The id the count now goes up to.
    pub through_id: i64,
    /// Whether the run reached the log's end.
    pub level: bool,
}

/// An hour and kind whose kept count is not what the log holds.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Difference {
    pub hour: DateTime<Utc>,
    pub kind: String,
    pub kept: i64,
    pub logged: i64,
}

/// The id the kept count goes up to, or 0 where there is none to use. A
/// count whose last row has left the log is not one: the log was cut back
/// under it, so it is as good as absent and the log is read instead.
pub async fn counted_through(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE((SELECT c.through_id FROM audit_log_counted c \
         WHERE EXISTS (SELECT 1 FROM audit_log a WHERE a.id = c.through_id)), 0)",
    )
    .fetch_one(conn)
    .await
}

/// Drop the kept count, inside the caller's transaction: whoever removes
/// rows from the log owes it. The next [`catch_up`] counts from the start.
pub async fn forget(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    lock(conn).await?;
    sqlx::query("DELETE FROM audit_log_counted")
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM audit_log_hours")
        .execute(conn)
        .await?;
    Ok(())
}

async fn lock(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(REBUILD_LOCK_KEY)
        .execute(conn)
        .await?;
    Ok(())
}

/// Count the next `piece` rows of the log. `None` when there are none.
async fn count_next(pool: &PgPool, piece: i64) -> Result<Option<(u64, i64)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let after = counted_through(&mut tx).await?;
    if after == 0 {
        // Nothing kept, or nothing that can be used.
        forget(&mut tx).await?;
    }
    let (rows, through): (i64, Option<i64>) = sqlx::query_as(
        "SELECT COUNT(*), MAX(id) FROM \
         (SELECT id FROM audit_log WHERE id > $1 ORDER BY id LIMIT $2) AS piece",
    )
    .persistent(false)
    .bind(after)
    .bind(piece)
    .fetch_one(&mut *tx)
    .await?;
    let Some(through) = through else {
        tx.commit().await?;
        return Ok(None);
    };
    sqlx::query(
        "INSERT INTO audit_log_hours (hour, kind, rows) \
         SELECT date_trunc('hour', timestamp, 'UTC'), kind, COUNT(*) \
         FROM audit_log WHERE id > $1 AND id <= $2 GROUP BY 1, 2 \
         ON CONFLICT (hour, kind) DO UPDATE SET rows = audit_log_hours.rows + EXCLUDED.rows",
    )
    .persistent(false)
    .bind(after)
    .bind(through)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO audit_log_counted (through_id) VALUES ($1) \
         ON CONFLICT (one) DO UPDATE SET through_id = EXCLUDED.through_id",
    )
    .bind(through)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some((rows.unsigned_abs(), through)))
}

/// Count what the log holds past the kept count: at most `pieces` pieces
/// of `piece` rows, `pause` apart.
pub async fn catch_up(
    pool: &PgPool,
    piece: i64,
    pieces: u32,
    pause: Duration,
) -> Result<Counted, sqlx::Error> {
    let mut done = Counted::default();
    for turn in 0..pieces {
        if turn > 0 && !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
        let Some((rows, through)) = count_next(pool, piece).await? else {
            done.level = true;
            break;
        };
        done.events_processed += rows;
        done.through_id = through;
        if rows < piece.unsigned_abs() {
            done.level = true;
            break;
        }
    }
    if done.through_id == 0 {
        done.through_id = counted_through(&mut *pool.acquire().await?).await?;
    }
    Ok(done)
}

/// Throw the kept count away and count the whole log again, a piece at a
/// time. A read meanwhile takes what is not counted yet from the log.
pub async fn rebuild(pool: &PgPool) -> Result<Counted, sqlx::Error> {
    let mut tx = pool.begin().await?;
    forget(&mut tx).await?;
    tx.commit().await?;
    catch_up(pool, PIECE, u32::MAX, Duration::ZERO).await
}

/// Every hour and kind whose kept count is not the log's, oldest first.
/// Reads the whole counted log, so it is the nightly check's and no page's.
pub async fn differences(pool: &PgPool) -> Result<Vec<Difference>, sqlx::Error> {
    // One statement, so one snapshot of the count and the log.
    sqlx::query_as(
        "SELECT hour, kind, COALESCE(k.rows, 0) AS kept, COALESCE(l.rows, 0) AS logged \
         FROM audit_log_hours k FULL JOIN ( \
             SELECT date_trunc('hour', timestamp, 'UTC') AS hour, kind, COUNT(*) AS rows \
             FROM audit_log WHERE id <= (SELECT through_id FROM audit_log_counted) \
             GROUP BY 1, 2 \
         ) l USING (hour, kind) \
         WHERE k.rows IS DISTINCT FROM l.rows ORDER BY hour, kind",
    )
    .fetch_all(pool)
    .await
}
