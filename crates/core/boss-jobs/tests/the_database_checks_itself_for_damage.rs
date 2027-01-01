//! The database's check of itself (backlog 8eb77136, design 61132475),
//! against a real Postgres: `infra/postgres/database-integrity.py`, and the
//! tick that asks whether a check is owed, `database-integrity.sh`, against
//! the machine gate and the identity reader the jobs API itself runs.
//!
//! DAMAGE IS MADE THE WAY POSTGRES'S OWN AMCHECK TEST MAKES IT: an index
//! built under one ordering and read under the opposite one, by changing the
//! comparison function its operator class calls. The index is then out of
//! order on disk, as the damaged index of 2026-12-24 was.

use axum::extract::{Path as Named, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
use boss_policy_client::CurrentUser;
use boss_testing::{
    TestDb, feed_stdin, repo_root, scratch_dir, without_proxy, write_exec, write_file,
};
use serde_json::{Value, json};
use sqlx::Executor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn checker(url: &str, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new("python3")
        .arg("-B")
        .arg(repo_root().join("infra/postgres/database-integrity.py"))
        .args(args)
        .env("DATABASE_URL", url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 runs");
    feed_stdin(&mut child, stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn said(out: &Output) -> String {
    let (o, e) = (&out.stdout, &out.stderr);
    format!(
        "{}{}",
        String::from_utf8_lossy(o),
        String::from_utf8_lossy(e)
    )
}

fn reds(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.starts_with("RED ")).collect()
}

async fn fixture_database() -> TestDb {
    // The fixtures need amcheck and their own objects. Repeatedly dropping
    // the platform schema in one transaction exhausted the test server's
    // lock table when multiple runs exercised this target.
    let db = TestDb::new_without(&[".sql"]).await;
    db.pool
        .execute("CREATE EXTENSION IF NOT EXISTS amcheck; CREATE TABLE held(n int4 PRIMARY KEY);")
        .await
        .unwrap();
    db
}

#[test]
fn checker_guards_have_deterministic_fixtures() {
    let out = Command::new("python3")
        .arg("-B")
        .arg(repo_root().join("infra/postgres/database-integrity_test.py"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
}

/// `--check` over `held` and what was made after it, with one shell command
/// run just before the first statement that holds `at`. It prints the SQLSTATE
/// of each statement Postgres refused.
fn check_while(db: &TestDb, at: &str, act: &str) -> (Option<i32>, String) {
    let program = r#"
import runpy
import subprocess
import sys

path, at, act = sys.argv[1:]
state = runpy.run_path(path)['check'].__globals__
read = state['psql']
for name in ['INDEXES', 'TABLES']:
    whole = state[name]
    state[name] = whole.replace(' ORDER BY', " AND c.oid >= 'public.held'::regclass::oid ORDER BY")
    assert state[name] != whole

def psql(sql, seconds):
    global act
    if act and at in sql:
        now, act = act, None
        subprocess.run(['bash', '-euc', now], check=True)
    try:
        return read(sql, seconds)
    except state['Failed'] as error:
        print('refused', error.state, sql)
        raise

state['psql'] = psql
code = state['check'](False, {'index': 5, 'table': 5})
assert not act, f'no statement holds {at!r}'
sys.exit(code)
"#;
    let out = Command::new("python3")
        .args(["-B", "-c", program])
        .arg(repo_root().join("infra/postgres/database-integrity.py"))
        .args([at, act])
        .env("DATABASE_URL", db.url())
        .output()
        .unwrap();
    (out.status.code(), said(&out))
}

/// SQL as a command for `check_while`, each statement in its own transaction.
fn sql(statements: &str) -> String {
    format!("psql -Xq -v ON_ERROR_STOP=1 \"$DATABASE_URL\" >&2 <<'SQL'\n{statements}\nSQL")
}

async fn oid(db: &TestDb, name: &str) -> String {
    sqlx::query_scalar("SELECT $1::regclass::oid::text")
        .bind(name)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// What goes away is counted and named, and what stands in its place is
/// checked: neither left a trace (landed review c0e730d2, F2 and F4).
#[tokio::test(flavor = "multi_thread")]
async fn what_goes_away_is_named_and_what_replaces_it_is_checked() {
    let db = fixture_database().await;
    db.pool
        .execute("CREATE INDEX vanishes ON held(n);")
        .await
        .unwrap();
    let old = oid(&db, "vanishes").await;
    let (rc, text) = check_while(
        &db,
        "bt_index_check(",
        &sql("DROP INDEX vanishes; CREATE INDEX vanishes ON held(n);"),
    );
    assert_ne!(old, oid(&db, "vanishes").await);
    assert_eq!(rc, Some(0), "{text}");
    assert!(
        text.contains(&format!("refused XX000 SELECT bt_index_check({old}::")),
        "{text}"
    );
    assert!(reds(&text).is_empty(), "{text}");
    assert!(
        text.contains("gone during the check: 1 (index:public.vanishes)\nverdict: finished ")
            // The primary key and the new one.
            && text.contains(" indexes=2 tables=1 damaged=0 not_checked=0 gone=1\n"),
        "{text}"
    );

    let mut forty = String::new();
    for n in 0..40 {
        forty += &format!("CREATE INDEX t_{n:02} ON held(n);");
    }
    db.pool.execute(forty.as_str()).await.unwrap();
    let (rc, text) = check_while(
        &db,
        "bt_index_check(",
        &sql(&forty.replace("CREATE", "DROP").replace(" ON held(n)", "")),
    );
    assert_eq!(rc, Some(0), "{text}");
    assert!(
        text.contains("gone during the check: 40 (index:public.t_00, index:public.t_01, ")
            && text.contains(", and 32 more)\nverdict: finished ")
            && text.contains(" not_checked=0 gone=40\n"),
        "{text}"
    );

    // A table between its size and its first slice; before its size; and one
    // left with fewer pages than the slice names.
    for (at, act, end) in [
        (
            "verify_heapam(",
            "DROP TABLE t;",
            "tables=1 damaged=0 not_checked=0 gone=1\n",
        ),
        (
            "pg_relation_size(",
            "DROP TABLE t;",
            "tables=1 damaged=0 not_checked=0 gone=1\n",
        ),
        (
            "verify_heapam(",
            "TRUNCATE t; INSERT INTO t VALUES (1);",
            "tables=2 damaged=0 not_checked=0 gone=0\n",
        ),
    ] {
        db.pool
            .execute(
                "DROP TABLE IF EXISTS t; CREATE TABLE t(n int4);
                 INSERT INTO t SELECT generate_series(1, 5000);",
            )
            .await
            .unwrap();
        let at = format!("{at}{}", oid(&db, "t").await);
        let (rc, text) = check_while(&db, &at, &sql(act));
        assert_eq!(rc, Some(0), "{act}: {text}");
        assert!(reds(&text).is_empty(), "{act}: {text}");
        assert!(text.contains(end), "{act}: {text}");
    }
}

/// The damaged index of the review, rebuilt before its turn into another
/// damaged one: the check said finished, damaged=0.
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_index_that_replaces_a_damaged_one_is_found_in_the_same_check() {
    let db = fixture_database().await;
    db.pool.execute(FICKLE).await.unwrap();
    db.pool.execute("DROP TABLE unusable;").await.unwrap();
    let old = oid(&db, "fickle_n").await;
    let order = |sign: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION fickle_cmp(int4, int4) RETURNS int LANGUAGE sql IMMUTABLE
             AS 'SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 {sign} $2 THEN 1 ELSE -1 END';"
        )
    };
    let act = format!(
        "{} REINDEX INDEX CONCURRENTLY fickle_n; {}",
        order(">"),
        order("<")
    );
    let (rc, text) = check_while(&db, "bt_index_check(", &sql(&act));
    assert_ne!(old, oid(&db, "fickle_n").await);
    assert_eq!(rc, Some(1), "{text}");
    let found = reds(&text);
    assert_eq!(found.len(), 1, "{text}");
    assert!(
        found[0].starts_with("RED index:public.fickle_n damaged: item order invariant violated"),
        "{text}"
    );
    assert!(
        text.contains("gone during the check: 1 (index:public.fickle_n)")
            && text.contains(" damaged=1 not_checked=0 gone=1\n"),
        "{text}"
    );
}

async fn until_not_valid(db: &TestDb, like: &str, count: i64) {
    for _ in 0..200 {
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
              WHERE NOT i.indisvalid AND c.relname LIKE $1",
        )
        .bind(like)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if found == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never {count} not valid like {like}");
}

/// A concurrent build held up by an open transaction is not damage, on one
/// index or on a table with two, before the swap or after it; what a failed
/// one left behind is, also while the next build runs (F3).
#[tokio::test(flavor = "multi_thread")]
async fn an_index_being_built_is_not_damage_and_one_left_by_a_failed_build_is() {
    let db = fixture_database().await;
    db.pool
        .execute(
            "CREATE TABLE busy(n int4); INSERT INTO busy SELECT generate_series(1, 2000);
             CREATE INDEX busy_a ON busy(n); CREATE INDEX busy_b ON busy(n);",
        )
        .await
        .unwrap();
    let start = |build: &'static str| {
        let pool = db.pool.clone();
        tokio::spawn(async move { pool.execute(build).await.map(|_| ()) })
    };
    // A writer holds a build up before the new index is filled, and a reader
    // before the old one, set aside, is dropped.
    let (writer, reader) = ("INSERT INTO busy VALUES (0)", "SELECT count(*) FROM busy");
    for (holder, build, like, names) in [
        (
            writer,
            "REINDEX INDEX CONCURRENTLY busy_a",
            "%_ccnew",
            vec!["busy_a_ccnew"],
        ),
        (
            writer,
            "REINDEX TABLE CONCURRENTLY busy",
            "%_ccnew",
            vec!["busy_a_ccnew", "busy_b_ccnew"],
        ),
        (
            reader,
            "REINDEX INDEX CONCURRENTLY busy_a",
            "%_ccold",
            vec!["busy_a_ccold"],
        ),
        (
            reader,
            "REINDEX TABLE CONCURRENTLY busy",
            "%_ccold",
            vec!["busy_a_ccold", "busy_b_ccold"],
        ),
        (
            writer,
            "CREATE INDEX CONCURRENTLY busy_c ON busy(n)",
            "busy_c",
            vec!["busy_c"],
        ),
    ] {
        let mut held = db.pool.begin().await.unwrap();
        held.execute(holder).await.unwrap();
        let building = start(build);
        until_not_valid(&db, like, names.len() as i64).await;
        let (rc, text) = check_while(&db, "FROM pg_index", "true");
        held.rollback().await.unwrap();
        building.await.unwrap().unwrap();
        assert_eq!(rc, Some(0), "{holder}, {build}: {text}");
        assert!(reds(&text).is_empty(), "{holder}, {build}: {text}");
        let said = format!("\nbeing built now and not checked: {} (", names.len());
        assert!(text.contains(&said), "{holder}, {build}: {text}");
        for name in names {
            assert!(text.contains(&format!("index:public.{name}")), "{text}");
        }
    }
    db.pool.execute("DROP INDEX busy_c;").await.unwrap();

    // The swap comes between the list and the index's turn, so amcheck finds
    // it set aside (0A000).
    let mut held = db.pool.begin().await.unwrap();
    held.execute(reader).await.unwrap();
    let old = oid(&db, "busy_a").await;
    let act = format!(
        "psql -Xq \"$DATABASE_URL\" -c 'REINDEX INDEX CONCURRENTLY busy_a' >/dev/null 2>&1 &
         for _ in $(seq 100); do
             aside=$(psql -XqAt \"$DATABASE_URL\" -c \"SELECT count(*) FROM pg_class
                 WHERE oid = {old} AND relname = 'busy_a_ccold'\")
             [ \"$aside\" = 1 ] && exit 0
             sleep 0.05
         done
         exit 1"
    );
    let (rc, text) = check_while(&db, &format!("bt_index_check({old}:"), &act);
    held.rollback().await.unwrap();
    assert_eq!(rc, Some(0), "{text}");
    assert!(
        text.contains(&format!("refused 0A000 SELECT bt_index_check({old}:"))
            && text.contains("being built now and not checked: 1 (index:public.busy_a_ccold)"),
        "{text}"
    );
    until_not_valid(&db, "%", 0).await;

    // Stopped half way, a rebuild leaves its copies behind.
    let mut held = db.pool.begin().await.unwrap();
    held.execute(writer).await.unwrap();
    let stopped = start("REINDEX TABLE CONCURRENTLY busy");
    until_not_valid(&db, "%_ccnew", 2).await;
    db.pool
        .execute("SELECT pg_cancel_backend(pid) FROM pg_stat_progress_create_index WHERE datname = current_database()")
        .await
        .unwrap();
    assert!(stopped.await.unwrap().is_err(), "the rebuild was stopped");
    let left_behind = |rc: Option<i32>, text: &str| {
        assert_eq!(rc, Some(1), "{text}");
        assert_eq!(reds(text).len(), 2, "{text}");
        for name in ["busy_a_ccnew", "busy_b_ccnew"] {
            let red = format!("RED index:public.{name} unusable: ");
            assert!(text.contains(&red), "{text}");
        }
    };
    let (rc, text) = check_while(&db, "FROM pg_index", "true");
    left_behind(rc, &text);
    assert!(!text.contains("being built now"), "{text}");

    // The next build of the same table hides neither.
    let building = start("REINDEX INDEX CONCURRENTLY busy_a");
    until_not_valid(&db, "busy%", 3).await;
    let (rc, text) = check_while(&db, "FROM pg_index", "true");
    held.rollback().await.unwrap();
    building.await.unwrap().unwrap();
    left_behind(rc, &text);
    assert!(
        text.contains("being built now and not checked: 1 (index:public.busy_a_ccnew1)"),
        "{text}"
    );
}

/// Corrupt only this fixture's catalog. Every row in the heap has an XID
/// older than the table now claims, so verify_heapam reports all of them.
#[tokio::test(flavor = "multi_thread")]
async fn widespread_damage_keeps_the_verdict_and_names_its_overflow() {
    let db = fixture_database().await;
    db.pool
        .execute(
            "CREATE TABLE damaged_heap (n int4);
             INSERT INTO damaged_heap SELECT generate_series(1, 500000);",
        )
        .await
        .unwrap();
    db.pool
        .execute(
            "UPDATE pg_class SET relfrozenxid = pg_current_xact_id()::text::xid
              WHERE oid = 'damaged_heap'::regclass;
             DO $$ BEGIN
                FOR n IN 1..420 LOOP
                    EXECUTE format('CREATE INDEX damaged_%s ON held(n)', n);
                END LOOP;
             END $$;
             UPDATE pg_index SET indisvalid = false WHERE indrelid = 'held'::regclass;",
        )
        .await
        .unwrap();

    // Bound the client and its psql child, without changing the worker or
    // the server. The previous checker buffered every row twice.
    let program = "import resource, runpy, sys\n\
        resource.setrlimit(resource.RLIMIT_AS, (64 * 1024 * 1024,) * 2)\n\
        runpy.run_path(sys.argv.pop(1), run_name='__main__')\n";
    let out = Command::new("python3")
        .args(["-B", "-c", program])
        .arg(repo_root().join("infra/postgres/database-integrity.py"))
        .arg("--check")
        .env("DATABASE_URL", db.url())
        .output()
        .unwrap();
    let text = said(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("table:public.damaged_heap damaged: 500000 finding(s)"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("RED check:overflow ") && line.contains("398 beyond")),
        "{text}"
    );
    assert!(text.contains("verdict: finished ") && text.contains(" damaged=422 not_checked=0"));
    let carried: usize = text
        .lines()
        .filter(|l| l.starts_with("RED ") || l.starts_with("verdict: "))
        .map(|l| l.len() + 1)
        .sum();
    assert!(
        carried < 48_000,
        "packet's evidence would be cut at {carried} bytes"
    );
}

#[test]
fn a_timed_out_scan_reports_damage_found_before_the_timeout() {
    let program = r#"
import runpy
import sys

check = runpy.run_path(sys.argv[1])['check']
state = check.__globals__
state['started'] = lambda: '2026-12-26T12:00:00.000000Z'

def psql(sql, seconds):
    if sql == state['INDEXES']:
        return [('1', 'public.bad', 'btree', 'f', 'f'), ('2', 'public.next', 'btree', 't', 'f')]
    if sql == state['TABLES']:
        return []
    state['interrupt'](None, None)

state['psql'] = psql
sys.exit(check(False, {'index': 60, 'table': 60}))
"#;
    let out = Command::new("python3")
        .args(["-B", "-c", program])
        .arg(repo_root().join("infra/postgres/database-integrity.py"))
        .output()
        .unwrap();
    let text = said(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("RED index:public.bad unusable: "), "{text}");
    assert!(
        text.contains("RED check:unfinished not-checked: ")
            && text.contains("the check's time limit expired")
            && text.contains("verdict: unfinished start=2026-12-26T12:00:00.000000Z")
            && text.contains(" damaged=1 not_checked=unknown"),
        "{text}"
    );
}

const FICKLE: &str = "
    CREATE TABLE fickle(n int4);
    INSERT INTO fickle SELECT generate_series(1, 2000);
    CREATE FUNCTION fickle_cmp(int4, int4) RETURNS int LANGUAGE sql IMMUTABLE
        AS 'SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 > $2 THEN 1 ELSE -1 END';
    CREATE OPERATOR CLASS fickle_ops FOR TYPE int4 USING btree AS
        OPERATOR 1 < (int4, int4), OPERATOR 2 <= (int4, int4), OPERATOR 3 = (int4, int4),
        OPERATOR 4 >= (int4, int4), OPERATOR 5 > (int4, int4), FUNCTION 1 fickle_cmp(int4, int4);
    CREATE INDEX fickle_n ON fickle USING btree (n fickle_ops);
    CREATE OR REPLACE FUNCTION fickle_cmp(int4, int4) RETURNS int LANGUAGE sql IMMUTABLE
        AS 'SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 < $2 THEN 1 ELSE -1 END';
    CREATE TABLE unusable(n int4);
    CREATE INDEX unusable_n ON unusable(n);
    UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'unusable_n'::regclass;";

/// The checker reads the real schema and reports what it cannot inspect.
#[tokio::test(flavor = "multi_thread")]
async fn a_sound_database_finishes_and_names_whats_not_covered() {
    let db = TestDb::new().await;
    let url = db.url();
    let sound = checker(&url, &["--check", "--rows"], "");
    let text = said(&sound);
    assert_eq!(sound.status.code(), Some(0), "{text}");
    assert_eq!(reds(&text), Vec::<&str>::new());
    assert!(text.contains("verdict: finished start=") && text.contains(" rows=yes indexes="));
    for name in [" indexes=", " tables="] {
        let n = text.split(name).nth(1).unwrap().split(' ').next().unwrap();
        assert!(n.parse::<usize>().unwrap() > 100, "{name}: {text}");
    }
    // jobs.metadata is searched through a GIN index.
    assert!(
        text.contains("not covered: ") && text.contains("public.jobs_metadata_gin"),
        "{text}"
    );
}

/// One damaged index and one that Postgres marks unusable, then a
/// table the check may not lock.
#[tokio::test(flavor = "multi_thread")]
async fn damage_is_named_and_what_was_not_checked_is_never_a_pass() {
    let db = fixture_database().await;
    let url = db.url();
    db.pool.execute(FICKLE).await.unwrap();
    let damaged = checker(&url, &["--check"], "");
    let text = said(&damaged);
    assert_eq!(damaged.status.code(), Some(1), "{text}");
    let found = reds(&text);
    assert_eq!(found.len(), 2, "{text}");
    let names = |start: &str| found.iter().any(|l| l.starts_with(start));
    assert!(names(
        "RED index:public.fickle_n damaged: item order invariant violated"
    ));
    assert!(names("RED index:public.unusable_n unusable: "));
    // Damage found is an answer, so this check finished.
    assert!(text.contains("verdict: finished ") && text.contains(" damaged=2 not_checked=0"));

    db.pool
        .execute("DROP TABLE fickle, unusable")
        .await
        .unwrap();
    let mut holder = db.pool.begin().await.unwrap();
    holder
        .execute("LOCK TABLE held IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let locked = checker(&url, &["--check"], "");
    holder.rollback().await.unwrap();
    let text = said(&locked);
    assert_eq!(locked.status.code(), Some(1), "{text}");
    let found = reds(&text);
    assert_eq!(found.len(), 1, "one line for all of it: {text}");
    assert!(found[0].starts_with("RED check:unfinished not-checked: "));
    // The locked table and its index, and nothing else, went unread.
    assert!(
        found[0].contains("55P03") && text.contains(" not_checked=2"),
        "{text}"
    );
    assert!(text.contains("verdict: unfinished "));
}

/// A quoted name may hold a space, a tab or a line break. Each is read whole
/// and reported as its own object: the alarm files one item for each, so two
/// names that read alike would hide one of them (review f7e510e7 of car
/// 39c07d01).
#[tokio::test(flavor = "multi_thread")]
async fn no_two_names_are_reported_as_one_and_none_stops_the_check() {
    let db = fixture_database().await;
    let named = "
        CREATE TABLE \"to\tld\nof\"(n int4);
        CREATE INDEX \"Sales west\" ON held(n);
        CREATE INDEX \"Sales_west\" ON held(n);
        CREATE INDEX \"Sales%20west\" ON held(n);
        CREATE INDEX \"a\tb\nc\\\" ON held(n);
        UPDATE pg_index SET indisvalid = false
            WHERE indrelid = 'held'::regclass AND NOT indisprimary;";
    db.pool.execute(named).await.unwrap();
    let out = checker(&db.url(), &["--check"], "");
    let text = said(&out);
    let mut found: Vec<_> = reds(&text)
        .into_iter()
        .map(|line| line.split(' ').nth(1).unwrap())
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            r#"index:public."Sales%20west""#,
            r#"index:public."Sales%2520west""#,
            r#"index:public."Sales_west""#,
            r#"index:public."a%09b%0Ac\""#,
        ],
        "{text}"
    );
    assert!(
        text.contains("verdict: finished ") && text.contains(" damaged=4 not_checked=0"),
        "{text}"
    );
}

/// Every statement runs in a read-only transaction.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_can_only_read() {
    let db = TestDb::new().await;
    let program = "import importlib.util, sys\n\
        spec = importlib.util.spec_from_file_location('check', sys.argv[1])\n\
        check = importlib.util.module_from_spec(spec); spec.loader.exec_module(check)\n\
        try: check.psql('DELETE FROM jobs RETURNING id', 10)\n\
        except check.Failed as error: print(error.state)\n";
    let out = Command::new("python3")
        .args(["-B", "-c", program])
        .arg(repo_root().join("infra/postgres/database-integrity.py"))
        .env("DATABASE_URL", db.url())
        .output()
        .unwrap();
    assert_eq!(said(&out).trim(), "25006", "read_only_sql_transaction");
}

/// `--due` over the recorded checks: once after a start, once a week with
/// the rows, not within the hour of one that did not finish, and not while a
/// schema file is not yet recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_is_owed_after_a_start_and_once_a_week() {
    const DAY: i32 = 24 * 60;
    let db = TestDb::new().await;
    let url = db.url();
    db.pool
        .execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations(id text PRIMARY KEY, checksum text);
             INSERT INTO schema_migrations(id, checksum) VALUES ('000-one.sql', 'x')",
        )
        .await
        .unwrap();
    let schema = scratch_dir("database-integrity-schema");
    write_file(&schema.join("000-one.sql"), "SELECT 1;\n");
    let start: String = sqlx::query_scalar(
        "SELECT to_char(pg_postmaster_start_time() AT TIME ZONE 'UTC', \
         'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let mut closed = std::collections::BTreeMap::new();
    for minutes in [0, 30, 60, 90, DAY, 8 * DAY] {
        let at: String = sqlx::query_scalar(
            "SELECT to_char((now() - make_interval(mins => $1)) AT TIME ZONE 'UTC', \
             'YYYY-MM-DD\"T\"HH24:MI:SS.US\"+00:00\"')",
        )
        .bind(minutes)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        closed.insert(minutes, at);
    }
    let ran = |verdict: &str, start: &str, rows: &str, minutes: i32| {
        let output = format!("not covered: none\nverdict: {verdict} start={start} rows={rows} x\n");
        serde_json::json!({
            "metadata": {"closed_at": closed[&minutes]},
            "steps": [{"spec_slug": "run", "metadata": {"output": output}}],
        })
    };
    let due = |packets: Vec<serde_json::Value>, schema: &Path| {
        let args = ["--due", "--schema", schema.to_str().unwrap()];
        let out = checker(&url, &args, &serde_json::json!(packets).to_string());
        (out.status.code().unwrap(), said(&out))
    };
    let older = "2026-12-18T00:00:00.000000Z";
    let absent = |minutes: i32, output: &str| {
        serde_json::json!({
            "metadata": {"closed_at": closed[&minutes]},
            "steps": [{"spec_slug": "run", "metadata": {"output": output, "exit_status": "124"}}],
        })
    };
    let same_start = format!("check started: start={start} rows=yes\n");
    for (case, packets, code, words) in [
        ("never checked", vec![], 75, "rows=yes"),
        (
            "checked",
            vec![ran("finished", &start, "yes", DAY)],
            0,
            "is checked",
        ),
        (
            "a new start",
            vec![ran("finished", older, "yes", DAY)],
            75,
            "rows=no",
        ),
        (
            "a week since the rows were read",
            vec![
                ran("finished", &start, "no", 60),
                ran("finished", &start, "yes", 8 * DAY),
            ],
            75,
            "rows=yes",
        ),
        (
            "not finished just now",
            vec![ran("unfinished", &start, "no", 30)],
            0,
            "less than an hour ago",
        ),
        (
            "not finished, later",
            vec![ran("unfinished", &start, "no", 90)],
            75,
            "rows=yes",
        ),
        (
            "a recent terminal packet with no verdict",
            vec![absent(30, &same_start)],
            0,
            "less than an hour ago",
        ),
        (
            "a missing verdict for an earlier start",
            vec![absent(
                30,
                &format!("check started: start={older} rows=yes\n"),
            )],
            75,
            "rows=yes",
        ),
        (
            "a missing verdict with no start",
            vec![absent(0, "timeout")],
            0,
            "less than an hour ago",
        ),
        (
            "a missing verdict, after the retry interval",
            vec![absent(90, "timeout")],
            75,
            "rows=yes",
        ),
    ] {
        let (rc, text) = due(packets, &schema);
        assert_eq!(rc, code, "{case}: {text}");
        assert!(text.contains(words), "{case}: {text}");
    }
    write_file(&schema.join("001-two.sql"), "SELECT 1;\n");
    let (rc, text) = due(vec![], &schema);
    assert_eq!(rc, 0, "{text}");
    assert!(text.contains("not recorded, first 001-two.sql"), "{text}");
}

/// Take `name`'s entry out of one index of the catalog, as a page lost on
/// disk does: its row is written again while that index takes no entries.
/// Reading a table costs more here than using its index, which a large
/// schema does by its size: a small one hid this.
fn lose_entry(db: &TestDb, catalog: &str, key: &str, through: &str, name: &str) {
    let found = format!("{key} = (SELECT oid FROM pg_class WHERE relname = '{name}')");
    // Each in a session of its own: one that has read the catalog's list of
    // indexes keeps it.
    let turn = |on: &str| {
        format!("UPDATE pg_index SET indislive = {on} WHERE indexrelid = '{through}'::regclass;")
    };
    let rewrite = format!(
        "WITH row AS (DELETE FROM {catalog} WHERE {found} RETURNING *)
         INSERT INTO {catalog} SELECT * FROM row;"
    );
    let database = db.url().rsplit('/').next().unwrap().to_string();
    let dear = format!("ALTER DATABASE {database} SET seq_page_cost = 100000;");
    let ask = |settings: &str, sql: &str| {
        let out = Command::new("psql")
            .args(["-XqAt1", "-v", "ON_ERROR_STOP=1", &db.url(), "-c", sql])
            .env("PGOPTIONS", settings)
            .output()
            .unwrap();
        assert!(out.status.success(), "{sql}: {}", said(&out));
        said(&out).trim().to_string()
    };
    for sql in [&dear, &turn("false"), &rewrite, &turn("true")] {
        ask("-c allow_system_table_mods=on", sql);
    }
    let by_oid: String = ask("", &format!("SELECT '{name}'::regclass::oid"));
    let count = format!("SELECT count(*) FROM {catalog} WHERE {key} = {by_oid}");
    let no_index = "-c enable_indexscan=off -c enable_indexonlyscan=off -c enable_bitmapscan=off";
    assert_eq!(
        (ask("", &count).as_str(), ask(no_index, &count).as_str()),
        ("0", "1")
    );
}

/// The broken index is still in `pg_index`, and the index the catalog would
/// be asked through says it is not. The check then finished with nothing
/// found while every use of the table failed (landed review c0e730d2 of car
/// 8e1a5966).
#[tokio::test(flavor = "multi_thread")]
async fn an_index_its_own_catalog_index_lost_is_never_called_gone() {
    let db = fixture_database().await;
    db.pool
        .execute("CREATE INDEX lost ON held(n);")
        .await
        .unwrap();
    lose_entry(
        &db,
        "pg_index",
        "indexrelid",
        "pg_index_indexrelid_index",
        "lost",
    );

    let out = checker(&db.url(), &["--check"], "");
    let text = said(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("RED check:unfinished not-checked: ")
            && text.contains("index:public.lost (XX000: ")
            && text.contains("verdict: unfinished "),
        "{text}"
    );
}

/// The same of a table with no index of its own: it has no size, as if it
/// were gone, and every use of it fails (run 5e5e8043).
#[tokio::test(flavor = "multi_thread")]
async fn a_table_its_own_catalog_index_lost_is_never_called_gone() {
    let db = fixture_database().await;
    db.pool
        .execute("CREATE TABLE lost(n int4); INSERT INTO lost VALUES (1);")
        .await
        .unwrap();
    lose_entry(&db, "pg_class", "oid", "pg_class_oid_index", "lost");

    let (rc, text) = check_while(&db, "FROM pg_index", "true");
    assert_eq!(rc, Some(1), "{text}");
    assert!(
        text.contains(
            "RED check:unfinished not-checked: 1 known not checked; \
             table:public.lost (it has no size) still in the catalog after 3 turns\n"
        ) && text.contains(" not_checked=1 gone=0\n"),
        "{text}"
    );
}

const TOKEN: &str = "a-fixture-machine-token";

/// The recorded checks a tick reads, how many requests to answer 503 first,
/// as a jobs API that a deploy is replacing does, and how long each other
/// answer takes.
#[derive(Default)]
struct Recorded {
    packets: Vec<Value>,
    refusals: usize,
    slow: Duration,
}
type Records = Arc<Mutex<Recorded>>;

/// Refuses during the roll, and refuses a caller with no name: the jobs API
/// answers one an empty list, which here would read as "never checked".
async fn admit(
    records: &Records,
    user: &boss_policy_client::User,
) -> Result<Vec<Value>, StatusCode> {
    let (packets, slow) = {
        let mut held = records.lock().unwrap();
        if held.refusals > 0 {
            held.refusals -= 1;
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        (held.packets.clone(), held.slow)
    };
    if user.id != "automation:maintenance-timer" {
        return Err(StatusCode::FORBIDDEN);
    }
    tokio::time::sleep(slow).await;
    Ok(packets)
}

/// The jobs API's two reads behind its real machine gate, enforcing, and its
/// real reading of `x-boss-user`.
async fn jobs_api(records: Records) -> String {
    let list = |State(records): State<Records>, CurrentUser(user): CurrentUser| async move {
        let rows = admit(&records, &user).await?;
        Ok::<_, StatusCode>(Json(json!({"data": rows, "total": rows.len()})))
    };
    let one = |State(records): State<Records>,
               CurrentUser(user): CurrentUser,
               Named(id): Named<String>| async move {
        let rows = admit(&records, &user).await?;
        rows.into_iter()
            .find(|row| row["id"] == id.as_str())
            .map(Json)
            .ok_or(StatusCode::NOT_FOUND)
    };
    let slots = Slots::new(Some(TOKEN.into()), None, None);
    let gate = MachineGate::new("jobs", &[], Reading::new(Mode::Enforce, slots));
    let app = Router::new()
        .route("/api/jobs", get(list))
        .route("/api/jobs/{id}", get(one))
        .with_state(records);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    let app = gated(app, Arc::new(gate));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    at
}

/// The image's /usr/local/bin with every helper the tick calls being the
/// tree's own, except the chore, which writes down what it was given.
fn image_bin(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    boss_testing::create_dir(&bin);
    for name in ["boss-api-curl.sh", "lib"] {
        std::os::unix::fs::symlink(repo_root().join("infra").join(name), bin.join(name)).unwrap();
    }
    write_exec(
        &bin.join("boss-chore.sh"),
        "#!/bin/bash\necho \"chore: $1 $3\"\nshift 3\n\"$@\"\nexit $?\n",
    );
    bin
}

struct Tick {
    root: PathBuf,
    api: String,
    database: String,
}

impl Tick {
    /// A tick that asks one time: its wait is as long as its window.
    fn once(&self, token: &str, minute: &str) -> (i32, String) {
        self.run(token, minute, "60", &[("BOSS_DUE_PAUSE_S", "60")])
    }

    fn run(&self, token: &str, minute: &str, window: &str, env: &[(&str, &str)]) -> (i32, String) {
        let slot = self.root.join("token");
        boss_testing::create_dir(&slot);
        write_file(&slot.join("current"), &format!("{token}\n"));
        let mut cmd = Command::new("bash");
        without_proxy(&mut cmd)
            .arg(repo_root().join("infra/postgres/database-integrity.sh"))
            .env("BOSS_CHORE_BIN", self.root.join("bin"))
            .env("BOSS_JOBS_URL", &self.api)
            .env("BOSS_MACHINE_TOKEN_DIR", &slot)
            .env("DATABASE_URL", &self.database)
            .env("BOSS_DUE_MINUTE", minute)
            .env("BOSS_DUE_WINDOW_S", window)
            .env("BOSS_DUE_PAUSE_S", "0")
            .envs(env.iter().copied());
        let out = cmd.output().unwrap();
        let text = said(&out);
        assert!(!text.contains(TOKEN), "the token was printed");
        (out.status.code().unwrap(), text)
    }
}

/// A database that has recorded every schema file, so no tick waits for one.
async fn migrated_database() -> TestDb {
    let db = TestDb::new().await;
    db.pool
        .execute("CREATE TABLE IF NOT EXISTS schema_migrations(id text PRIMARY KEY, checksum text)")
        .await
        .unwrap();
    // not a tree-wide pin: it records every schema file there is as applied, so
    // no file added or removed can change its verdict.
    for entry in std::fs::read_dir(repo_root().join("infra/postgres/schema")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        sqlx::query(
            "INSERT INTO schema_migrations(id, checksum) VALUES ($1, 'x') ON CONFLICT DO NOTHING",
        )
        .bind(name)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    db
}

/// A tick reads the record as the server demands it be read: the token in its
/// header and the caller as JSON. Every tick of the first day lacked both and
/// said "not yet" (backlog 8eb77136, 2026-12-27); the tests ran only the
/// Python half, on packets handed to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_reads_the_record_and_one_that_cannot_says_so() {
    let db = migrated_database().await;
    let (start, closed): (String, String) = sqlx::query_as(
        "SELECT to_char(pg_postmaster_start_time() AT TIME ZONE 'UTC', \
         'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
         to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"+00:00\"')",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let packet = |id: &str, output: String| {
        json!({
            "id": id,
            "metadata": {"closed_at": closed},
            "steps": [{"spec_slug": "run", "metadata": {"output": output}}],
        })
    };

    let records = Records::default();
    let root = scratch_dir("database-integrity-tick");
    image_bin(&root);
    let tick = Tick {
        api: jobs_api(records.clone()).await,
        database: db.url(),
        root,
    };

    let (rc, text) = tick.once(TOKEN, "00");
    assert_eq!(rc, 75, "nothing recorded, so a check is owed: {text}");
    assert!(text.ends_with("rows=yes\n"), "{text}");

    // Two packets: the newer says a tick could not tell, which is no check.
    records.lock().unwrap().packets = vec![
        packet("unread", "RED check:unread not-checked: x\n".into()),
        packet(
            "done",
            format!("verdict: finished start={start} rows=yes x\n"),
        ),
    ];
    let (rc, text) = tick.once(TOKEN, "00");
    assert_eq!(rc, 0, "{text}");
    assert!(text.contains(&format!("the database started {start} is checked")));

    // A deploy replaces the jobs API at the top of the hour: asked again,
    // it answers, and nobody is told.
    records.lock().unwrap().refusals = 3;
    let (rc, text) = tick.run(TOKEN, "00", "60", &[]);
    assert_eq!(rc, 0, "{text}");
    assert!(
        text.contains("HTTP 503 (curl exit 0); asking again"),
        "{text}"
    );
    assert!(!text.contains("chore: "), "{text}");

    // Refused for as long as the tick asks: a failed Job naming the answer,
    // and at the top of the hour the RED line that files an item.
    for (minute, recorded) in [("35", 0), ("05", 0), ("00", 1), ("04", 1)] {
        let (rc, text) = tick.once("another-token", minute);
        assert_eq!(rc, 1, "{minute}: {text}");
        assert!(text.contains("HTTP 401 (curl exit 0)"), "{minute}: {text}");
        let told = text
            .matches("chore: maintenance-database-integrity --\nRED check:unread not-checked: ")
            .count();
        assert_eq!(told, recorded, "{minute}: {text}");
    }

    // The database unread is the same failure as the record unread.
    let blind = Tick {
        database: format!("{}_absent", db.url()),
        ..tick
    };
    let (rc, text) = blind.once(TOKEN, "00");
    assert_eq!(rc, 1, "{text}");
    assert!(
        text.contains("\nRED check:unread ") && text.contains("a read failed: "),
        "{text}"
    );
}

/// Ten ordinary records of no finished check, so one is owed, each answer
/// slow and sound: the list and the ten take 16.5 seconds. Every window a
/// tick is cut off in is well under that, and leaves a machine that is five
/// seconds slow the time to get as far as its test says.
const SLOW: Duration = Duration::from_millis(1500);
const ALL_ELEVEN: Duration = Duration::from_millis(16_500);

async fn slow_records(dir: &str, refusals: usize) -> (TestDb, Tick) {
    let db = migrated_database().await;
    let records = Records::default();
    {
        let mut held = records.lock().unwrap();
        held.packets = (1..=10)
            .map(|n| json!({"id": format!("record-{n}"), "metadata": {}, "steps": []}))
            .collect();
        held.refusals = refusals;
        held.slow = SLOW;
    }
    let root = scratch_dir(dir);
    image_bin(&root);
    let tick = Tick {
        api: jobs_api(records).await,
        database: db.url(),
        root,
    };
    (db, tick)
}

fn timed(tick: &Tick, minute: &str, window: &str, env: &[(&str, &str)]) -> (i32, String, Duration) {
    let began = Instant::now();
    let (rc, text) = tick.run(TOKEN, minute, window, env);
    (rc, text, began.elapsed())
}

/// Everything a tick asks shares one window (review 8ae11cc2, whose case this
/// is). It was looked at only between whole attempts, and each read had a
/// time limit of its own, so slow answers after a refusal ran on past it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_refused_and_then_answered_slowly_ends_inside_its_window() {
    let (_db, tick) = slow_records("database-integrity-refused-slow", 1).await;
    let (rc, text, took) = timed(&tick, "35", "11", &[]);
    assert_eq!(rc, 1, "{took:?}: {text}");
    assert!(took < ALL_ELEVEN, "{took:?}: {text}");
    assert!(
        text.contains("HTTP 503 (curl exit 0); asking again"),
        "{text}"
    );
    // What the last attempt met does not hide what the first was told.
    let end = text.lines().find(|l| l.contains("(before that: ")).unwrap();
    assert!(end.contains("GET /api/jobs"), "{text}");
    assert!(end.contains("answered HTTP 503 (curl exit 0))"), "{text}");
    assert!(!text.contains("chore: "), "{text}");
}

/// The time runs out among the reads: at the top of the hour that is still
/// recorded, naming the read it ended in. That read was cut off, or was not
/// begun because the time was over: a busy machine decides which, and which
/// read it is (train 39bf356a was cancelled over the second). In a window
/// that holds the same answers the tick is as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_whose_time_ends_among_the_records_still_says_so() {
    let (_db, tick) = slow_records("database-integrity-slow", 0).await;
    let (rc, text, took) = timed(&tick, "00", "6", &[]);
    assert_eq!(rc, 1, "{took:?}: {text}");
    assert!(took < ALL_ELEVEN, "{took:?}: {text}");
    let red = text.lines().find(|l| l.starts_with("RED check:unread "));
    let red = red.unwrap_or_else(|| panic!("nothing recorded: {text}"));
    let ended = red.contains("(curl exit 28)") || red.contains(" was not sent: the 6s ");
    assert!(red.contains("GET /api/jobs") && ended, "{red}");

    // No time at all: the first read is not begun, and that is recorded too.
    let (rc, text, took) = timed(&tick, "00", "0", &[]);
    assert_eq!(rc, 1, "{took:?}: {text}");
    let red = text.lines().find(|l| l.starts_with("RED check:unread "));
    let red = red.unwrap_or_else(|| panic!("nothing recorded: {text}"));
    let unsent = "limit=12 was not sent: the 0s to ask in were over";
    assert!(red.contains(unsent), "{red}");

    let (rc, text, took) = timed(&tick, "00", "60", &[]);
    assert_eq!(rc, 75, "{took:?}: {text}");
    assert!(took >= ALL_ELEVEN, "{took:?}: {text}");
    assert!(text.ends_with("rows=yes\n"), "{text}");
    assert!(!text.contains("chore: "), "{text}");
}

/// A database that takes the connection and never answers is held to the same
/// window, and the record of it to the time kept back for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_waits_for_no_database_and_no_record_past_its_time() {
    let root = scratch_dir("database-integrity-mute");
    image_bin(&root);
    let mute = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tick = Tick {
        api: jobs_api(Records::default()).await,
        database: format!("postgres://nobody@{}/none", mute.local_addr().unwrap()),
        root,
    };
    let (rc, text, took) = timed(&tick, "00", "9", &[]);
    assert_eq!(rc, 1, "{took:?}: {text}");
    assert!(took < ALL_ELEVEN, "{took:?}: {text}");
    assert!(
        text.contains("\nRED check:unread ") && text.contains("the database did not answer before"),
        "{text}"
    );

    let chore = tick.root.join("bin/boss-chore.sh");
    std::fs::remove_file(&chore).unwrap();
    write_exec(&chore, "#!/bin/bash\necho 'chore: hangs'\nsleep 60\n");
    let (rc, text, took) = timed(&tick, "00", "2", &[("BOSS_DUE_RECORD_S", "1")]);
    assert_eq!(rc, 1, "{took:?}: {text}");
    assert!(took < ALL_ELEVEN, "{took:?}: {text}");
    assert!(
        text.contains("chore: hangs") && text.contains("was not finished in 1s"),
        "{text}"
    );
}

/// A tick that runs no check ends before the next one is due, computed from
/// the numbers the script and the CronJob themselves hold. An owed check is
/// longer on purpose; it is held by the Job's own limit instead.
#[test]
fn a_tick_that_runs_no_check_ends_before_the_next() {
    let read = |file: &str| std::fs::read_to_string(repo_root().join(file)).unwrap();
    let script = read("infra/postgres/database-integrity.sh");
    let manifest = read("infra/cluster/manifests/boss-database-integrity.yaml");
    let after = |text: &str, before: &str| -> u64 {
        let found: Vec<&str> = text.split(before).skip(1).collect();
        let [one] = found[..] else {
            panic!("{before:?} is written {} times, not once", found.len());
        };
        let digits: String = one.chars().take_while(char::is_ascii_digit).collect();
        digits
            .parse()
            .unwrap_or_else(|_| panic!("no number after {before:?}"))
    };
    let window = after(&script, "\nwindow=${BOSS_DUE_WINDOW_S:-");
    let record = after(&script, "\nrecord=${BOSS_DUE_RECORD_S:-");
    assert!(
        !manifest.contains("BOSS_DUE_"),
        "the manifest overrides the script's numbers, so this must read them there"
    );
    // Each `timeout -k 1` may take a second more to end what it stops: the
    // database's read, and the record.
    let grace = script.matches("timeout -k 1 ").count() as u64;
    assert_eq!(grace, 2);
    let cadence = 60 * after(&manifest, "\n  schedule: \"*/");
    let pod_start = 15;
    let worst = window + record + grace;
    assert!(
        worst + pod_start <= cadence,
        "a tick may take {worst}s and its pod {pod_start}s, over the {cadence}s to the next"
    );
    // The record's requests: open's read and create, then the step's read,
    // merge and status.
    let each = after(&script, "BOSS_WRAP_MAX_TIME=");
    assert_eq!(each, after(&script, "BOSS_STEP_MAX_TIME="));
    assert!(5 * each <= record, "five requests of {each}s in {record}s");

    // An owed check: asking, 278s to open its packet at three attempts, the
    // check, ten seconds to end it, and three requests of 30s to record it.
    let check = after(&manifest, "BOSS_ACT_BOUND_S, value: \"");
    let whole = window + 278 + check + 10 + 90;
    let limit = after(&manifest, "activeDeadlineSeconds: ");
    assert!(whole <= limit, "{whole}s of an owed check in {limit}s");
}

/// The tick signs as the chore it runs signs.
#[test]
fn a_tick_signs_as_the_maintenance_wrap_does() {
    let signed = |file: &str| {
        let text = std::fs::read_to_string(repo_root().join(file)).unwrap();
        let line = text.lines().find(|l| l.starts_with("BOSS_USER='{"));
        line.unwrap_or_else(|| panic!("{file} signs nobody"))
            .to_string()
    };
    assert_eq!(
        signed("infra/postgres/database-integrity.sh"),
        signed("infra/boss-maintenance-wrap.sh")
    );
}
