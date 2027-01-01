use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::partition::Partition;
use boss_jobs::list_every::list_every;
use boss_jobs::port::{JobFilter, JobScope, JobsRepository};
use boss_jobs::{InMemoryJobs, PgJobs};
use boss_testing::TestDb;
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgPoolOptions};

const HELD_INDEX: &str = "jobs_held_gate_runs";

fn uses_index(plan: &Value, name: &str) -> bool {
    plan["Index Name"] == name
        || plan["Plans"]
            .as_array()
            .is_some_and(|children| children.iter().any(|child| uses_index(child, name)))
}

#[tokio::test]
async fn yard_held_gate_run_page_and_count_use_the_index_even_with_generic_plans() {
    let db = TestDb::new().await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    sqlx::raw_sql(
        r#"INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status,
                          priority, priority_number, opened_on, created_at, metadata)
         SELECT md5('yard-plan-' || i)::uuid,
                CASE WHEN i % 5 = 0 OR i <= 4 THEN 'gate-run' ELSE 'task' END,
                'custom', i::text, 'yard plan fixture',
                CASE WHEN i = 4 OR i > 6 THEN 'outside' ELSE 'inside' END,
                CASE WHEN i = 2 THEN 'open' ELSE 'closed' END,
                'standard', 200, DATE '2026-12-26', TIMESTAMPTZ '2026-12-26 00:00:00Z',
                CASE WHEN i = 1 THEN '{"hold":null}'::jsonb
                     WHEN i <= 6 OR (i % 5 = 0 AND (i / 5) % 5 < 3) THEN '{"hold":true}'::jsonb
                     ELSE jsonb_build_object('details', repeat(md5(i::text), 32)) END
         FROM generate_series(1, 24000) AS i;
         ANALYZE jobs;
         SET plan_cache_mode = force_generic_plan;"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let repository = PgJobs::new(pool.clone());
    let filter = JobFilter {
        kind: Some("gate-run".into()),
        metadata_has: Some("hold".into()),
        scope: JobScope::OwnerIs("inside".into()),
        ..Default::default()
    };
    let (first, total) = repository.list_jobs(&filter, 2, 0).await.unwrap();
    let (last, last_total) = repository.list_jobs(&filter, 2, 2).await.unwrap();
    let (whole, whole_total) = repository.list_jobs(&filter, 10, 0).await.unwrap();
    assert_eq!((total, last_total, whole_total), (4, 4, 4));
    let ids: Vec<_> = first.iter().chain(&last).map(|job| job.id).collect();
    assert_eq!(ids, whole.iter().map(|job| job.id).collect::<Vec<_>>());
    assert!(whole.iter().any(|job| job.metadata["hold"].is_null()));
    assert!(whole.iter().any(|job| job.status == JobStatus::Open));
    assert!(whole.iter().all(|job| job.owner_id == "inside"));

    let statements = sqlx::query(
        "SELECT name::text AS name, cardinality(parameter_types) AS parameter_count
         FROM pg_prepared_statements
         WHERE statement LIKE $1 AND statement LIKE $2
         AND generic_plans > 0",
    )
    .bind("%FROM jobs%")
    .bind("%metadata ? $%")
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(statements.len(), 2, "inspect the repository page and count");
    let mut indexed = 0;
    for statement in statements {
        let name: String = statement.get("name");
        assert!(
            name.starts_with("sqlx_s_")
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        );
        let parameters: i32 = statement.get("parameter_count");
        let mut args = vec!["NULL"; parameters as usize];
        args[0] = "'gate-run'";
        match parameters {
            30 => {
                args[4] = "2";
                args[5] = "0";
                args[6] = "'inside'";
                args[14] = "'hold'";
                args[21] = "false";
            }
            27 => {
                args[4] = "'inside'";
                args[12] = "'hold'";
            }
            other => panic!("unexpected list/count parameter count {other}"),
        }
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) EXECUTE \"{name}\"({})",
            args.join(",")
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        eprintln!("held gate-run query with {parameters} parameters: {plan}");
        indexed += usize::from(uses_index(&plan[0]["Plan"], HELD_INDEX));
    }
    assert_eq!(
        indexed, 2,
        "both generic plans must use the held gate-run index"
    );
}

/// The rules page asks for every packet that carries a dead letter, of any
/// kind (backlog aad6c5db). Its page and its count each unpacked every
/// packet ever filed, 1.5 s and 1.4 s live on 2026-12-28, to find 260.
#[tokio::test]
async fn the_dead_lettered_page_and_count_use_their_index_even_with_generic_plans() {
    a_keys_page_and_count_use_its_index("dead_letter", "jobs_dead_lettered").await;
}

/// GET /api/flags asks the same of every flagged packet, and took 3.4 s
/// to answer an empty list on 2026-12-29 (backlog aad6c5db).
#[tokio::test]
async fn the_flagged_page_and_count_use_their_index_even_with_generic_plans() {
    a_keys_page_and_count_use_its_index(boss_jobs::flags::FLAGS_KEY, "jobs_flagged").await;
}

async fn a_keys_page_and_count_use_its_index(key: &str, index: &str) {
    let db = TestDb::new().await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    sqlx::raw_sql(
        &r#"INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status,
                          priority, priority_number, opened_on, created_at, metadata)
         SELECT md5('dead-letter-' || i)::uuid, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
                'custom', i::text, 'dead letter fixture', 'o', 'closed',
                'standard', 200, DATE '2026-12-28', TIMESTAMPTZ '2026-12-28 00:00:00Z',
                CASE WHEN i = 1 THEN '{"dead_letter":null}'::jsonb
                     WHEN i <= 40 THEN '{"dead_letter":[{"rule":"r"}]}'::jsonb
                     WHEN i <= 60 THEN '{"hold":"dead_letter"}'::jsonb
                     ELSE jsonb_build_object('details', repeat(md5(i::text), 32)) END
         FROM generate_series(1, 24000) AS i;
         ANALYZE jobs;
         SET plan_cache_mode = force_generic_plan;"#
            .replace("dead_letter", key),
    )
    .execute(&pool)
    .await
    .unwrap();
    let filter = JobFilter {
        metadata_has: Some(key.into()),
        ..Default::default()
    };
    let (rows, total) = PgJobs::new(pool.clone())
        .list_jobs(&filter, 1000, 0)
        .await
        .unwrap();
    assert_eq!((rows.len(), total), (40, 40));

    let statements: Vec<(String, i32)> = sqlx::query_as(
        "SELECT name::text, cardinality(parameter_types) FROM pg_prepared_statements
         WHERE statement LIKE '%FROM jobs%' AND cardinality(parameter_types) > 20",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(statements.len(), 2, "the page and its count");
    let literal = format!("'{key}'");
    for (name, parameters) in statements {
        let mut args = vec!["NULL"; parameters as usize];
        if parameters == 30 {
            (args[4], args[5]) = ("1000", "0");
            (args[14], args[21]) = (&literal, "false");
        } else {
            args[12] = &literal;
        }
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (FORMAT JSON) EXECUTE \"{name}\"({})",
            args.join(",")
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            uses_index(&plan[0]["Plan"], index),
            "{parameters} parameters: {plan}"
        );
    }
}

/// Buffers a plan touched, its own and its children's.
fn buffers(plan: &Value) -> i64 {
    ["Shared Hit Blocks", "Shared Read Blocks"]
        .iter()
        .map(|key| plan[key].as_i64().unwrap_or(0))
        .sum()
}

/// The yard's held read costs one statement, and that statement unpacks
/// each stored record once (backlog aad6c5db). A long record is stored
/// out of line and compressed, and Postgres unpacks it again for every
/// expression that names the column, so the filter written over the
/// column cost four or five unpackings a row, and the count statement
/// did it all again: on 2026-12-27 that was most of the 1.5 to 2.6 s the
/// phase took live, for 190 rows. Neither shows in an answer, so this
/// counts them: the statements prepared, and the buffers each plan
/// touches beside a statement that unpacks every held run just once.
#[tokio::test]
async fn the_narrowed_held_read_is_one_statement_that_unpacks_each_row_once() {
    let db = TestDb::new().await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    // 600 held runs, each about 8 KB stored out of line, with and without
    // a submission; one in fifty is on a branch no car carries. The other
    // rows are short, and make the partial index worth reading.
    sqlx::raw_sql(
        r#"INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status,
                          priority, priority_number, opened_on, created_at, metadata)
         SELECT md5('unpacked-' || i)::uuid,
                CASE WHEN i <= 600 THEN 'gate-run' ELSE 'task' END,
                'custom', i::text, 'unpacked fixture', 'o', 'closed',
                'standard', 200, DATE '2026-12-26', TIMESTAMPTZ '2026-12-26 00:00:00Z',
                CASE WHEN i > 600 THEN '{}'::jsonb ELSE
                  jsonb_build_object('hold', 'x', 'branch', b, 'long',
                    (SELECT string_agg(md5(i || '-' || n), '') FROM generate_series(1, 400) n))
                  || CASE WHEN i % 2 = 0 THEN jsonb_build_object('gate_submission',
                       jsonb_build_object('source', jsonb_build_object('branch', b)))
                     ELSE '{}'::jsonb END END
         FROM generate_series(1, 12000) AS i,
              LATERAL (SELECT CASE WHEN i % 50 < 1 THEN 'owed' ELSE 'spent' END AS b) AS named;
         ANALYZE jobs;"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let explain = async |statement: &str| -> Value {
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {statement}"
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        plan[0]["Plan"].clone()
    };
    let once = buffers(
        &explain("SELECT count(metadata || '{}'::jsonb) FROM jobs WHERE kind = 'gate-run'").await,
    );
    assert!(
        once > 1200,
        "case error: {once} buffers, so no run is stored out of line"
    );

    let filter = JobFilter {
        kind: Some("gate-run".into()),
        metadata_has: Some("hold".into()),
        unawaited_gate_runs: Some(vec!["spent".into()]),
        ..Default::default()
    };
    let owed = list_every(&PgJobs::new(pool.clone()), &filter, 1000)
        .await
        .unwrap();
    assert_eq!(owed.len(), 12);
    let statements: Vec<(String, i32)> = sqlx::query_as(
        "SELECT name::text, cardinality(parameter_types) FROM pg_prepared_statements
         WHERE statement LIKE '%FROM jobs%' AND cardinality(parameter_types) > 20",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        statements.len(),
        1,
        "a page that holds the whole set counts it: {statements:?}"
    );
    let (name, parameters) = &statements[0];
    assert_eq!(*parameters, 30, "the page, not the count");
    let mut args = vec!["NULL"; 30];
    args[0] = "'gate-run'";
    args[4] = "1000";
    args[5] = "0";
    args[14] = "'hold'";
    args[21] = "false";
    args[29] = "ARRAY['spent']";
    for mode in ["force_custom_plan", "force_generic_plan"] {
        sqlx::raw_sql(&format!("SET plan_cache_mode = {mode}"))
            .execute(&pool)
            .await
            .unwrap();
        let plan = explain(&format!("EXECUTE \"{name}\"({})", args.join(","))).await;
        assert_eq!(plan["Actual Rows"].as_f64(), Some(12.0), "{mode}: {plan}");
        assert!(uses_index(&plan, HELD_INDEX), "{mode}: {plan}");
        let touched = buffers(&plan);
        assert!(
            touched * 2 < once * 3,
            "{mode}: {touched} buffers, where unpacking each run once takes {once}: {plan}"
        );
    }
}

fn day(d: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 4, d).unwrap()
}

/// The two literal conditions narrow a list that asks for held gate-runs
/// and no other: written onto every gate-run list they would hide the
/// unheld runs, onto every `hold` list the held packets of other kinds,
/// and onto real rows only the simulated ones. All three wrong versions
/// passed the test above (review 5ad3b84e of car c5173906).
#[tokio::test]
async fn only_a_held_gate_run_list_is_narrowed_to_held_gate_runs() {
    let db = TestDb::new().await;
    let pg = PgJobs::new(db.pool.clone());
    for (kind, partition, metadata) in [
        ("gate-run", Partition::Real, json!({"hold": "x"})),
        ("gate-run", Partition::Simulated, json!({"hold": "x"})),
        ("gate-run", Partition::Real, json!({"branch": "x"})),
        ("ship-a-change", Partition::Real, json!({"hold": "x"})),
    ] {
        let subject = Subject::new("custom", "s");
        let mut j = Job::new(kind, subject, "t", "emp-1", Priority::Standard, day(1));
        j.partition = partition;
        j.metadata = metadata;
        pg.create_job(&j).await.unwrap();
    }
    for (kind, has, want) in [
        (Some("gate-run"), None, 3),
        (None, Some("hold"), 3),
        (Some("ship-a-change"), Some("hold"), 1),
        (Some("gate-run"), Some("branch"), 1),
        (Some("gate-run"), Some("hold"), 2),
    ] {
        let filter = JobFilter {
            kind: kind.map(str::to_string),
            metadata_has: has.map(str::to_string),
            ..Default::default()
        };
        let (rows, total) = pg.list_jobs(&filter, 10, 0).await.unwrap();
        assert_eq!((rows.len(), total), (want, want as i64), "{kind:?} {has:?}");
    }
}

/// The narrowed statement answers as the plain one does (the same set
/// asked through `kinds`, which takes no literal) and as the in-memory
/// adapter does: the same rows, order and total, whatever the scope,
/// status, partition or page (from review 5ad3b84e), with and without the
/// yard's own filter over it.
#[tokio::test]
async fn the_held_read_equals_the_plain_read_and_the_in_memory_one() {
    let db = TestDb::new().await;
    let pg = PgJobs::new(db.pool.clone());
    let mem = InMemoryJobs::new();
    let metadata = [
        json!({"hold": null, "branch": "spent"}),
        json!({"hold": "", "branch": "live"}),
        json!({"hold": false, "train_gate": true}),
        json!({"hold": {"a": 1}}),
        json!({"hold": "why", "train_gate": "true", "branch": "spent"}),
        json!({"branch": "spent"}),
        json!({"nested": {"hold": "x"}}),
        json!({"hold ": "x", "Hold": 1}),
        Value::Null,
    ];
    let mut n = 0u32;
    for kind in ["gate-run", "gate-runs", "ship-a-change"] {
        for status in [JobStatus::Open, JobStatus::Closed, JobStatus::Cancelled] {
            for metadata in &metadata {
                for partition in [Partition::Real, Partition::Simulated, Partition::Shadow] {
                    n += 1;
                    let mut j = Job::new(
                        kind,
                        Subject::new("account", format!("a-{}", n % 3)),
                        "t",
                        format!("emp-{}", n % 2),
                        Priority::Standard,
                        day(1 + n % 4),
                    );
                    j.id = JobId::from_uuid(uuid::Uuid::from_u128(u128::from(n) * 7919));
                    j.status = status;
                    j.metadata = metadata.clone();
                    j.partition = partition;
                    let at = chrono::DateTime::from_timestamp(1_775_000_000 + i64::from(n % 5), 0);
                    pg.create_job_at(&j, at.unwrap(), &[]).await.unwrap();
                    mem.create_job_at(&j, at.unwrap(), &[]).await.unwrap();
                }
            }
        }
    }
    let ids = |jobs: Vec<Job>| -> Vec<JobId> { jobs.iter().map(|j| j.id).collect() };
    let mut answered = std::collections::BTreeSet::new();
    for scope in [
        JobScope::All,
        JobScope::None,
        JobScope::OwnerIs("emp-1".into()),
        JobScope::OwnerIn(vec!["emp-0".into(), "emp-9".into()]),
        JobScope::OwnerIn(vec![]),
        JobScope::AccountIn(vec!["a-1".into()]),
    ] {
        for status in [None, Some(JobStatus::Open), Some(JobStatus::Cancelled)] {
            for partition in [None, Some(Partition::Simulated)] {
                for unawaited in [None, Some(vec!["spent".to_string()])] {
                    let held = JobFilter {
                        kind: Some("gate-run".into()),
                        metadata_has: Some("hold".into()),
                        scope: scope.clone(),
                        status,
                        partition,
                        unawaited_gate_runs: unawaited,
                        ..Default::default()
                    };
                    let plain = JobFilter {
                        kind: None,
                        kinds: Some(vec!["gate-run".into()]),
                        ..held.clone()
                    };
                    let whole = ids(list_every(&pg, &held, 1000).await.unwrap());
                    answered.insert(whole.len());
                    for page in [7, 15, 1000] {
                        let read = async |filter, offset| {
                            let (rows, total) = pg.list_jobs(filter, page, offset).await.unwrap();
                            (ids(rows), total)
                        };
                        let paged = ids(list_every(&pg, &held, page).await.unwrap());
                        assert_eq!(paged, whole, "{held:?} page {page}");
                        for offset in [0, page, 1000] {
                            let got = read(&held, offset).await;
                            assert_eq!(got, read(&plain, offset).await, "{held:?} {page} {offset}");
                            let (rows, total) = mem.list_jobs(&held, page, offset).await.unwrap();
                            assert_eq!(got, (ids(rows), total), "{held:?} {page} {offset}");
                        }
                    }
                }
            }
        }
    }
    // 45 held gate-runs; the filter leaves out nine train gates and the
    // six closed runs of the spent branch (three with a null hold, three
    // whose train word is text).
    assert!(
        answered.contains(&45) && answered.contains(&30),
        "{answered:?}"
    );
}
