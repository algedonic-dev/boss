//! The repair of ONE damaged index under a signed plan (backlog 8eb77136,
//! design 61132475, car 2): `infra/postgres/index-rebuild.py` against a real
//! Postgres, in a database of each test's own.
//!
//! DAMAGE HERE IS A ROW THE INDEX LACKS, made as a page lost on disk makes
//! it: the row is written while the index takes no entries. Two of the four
//! damaged indexes of 2026-12-27 were this kind, and the structure check
//! calls such an index sound.

use boss_testing::{TestDb, feed_stdin, repo_root, scratch_dir, write_file};
use serde_json::json;
use sqlx::Executor;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BACKUP: &str = "11111111-0000-4000-8000-000000000001";

struct Bench {
    db: TestDb,
    /// The schema files this build carries: none, unless a test adds one.
    schema: PathBuf,
    started: i64,
    free: String,
    backup: &'static str,
    old: &'static str,
    /// The largest table it looks through for two rows with one key.
    look: &'static str,
}

/// What one run answered: its exit, stdout and stderr.
struct Said {
    code: i32,
    out: String,
    err: String,
}

impl From<Output> for Said {
    fn from(o: Output) -> Self {
        Said {
            code: o.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&o.stdout).into_owned(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

impl Bench {
    async fn new(case: &str) -> Self {
        let db = TestDb::new().await;
        db.pool
            .execute(
                "CREATE TABLE schema_migrations(id text PRIMARY KEY);
                 CREATE TABLE t(n int4 NOT NULL, long text);
                 CREATE UNIQUE INDEX t_n ON t(n);
                 INSERT INTO t SELECT n FROM generate_series(1, 1000) n;",
            )
            .await
            .unwrap();
        let started =
            sqlx::query_scalar("SELECT extract(epoch FROM pg_postmaster_start_time())::bigint")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let schema = scratch_dir(&format!("a-damaged-index-{case}")).join("schema");
        std::fs::create_dir_all(&schema).unwrap();
        Bench {
            db,
            schema,
            started,
            free: "100000000000".into(),
            backup: BACKUP,
            old: "60",
            look: "2000000000",
        }
    }

    fn start(&self, args: &[&str]) -> Child {
        let mut child = Command::new("python3")
            .arg("-B")
            .arg(repo_root().join("infra/postgres/index-rebuild.py"))
            .args(args)
            .args(["--free-bytes", &self.free, "--seconds", "400"])
            .args(["--server-start", &self.started.to_string()])
            .args(["--old-seconds", self.old, "--look-bytes", self.look])
            .arg("--schema")
            .arg(&self.schema)
            .env("DATABASE_URL", self.db.url())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("python3 runs");
        let packets = json!({"data": [
            {"id": "of-a-failed-night", "metadata": {
                "outcome": "aborted", "closed_at": "2026-12-28T11:00:00.5+00:00"}},
            {"id": self.backup, "metadata": {
                "outcome": "completed", "closed_at": "2026-12-27T19:56:54.569360642+00:00"}},
        ]});
        feed_stdin(&mut child, packets.to_string().as_bytes());
        child
    }

    fn ask(&self, args: &[&str]) -> Said {
        self.start(args).wait_with_output().unwrap().into()
    }

    /// The plan, and the hash it names itself by.
    fn plan(&self, index: &str) -> (String, String) {
        let said = self.ask(&["--plan", index]);
        assert_eq!(said.code, 0, "{}{}", said.out, said.err);
        let hash = said
            .err
            .lines()
            .find_map(|l| l.strip_prefix("plan-sha256: "));
        (said.out, hash.expect("the plan names its hash").to_string())
    }

    /// A plan that is refused, for the reason `words` gives.
    fn refused(&self, index: &str, words: &str) {
        let said = self.ask(&["--plan", index]);
        assert_eq!(said.code, 78, "{index}: {}{}", said.out, said.err);
        assert!(said.err.contains(words), "{index}: {}", said.err);
        assert_eq!(said.out, "", "a refusal renders no plan");
        assert!(!said.err.contains("plan-sha256"), "{}", said.err);
    }

    /// Each statement in a session of its own: one that has read a table's
    /// list of indexes keeps it.
    fn sql(&self, statements: &[&str]) -> String {
        let mut last = String::new();
        for sql in statements {
            let out = Command::new("psql")
                .args(["-XqAt", "-v", "ON_ERROR_STOP=1", &self.db.url(), "-c", sql])
                .output()
                .unwrap();
            let said = Said::from(out);
            assert_eq!(said.code, 0, "{sql}: {}", said.err);
            last = said.out.trim().to_string();
        }
        last
    }

    /// Run `write` while `index` takes no entries.
    fn lose(&self, index: &str, write: &str) {
        let live = |on: &str| {
            format!("UPDATE pg_index SET indislive = {on} WHERE indexrelid = '{index}'::regclass")
        };
        self.sql(&[&live("false"), write, &live("true")]);
    }

    fn oid(&self, name: &str) -> String {
        self.sql(&[&format!("SELECT '{name}'::regclass::oid")])
    }

    /// Wait until the rebuild's own session waits for a lock.
    fn until_it_waits(&self) {
        let ends = Instant::now() + Duration::from_secs(60);
        while self.sql(&["SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'
                           AND application_name LIKE 'index-rebuild-%' AND datname = current_database()"])
            != "1"
        {
            assert!(Instant::now() < ends, "the rebuild never waited");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn its_sessions(&self) -> String {
        self.sql(&[
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
                     AND application_name LIKE 'index-rebuild-%'",
        ])
    }
}

fn read_back(said: &Said) -> bool {
    said.out
        .lines()
        .any(|l| l.starts_with("read-back passed: "))
}

/// The whole road: the row the index lacks is found, planned, and in the index
/// afterwards, once. The index has a name SQL reserves, so a name that reached
/// the statement unquoted would fail here.
#[tokio::test(flavor = "multi_thread")]
async fn an_index_that_lacks_a_row_is_planned_rebuilt_once_and_read_back() {
    let mut bench = Bench::new("road").await;
    bench.sql(&["CREATE INDEX \"order\" ON t(n)"]);
    bench.lose("\"order\"", "INSERT INTO t VALUES (5000)");
    let was = bench.oid("\"order\"");
    // What a query through it would miss, and the structure check does not see.
    let through = "SET enable_seqscan = off; SET enable_bitmapscan = off;
                   SELECT count(*) FROM t WHERE n = 5000 AND n < 6000";
    bench.sql(&[
        "SELECT bt_index_check('\"order\"'::regclass, false)",
        "DROP INDEX t_n",
    ]);
    assert_eq!(bench.sql(&[through]), "0", "the row is lost to its index");

    let (plan, hash) = bench.plan("public.order");
    for line in [
        "plan: rebuild-a-damaged-index".to_string(),
        format!("index: public.\"order\" (not unique; object {was}, file {was})"),
        "definition: CREATE INDEX \"order\" ON public.t USING btree (n)".to_string(),
    ] {
        assert!(
            plan.lines().any(|l| l == line),
            "{line:?} is not in\n{plan}"
        );
    }
    assert!(
        plan.contains("lacks matching index tuple within index \"order\""),
        "{plan}"
    );
    assert!(
        plan.contains("REINDEX INDEX CONCURRENTLY public.\"order\", ONCE"),
        "{plan}"
    );
    // A backup that finishes before the signature does not ask for another.
    assert!(!plan.contains("backup finished") && !plan.contains(BACKUP));
    bench.backup = "22222222-0000-4000-8000-000000000002";
    assert_eq!(bench.plan("public.order"), (plan.clone(), hash.clone()));
    assert_eq!(bench.oid("\"order\""), was, "a plan changes nothing");
    assert!(
        plan.contains("may need 3 times the size of the index, with "),
        "{plan}"
    );
    // Nor does a table that grows, which the live ones do while a plan waits:
    // David's signature of 2026-12-31 was refused for 10 MB of it.
    bench.sql(&["INSERT INTO t SELECT generate_series(10000, 90000)"]);
    let grown = bench.ask(&["--plan", "public.order"]);
    assert_eq!((grown.code, grown.out.as_str()), (0, plan.as_str()));
    let sizes = grown
        .err
        .lines()
        .find(|l| l.contains(": now: the index is "));
    let sizes = sizes.expect("the sizes are said beside the plan");
    assert_eq!(sizes.matches("about ").count(), 4, "{sizes}");

    let said = bench.ask(&["public.order", &hash]);
    assert_eq!(said.code, 0, "{}{}", said.out, said.err);
    assert!(
        said.out.starts_with(&plan),
        "the signed plan is on the record first"
    );
    assert!(
        said.out.ends_with("\nread-back passed: public.order\n"),
        "{}",
        said.out
    );
    let is = bench.oid("\"order\"");
    assert_ne!(is, was, "it is a new index");
    assert_eq!(bench.sql(&[through]), "1", "and the row is in it");

    // One signature, one rebuild.
    let again = bench.ask(&["public.order", &hash]);
    assert_eq!(again.code, 78, "{}{}", again.out, again.err);
    assert!(again.err.contains("passes the check") && !read_back(&again));
    assert_eq!(bench.oid("\"order\""), is);
}

/// Every index the button may not touch, and none of them touched.
#[tokio::test(flavor = "multi_thread")]
async fn what_may_not_be_rebuilt_is_refused() {
    let mut bench = Bench::new("refusals").await;
    bench.refused(
        "public.t_n",
        "passes the check, and every row of public.t is in it",
    );
    let catalog_toast = bench.sql(&[
        "SELECT i.relname FROM pg_class t JOIN pg_index x ON x.indrelid = t.reltoastrelid
                              JOIN pg_class i ON i.oid = x.indexrelid WHERE t.oid = 'pg_proc'::regclass",
    ]);
    assert!(!catalog_toast.is_empty());
    bench.refused(
        "pg_catalog.pg_class_oid_index",
        "belongs to Postgres itself",
    );
    bench.refused(
        &format!("pg_toast.{catalog_toast}"),
        "belongs to Postgres itself",
    );
    bench.refused(
        "public.nothing",
        "this database has no index public.nothing",
    );
    // A table is not an index, whatever it is called.
    bench.refused("public.t", "this database has no index public.t");
    for odd in [
        "t_n",
        "public.t_n; DROP TABLE t",
        "public.t_n'",
        "public.\"t_n\"",
        "PUBLIC.t_n",
    ] {
        bench.refused(odd, "the index must be given as schema.name");
    }

    bench.sql(&[
        "CREATE INDEX by_brin ON t USING brin (n); CREATE UNLOGGED TABLE u(n int4); CREATE INDEX u_n ON u(n);
         CREATE TABLE split(n int4) PARTITION BY RANGE (n); CREATE INDEX split_n ON split(n);
         CREATE INDEX t_n_ccnew ON t(n);",
        "UPDATE pg_index SET indisvalid = false WHERE indexrelid = 't_n_ccnew'::regclass",
    ]);
    for other in ["by_brin", "u_n", "split_n"] {
        bench.refused(
            &format!("public.{other}"),
            "is not an ordinary B-tree index",
        );
    }
    bench.refused("public.t_n_ccnew", "it is to be removed, not rebuilt");

    // From here on the index is damaged, so only the refusal under test stands
    // between it and a plan.
    bench.lose("t_n", "INSERT INTO t VALUES (5000)");
    let was = bench.oid("t_n");
    let (_, hash) = bench.plan("public.t_n");

    bench.free = "5000000000".into();
    bench.refused("public.t_n", "not enough free disk");
    bench.free = "100000000000".into();
    // The disk of some other server.
    bench.started -= 3600;
    let other = bench.ask(&["--plan", "public.t_n"]);
    assert_eq!((other.code, other.out.as_str()), (1, ""), "{}", other.err);
    assert!(
        other
            .err
            .contains("CANNOT ANSWER: the disk that was measured"),
        "{}",
        other.err
    );
    bench.started += 3600;

    // Anything signed that changed since.
    bench.sql(&["ALTER INDEX t_n SET (fillfactor = 80)"]);
    let moved = bench.ask(&["public.t_n", &hash]);
    assert_eq!(moved.code, 78, "{}{}", moved.out, moved.err);
    assert!(
        moved
            .err
            .contains("something it names changed. Nothing was rebuilt"),
        "{}",
        moved.err
    );
    bench.sql(&["ALTER INDEX t_n RESET (fillfactor)"]);
    let forged = bench.ask(&["public.t_n", &"0".repeat(64)]);
    assert_eq!(forged.code, 78, "{}{}", forged.out, forged.err);

    // A rebuild would copy a damaged table: here, rows older than the oldest
    // its catalog row allows.
    bench
        .sql(&["UPDATE pg_class SET relfrozenxid = pg_current_xact_id()::xid WHERE relname = 't'"]);
    bench.refused(
        "public.t_n",
        "the table underneath is damaged, and a rebuild would copy that",
    );
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(
        said.code, 78,
        "a signature does not outlive it: {}{}",
        said.out, said.err
    );
    assert_eq!(bench.oid("t_n"), was, "none of it touched the index");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_toast_index_is_rebuilt_under_the_plan_naming_its_owner() {
    let bench = Bench::new("toast-index").await;
    let index = bench.sql(&[
        "SELECT 'pg_toast.' || i.relname FROM pg_class t JOIN pg_index x ON x.indrelid = t.reltoastrelid
         JOIN pg_class i ON i.oid = x.indexrelid WHERE t.oid = 'public.t'::regclass",
    ]);
    assert!(index.starts_with("pg_toast."));
    let toast_table =
        bench.sql(&["SELECT reltoastrelid FROM pg_class WHERE oid = 'public.t'::regclass"]);
    bench.sql(&["UPDATE pg_class SET reltoastrelid = 0 WHERE oid = 'public.t'::regclass"]);
    bench.refused(&index, "has no eligible owner table");
    bench.sql(&[&format!(
        "UPDATE pg_class SET reltoastrelid = {toast_table} WHERE oid = 'public.t'::regclass"
    )]);
    bench.refused(&index, "passes the check");
    let old = bench.oid(&index);
    bench.sql(&[&format!(
        "UPDATE pg_index SET indisvalid = false WHERE indexrelid = {old}"
    )]);
    bench.refused(&index, "is an unusable TOAST index");
    bench.sql(&[&format!(
        "UPDATE pg_index SET indisvalid = true WHERE indexrelid = {old}"
    )]);
    // In this scratch database an index still marked valid can be skipped on
    // insert when it is not ready. The next check finds the unindexed chunks.
    bench.sql(&[
        "ALTER TABLE public.t ALTER COLUMN long SET STORAGE EXTERNAL",
        &format!("UPDATE pg_index SET indisready = false WHERE indexrelid = {old}"),
        "INSERT INTO public.t VALUES (1001, repeat('toast value', 1000))",
        &format!("UPDATE pg_index SET indisready = true WHERE indexrelid = {old}"),
    ]);
    let (plan, hash) = bench.plan(&index);
    let owner = format!("TOAST owner: public.t (object {})", bench.oid("public.t"));
    assert!(
        plan.lines().any(|l| l == owner),
        "{owner:?} is not in\n{plan}"
    );
    assert!(
        plan.lines()
            .any(|l| l == "The table underneath passes its check."),
        "the table underneath IS the long values: {plan}"
    );
    assert!(
        plan.contains(&format!("REINDEX INDEX CONCURRENTLY {index}")),
        "{plan}"
    );
    assert_eq!(bench.oid(&index), old);

    // A rebuild stopped while it waits for a writer leaves its copy behind.
    let mut writer = bench.db.pool.begin().await.unwrap();
    writer
        .execute("INSERT INTO public.t VALUES (1002, repeat('toast value', 1000))")
        .await
        .unwrap();
    let child = bench.start(&[&index, &hash]);
    bench.until_it_waits();
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let said = Said::from(child.wait_with_output().unwrap());
    writer.rollback().await.unwrap();
    let copy = format!("{index}_ccnew");
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(
        said.err.contains(&format!("to be removed: {copy}")),
        "{}",
        said.err
    );
    assert_eq!(bench.oid(&index), old);
    bench.refused(&copy, "it is to be removed, not rebuilt");

    // The next plan names it, and what is signed removes it first.
    let left = bench.oid(&copy);
    let (plan, hash) = bench.plan(&index);
    assert!(
        plan.contains(&format!("DROP INDEX {copy} (object {left}), first")),
        "{plan}"
    );
    // The removal holds the owner's lock: a session that uses only the owner
    // keeps it out, and then nothing goes and nothing is rebuilt.
    let mut user = bench.db.pool.begin().await.unwrap();
    user.execute("LOCK TABLE public.t IN ROW EXCLUSIVE MODE")
        .await
        .unwrap();
    let said = bench.ask(&[&index, &hash]);
    user.rollback().await.unwrap();
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(
        said.err.contains(&format!("{index} was not touched")),
        "{}",
        said.err
    );
    assert_eq!((bench.oid(&index), bench.oid(&copy)), (old.clone(), left));

    let result = bench.ask(&[&index, &hash]);
    assert_eq!(result.code, 0, "{}{}", result.out, result.err);
    assert!(result.out.contains(&format!("\nremoved: {copy}\n")) && read_back(&result));
    assert_ne!(bench.oid(&index), old);
    assert_eq!(
        bench.sql(&[&format!(
            "SELECT count(*) FROM pg_index WHERE indrelid = {toast_table}"
        )]),
        "1",
        "no copy is left"
    );
    assert_eq!(
        bench.sql(&["SELECT length(long) FROM public.t WHERE n = 1001"]),
        "11000"
    );
    bench.refused(&index, "passes the check");
}

/// The keys `migrate.sh` locks, read out of it (CLAUDE.md §9a).
fn migration_keys() -> Vec<String> {
    let text = std::fs::read_to_string(repo_root().join("infra/postgres/migrate.sh")).unwrap();
    text.split("MIG_LOCK_KEY=")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .filter(|key| !key.is_empty())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn it_does_not_start_beside_what_it_would_wait_for_or_hold_up() {
    let mut bench = Bench::new("busy").await;
    bench.lose("t_n", "INSERT INTO t VALUES (5000)");
    let (_, hash) = bench.plan("public.t_n");
    let was = bench.oid("t_n");

    let file = bench.schema.join("001-owed.sql");
    write_file(&file, "SELECT 1;\n");
    bench.refused("public.t_n", "schema file 001-owed.sql is not applied yet");
    std::fs::remove_file(&file).unwrap();

    let keys = migration_keys();
    assert_eq!(
        keys.len(),
        2,
        "the boot's lock and the post-start one: {keys:?}"
    );
    for key in keys {
        let mut migration = bench.db.pool.begin().await.unwrap();
        migration
            .execute(format!("SELECT pg_advisory_xact_lock({key})").as_str())
            .await
            .unwrap();
        bench.refused("public.t_n", "a schema change is running");
        migration.rollback().await.unwrap();
    }

    // The signed plan is still good, and the rebuild asks the same.
    let mut reader = bench.db.pool.begin().await.unwrap();
    reader
        .execute("SET application_name = 'nightly'; SELECT count(*) FROM t")
        .await
        .unwrap();
    let (_, same) = bench.plan("public.t_n");
    assert_eq!(same, hash, "a transaction seconds old does not count");
    bench.old = "0";
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 78, "{}{}", said.out, said.err);
    assert!(
        said.err.contains("nightly has a transaction open since"),
        "{}",
        said.err
    );
    reader.rollback().await.unwrap();
    assert_eq!(bench.oid("t_n"), was);
}

/// A damaged unique index can have let a second row in under one key. The plan
/// finds it without that index and asks for no signature; a table of another
/// kind of key is read by its own columns, its own condition and its NULLs.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_held_twice_is_named_before_anybody_signs() {
    let mut bench = Bench::new("double").await;
    bench.lose("t_n", "INSERT INTO t VALUES (7), (9)");
    let said = bench.ask(&["--plan", "public.t_n"]);
    assert_eq!((said.code, said.out.as_str()), (78, ""), "{}", said.err);
    for words in [
        "public.t holds 2 keys of public.t_n more than once",
        "(7) is held by the rows at (0,7) (",
        "(9) is held by the rows at (0,9) (",
        &format!("newest finished backup: 2026-12-27T19:56:54Z (packet {BACKUP})"),
    ] {
        assert!(said.err.contains(words), "{words}: {}", said.err);
    }
    bench.look = "1000";
    let (plan, _) = bench.plan("public.t_n");
    assert!(plan.contains("too large to look through"), "{plan}");
    bench.look = "2000000000";

    bench.sql(&[
        "CREATE TABLE u(a text, b int4)",
        "CREATE UNIQUE INDEX u_ab ON u(lower(a), b) WHERE b > 0",
        "INSERT INTO u VALUES ('x', 1), ('x', 0), ('X', 0), (NULL, 5), (NULL, 5)",
    ]);
    bench.lose("u_ab", "INSERT INTO u VALUES ('y', 1)");
    let (plan, _) = bench.plan("public.u_ab");
    assert!(
        plan.contains("no two rows of the table have one key"),
        "{plan}"
    );
    bench.lose("u_ab", "INSERT INTO u VALUES ('X', 1)");
    bench.refused("public.u_ab", "holds 1 keys of public.u_ab more than once");
    bench.refused("public.u_ab", "(x, 1) is held by the rows at (0,1) (0,7)");
}

/// Two events under one number of the outbox: what became of each is what a
/// repair has to know, and none of it is read through the damaged index.
#[tokio::test(flavor = "multi_thread")]
async fn two_events_under_one_outbox_number_are_each_accounted_for() {
    let bench = Bench::new("two-events").await;
    let event = |id: &str| {
        format!("('{id}'::uuid, '2026-12-18T22:00:00Z'::timestamptz, 'a-test', 'a.test')")
    };
    let (first, second) = (
        "aaaaaaaa-0000-4000-8000-000000000001",
        "bbbbbbbb-0000-4000-8000-000000000002",
    );
    let write = |id: &str, sent: &str| {
        format!(
            "INSERT INTO event_outbox(id, delivered_at, event_id, timestamp, source, kind)
             SELECT 41, {sent}, e.* FROM (VALUES {}) e",
            event(id)
        )
    };
    bench.sql(&[
        &format!(
            "INSERT INTO audit_log(event_id, timestamp, source, kind) VALUES {}",
            event(first)
        ),
        &write(first, "now() - interval '10 days'"),
        "SELECT setval('event_outbox_id_seq', 40)",
    ]);
    bench.lose("event_outbox_pkey", &write(second, "NULL"));
    let said = bench.ask(&["--plan", "public.event_outbox_pkey"]);
    assert_eq!((said.code, said.out.as_str()), (78, ""), "{}", said.err);
    let line = |id: &str| {
        let found = said.err.lines().find(|l| l.contains(id));
        found.unwrap_or_else(|| panic!("no line for {id}: {}", said.err))
    };
    assert!(line(first).starts_with("  41 at (0,"), "{}", said.err);
    assert!(line(first).ends_with("the same event is in the audit log"));
    assert!(!line(first).contains("delivered: never"));
    assert!(line(second).ends_with("delivered: never, NOT in the audit log as it stands here"));
    for words in [
        "the highest number in the table is 41, and the last one given out is 40",
        "1 delivered rows are past the week they are kept, numbers 41 to 41",
    ] {
        assert!(said.err.contains(words), "{words}: {}", said.err);
    }
}

/// Where the table is too large to look through, such an index still cannot
/// be made again: the old one stays, and what is left is named.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_with_two_rows_of_one_key_keeps_its_old_index() {
    let mut bench = Bench::new("twice").await;
    bench.look = "1000";
    bench.lose("t_n", "INSERT INTO t VALUES (7)");
    let was = bench.oid("t_n");
    let (plan, hash) = bench.plan("public.t_n");
    assert!(
        plan.contains("the rebuild fails and the damaged index stays"),
        "{plan}"
    );

    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(!read_back(&said));
    for words in [
        "FAILED, not proven: the table holds two rows with the same key",
        "the old index is still in place; unfinished copy left behind, to be removed: public.t_n_ccnew",
    ] {
        assert!(said.err.contains(words), "{words}: {}", said.err);
    }
    assert_eq!(bench.oid("t_n"), was);
    let usable = "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = ";
    assert_eq!(bench.sql(&[&format!("{usable}'t_n'::regclass")]), "t");
    assert_eq!(bench.sql(&[&format!("{usable}'t_n_ccnew'::regclass")]), "f");
    // Once a person has said which row goes, the same road clears up after
    // itself: the next plan names the copy, and one signature removes it and
    // rebuilds. A copy of another index is not this one's to remove.
    bench.sql(&[
        "DELETE FROM t WHERE ctid = (SELECT max(ctid) FROM t WHERE n = 7)",
        "CREATE INDEX t_long_ccnew ON t(long)",
        "UPDATE pg_index SET indisvalid = false WHERE indexrelid = 't_long_ccnew'::regclass",
    ]);
    bench.lose("t_n", "INSERT INTO t VALUES (6000)");
    let copy = bench.oid("t_n_ccnew");
    let (plan, hash) = bench.plan("public.t_n");
    let line = format!("DROP INDEX public.t_n_ccnew (object {copy}), first");
    assert!(
        plan.contains(&line) && !plan.contains("t_long_ccnew"),
        "{plan}"
    );
    // The copy's name becomes another index's at the last moment, inside the
    // removal itself: the signed object is not the one that would go, so
    // nothing goes and nothing is rebuilt.
    let other = bench.oid("t_long_ccnew");
    bench.sql(&[
        "CREATE FUNCTION swap() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN
           ALTER INDEX t_n_ccnew RENAME TO aside; ALTER INDEX t_long_ccnew RENAME TO t_n_ccnew; END $$",
        "CREATE EVENT TRIGGER swap ON ddl_command_start WHEN TAG IN ('DROP INDEX') EXECUTE FUNCTION swap()",
    ]);
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(
        said.err.contains("that name is another index now"),
        "{}",
        said.err
    );
    assert!(
        said.err.contains("public.t_n was not touched"),
        "{}",
        said.err
    );
    assert_eq!(
        (bench.oid("t_n_ccnew"), bench.oid("t_long_ccnew")),
        (copy, other)
    );
    bench.sql(&["DROP EVENT TRIGGER swap"]);
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 0, "{}{}", said.out, said.err);
    assert!(said.out.contains("\nremoved: public.t_n_ccnew\n") && read_back(&said));
    let left = "SELECT string_agg(indexrelid::regclass::text, ' ') FROM pg_index
                 WHERE indrelid = 't'::regclass AND NOT indisvalid";
    assert_eq!(bench.sql(&[left]), "t_long_ccnew");
    // A table may be named with the very text that ends the removal's block,
    // and with the next one it would try.
    let odd = r#""t $remove$ and $remove_$""#;
    bench.sql(&[
        &format!("ALTER TABLE t RENAME TO {odd}"),
        &format!("CREATE INDEX t_n_ccnew ON {odd}(n)"),
        "UPDATE pg_index SET indisvalid = false WHERE indexrelid = 't_n_ccnew'::regclass",
    ]);
    bench.lose("t_n", &format!("INSERT INTO {odd} VALUES (6500)"));
    let (plan, hash) = bench.plan("public.t_n");
    assert!(plan.contains(&format!("table: public.{odd}")), "{plan}");
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 0, "{}{}", said.out, said.err);
    assert!(said.out.contains("\nremoved: public.t_n_ccnew\n") && read_back(&said));
    bench.sql(&[&format!("ALTER TABLE {odd} RENAME TO t")]);
    // The index still keeps out what it knows of.
    let twice = Command::new("psql")
        .args(["-Xq", &bench.db.url(), "-c", "INSERT INTO t VALUES (8)"])
        .output()
        .unwrap();
    assert!(!twice.status.success());
}

/// While it waits, writers go on. The moment a schema change waits for its
/// lock, and every writer behind that, the rebuild ends itself.
#[tokio::test(flavor = "multi_thread")]
async fn it_gives_way_to_whoever_waits_for_it() {
    let bench = Bench::new("yields").await;
    bench.lose("t_n", "INSERT INTO t VALUES (5000)");
    let was = bench.oid("t_n");
    let (_, hash) = bench.plan("public.t_n");
    // A writer whose transaction is still open is what it waits for.
    let mut writer = bench.db.pool.begin().await.unwrap();
    writer.execute("INSERT INTO t VALUES (6000)").await.unwrap();
    let mut child = bench.start(&["public.t_n", &hash]);
    bench.until_it_waits();
    bench.sql(&[
        "SET lock_timeout = '2s'; INSERT INTO t VALUES (6001); UPDATE t SET long = 'x' WHERE n = 3",
    ]);
    std::thread::sleep(Duration::from_secs(5));
    assert!(
        child.try_wait().unwrap().is_none(),
        "a wait blocks nobody, so it goes on"
    );

    let mut change = Command::new("psql")
        .args([
            "-Xq",
            "-v",
            "ON_ERROR_STOP=1",
            &bench.db.url(),
            "-c",
            "ALTER TABLE t ADD COLUMN more int4",
        ])
        .env("PGAPPNAME", "a-boot-migration")
        .spawn()
        .unwrap();
    let said = Said::from(child.wait_with_output().unwrap());
    assert_eq!(
        bench.its_sessions(),
        "0",
        "it is over while the change still waits"
    );
    writer.commit().await.unwrap();
    assert!(
        change.wait().unwrap().success(),
        "the schema change went through"
    );
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(!read_back(&said));
    for words in [
        "it gave way to a-boot-migration (session ",
        "the old index is still in place; unfinished copy left behind, to be removed: public.t_n_ccnew",
    ] {
        assert!(said.err.contains(words), "{words}: {}", said.err);
    }
    assert_eq!(bench.oid("t_n"), was);
}

/// Its time runs out: the enclosing `timeout` asks it to stop, and it stops
/// the server's half too and says what stands.
#[tokio::test(flavor = "multi_thread")]
async fn out_of_time_it_stops_the_server_too_and_says_what_stands() {
    let bench = Bench::new("late").await;
    bench.lose("t_n", "INSERT INTO t VALUES (5000)");
    let was = bench.oid("t_n");
    let (_, hash) = bench.plan("public.t_n");
    let mut writer = bench.db.pool.begin().await.unwrap();
    writer.execute("INSERT INTO t VALUES (6000)").await.unwrap();
    let child = bench.start(&["public.t_n", &hash]);
    bench.until_it_waits();
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let said = Said::from(child.wait_with_output().unwrap());
    assert_eq!(bench.its_sessions(), "0");
    writer.rollback().await.unwrap();
    assert_eq!(said.code, 1, "{}{}", said.out, said.err);
    assert!(
        said.err.contains(
            "time limit expired. the old index is still in place; unfinished copy left behind"
        ),
        "{}",
        said.err
    );
    assert!(!said.err.contains("Nothing was changed") && !read_back(&said));
    assert_eq!(bench.oid("t_n"), was);
}

/// An index a failed build left not valid is damage by the check's own word,
/// and one whose session vanished is not called healthy.
#[tokio::test(flavor = "multi_thread")]
async fn an_unusable_index_is_rebuilt_and_an_outbox_row_shows_its_state() {
    let bench = Bench::new("outbox").await;
    bench.sql(&["UPDATE pg_index SET indisvalid = false WHERE indexrelid = 't_n'::regclass"]);
    let (plan, hash) = bench.plan("public.t_n");
    assert!(
        plan.contains("index:public.t_n unusable: Postgres marks this index not valid"),
        "{plan}"
    );
    // The disk it is held to is the larger of the two, and the signed words say so.
    assert!(
        plan.contains(
            "may need 3 times the size of the index or of its table, whichever is larger,"
        ),
        "{plan}"
    );
    let said = bench.ask(&["public.t_n", &hash]);
    assert_eq!(said.code, 0, "{}{}", said.out, said.err);
    assert!(read_back(&said));

    bench.lose(
        "event_outbox_pkey",
        "INSERT INTO event_outbox(id, event_id, timestamp, source, kind)
         VALUES (41, gen_random_uuid(), now(), 'a-test', 'a.test')",
    );
    let (plan, _) = bench.plan("public.event_outbox_pkey");
    assert!(plan.contains("(primary key; object "), "{plan}");
    assert!(
        plan.contains("outbox row (0,1): event 41, delivered: never. It may be delivered again, before or after"),
        "{plan}"
    );
}
