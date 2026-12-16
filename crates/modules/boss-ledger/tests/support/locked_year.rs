use sqlx::PgPool;
use uuid::Uuid;

/// Leave `year` locked the way only its reviewed close leaves it: the row
/// locked under the active rule version with the checksum of what it
/// holds. Setup for tests whose subject is a locked year, not how it got
/// there. `periods::lock_period` refuses a year (review B1 of car
/// 84767b8b), so it cannot be this setup; the close door, which can, also
/// posts a closing entry and needs a signed packet, and these tests'
/// subjects are neither.
pub async fn lock_as_closed(pool: &PgPool, year: Uuid) {
    let mut tx = pool.begin().await.expect("begin");
    let checksum = boss_ledger::periods::compute_period_checksum(&mut tx, year)
        .await
        .expect("checksum the year");
    let locked = sqlx::query(
        "UPDATE gl_periods SET status = 'locked', locked_at = NOW(), \
            locked_by = 'emp-founder', \
            locked_rule_version_id = (SELECT id FROM gl_rule_versions WHERE is_active), \
            locked_checksum = $2 \
         WHERE id = $1 AND kind = 'year'",
    )
    .bind(year)
    .bind(&checksum)
    .execute(&mut *tx)
    .await
    .expect("lock the year");
    assert_eq!(locked.rows_affected(), 1, "{year} is not a year");
    tx.commit().await.expect("commit");
}
