//! The priority number rides BESIDE the word, so the image before it
//! still works on the database after it (backlog 9ca42fe5, design
//! 67f17da0 D6, car 2b-2b-2c; review 9af22dac F1).
//!
//! WHY. The car's first form converted `jobs.priority` in place from
//! TEXT to SMALLINT. The jobs API's init container commits a migration
//! before the new image starts, and when a later boot step fails,
//! `infra/forge/cluster-deploy-lib.sh` puts the PREVIOUS image back on
//! the same database; that image's migration runner only warns about a
//! newer file (`infra/postgres/migrate.sh`). The review measured the
//! previous adapter's filtered read failing after the conversion with
//! `42883 operator does not exist: smallint = text`, and it decodes the
//! column as a String on the get, list and assignment paths. So an
//! ordinary image rollback left the system of record unable to read its
//! own jobs.
//!
//! WHAT THESE PIN. The migration ADDS `jobs.priority_number` (SMALLINT,
//! 0..=1000) backfilled from the word, and a trigger numbers the word
//! whenever a writer sets the word and not the number — which is what
//! every older writer does. The TEXT column, its four-word CHECK and
//! everything the older image binds stay exactly as they were. So:
//! the older image's statements (a TEXT-bound filter, a String decode,
//! an INSERT and an UPDATE naming only the word) run after the
//! migration; whatever they write, this image reads back as the same
//! priority through the number; and this image's own writes leave the
//! word the older image reads.

use boss_core::job::{Job, JobStatus, Priority, Subject};
use boss_jobs::port::JobFilter;
use boss_jobs::{JobsRepository, PgJobs};
use boss_testing::TestDb;
use uuid::Uuid;

fn packet(title: &str, p: Priority) -> Job {
    Job {
        status: JobStatus::Open,
        ..Job::new(
            "ad-hoc",
            Subject::new("custom", "priority-rollback"),
            title,
            "emp-cto",
            p,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(),
        )
    }
}

/// Both columns of one row, as the database holds them.
async fn stored(pool: &sqlx::PgPool, id: Uuid) -> (String, i16) {
    sqlx::query_as("SELECT priority, priority_number FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("the row's word and number")
}

/// The statements the image BEFORE this car runs, in the shapes its
/// adapter binds them: every priority is TEXT on the way in and a
/// String on the way out. Each must still work after the migration.
#[tokio::test(flavor = "multi_thread")]
async fn pg_an_older_image_reads_and_writes_the_word_after_the_migration() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let id = Uuid::new_v4();

    // Its create names the word and no number.
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, \
         priority, opened_on) VALUES ($1, 'ad-hoc', 'custom', 's', 'older image', 'emp-a', \
         'open', $2, '2026-12-09')",
    )
    .bind(id)
    .bind("urgent")
    .execute(pool)
    .await
    .expect("the older image's create, binding the word as TEXT");

    // Its filtered list read binds TEXT (the 42883 the review measured).
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE priority = $1")
        .bind("urgent")
        .fetch_one(pool)
        .await
        .expect("the older image's TEXT-bound filter");
    assert_eq!(n, 1);

    // Its get decodes the column as a String.
    let word: String = sqlx::query_scalar("SELECT priority FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("the older image's String decode");
    assert_eq!(word, "urgent");

    // What it wrote is numbered, and this image reads it as urgent.
    assert_eq!(stored(pool, id).await, ("urgent".into(), 800));
    let repo = PgJobs::new(pool.clone());
    let job = repo
        .get_job(&boss_core::job::JobId::from_uuid(id))
        .await
        .expect("read")
        .expect("the row");
    assert_eq!(job.priority, Priority::Urgent);
    let filter = JobFilter {
        priority: Some(Priority::Urgent),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&filter, 10, 0).await.expect("list");
    assert_eq!((rows.len(), total), (1, 1), "this image's filter finds it");

    // Its priority move sets the word alone; the number follows it.
    sqlx::query("UPDATE jobs SET priority = $2 WHERE id = $1")
        .bind(id)
        .bind("scheduled")
        .execute(pool)
        .await
        .expect("the older image's move");
    assert_eq!(stored(pool, id).await, ("scheduled".into(), 100));
    let job = repo
        .get_job(&boss_core::job::JobId::from_uuid(id))
        .await
        .expect("read")
        .expect("the row");
    assert_eq!(job.priority, Priority::Scheduled);

    // Its whole-row write restates the same word: the number stays.
    sqlx::query("UPDATE jobs SET title = 'retitled', priority = $2 WHERE id = $1")
        .bind(id)
        .bind("scheduled")
        .execute(pool)
        .await
        .expect("the older image's whole-row update");
    assert_eq!(stored(pool, id).await, ("scheduled".into(), 100));
}

/// This image's writes leave the word the older image reads, and the
/// number its own reads take.
#[tokio::test(flavor = "multi_thread")]
async fn pg_this_image_keeps_the_word_the_older_image_reads() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut job = packet("this image", Priority::Emergency);
    repo.create_job(&job).await.expect("create");
    let id = *job.id.inner().as_uuid();
    assert_eq!(stored(&db.pool, id).await, ("emergency".into(), 900));

    job.priority = Priority::Standard;
    repo.update_job(&job).await.expect("update");
    assert_eq!(stored(&db.pool, id).await, ("standard".into(), 200));
}

/// D6: the migration numbers each legacy word a row holds with the
/// number the tree's registry migrates it to, and leaves the word. Run
/// here against the table put back in the shape before it, so the file
/// that runs on the live database is the file under test.
#[tokio::test(flavor = "multi_thread")]
async fn pg_the_migration_numbers_each_legacy_word_and_keeps_it() {
    let db = TestDb::new().await;
    let migration = include_str!(
        "../../../../infra/postgres/schema/20261209061435-a-packets-priority-is-stored-as-its-number.sql"
    );
    for undo in [
        "DROP TRIGGER IF EXISTS jobs_priority_number_follows_its_word ON jobs",
        "ALTER TABLE jobs DROP COLUMN IF EXISTS priority_number",
        "DROP FUNCTION IF EXISTS jobs_priority_number_follows_its_word()",
        "DROP FUNCTION IF EXISTS jobs_priority_number_of_word(TEXT)",
    ] {
        sqlx::query(undo)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|e| panic!("{undo}: {e}"));
    }
    let bands = boss_core::priority::bands().expect("the tree registry");
    let words = ["emergency", "urgent", "standard", "scheduled"];
    for word in words {
        sqlx::query(
            "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, \
             priority, opened_on) VALUES ($1, 'ad-hoc', 'custom', 's', $2, 'emp-a', 'open', $2, \
             '2026-12-09')",
        )
        .bind(Uuid::new_v4())
        .bind(word)
        .execute(&db.pool)
        .await
        .expect("a legacy row");
    }
    sqlx::raw_sql(migration)
        .execute(&db.pool)
        .await
        .expect("the migration runs over legacy rows");
    for word in words {
        let (kept, n): (String, i16) =
            sqlx::query_as("SELECT priority, priority_number FROM jobs WHERE title = $1")
                .bind(word)
                .fetch_one(&db.pool)
                .await
                .expect("the row, numbered");
        let want = bands.migrate(word).expect("every legacy word migrates");
        assert_eq!((kept.as_str(), u16::try_from(n).ok()), (word, Some(want)));
    }
    // The number's CHECK holds the range.
    let refused = sqlx::query("UPDATE jobs SET priority_number = 1001 WHERE title = 'urgent'")
        .execute(&db.pool)
        .await;
    assert!(refused.is_err(), "1001 is outside 0..=1000");
}
