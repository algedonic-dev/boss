//! Postgres-backed coverage for the two token shapes a run can report.
//!
//! The in-memory port test proves the CONTRACT; this file proves the
//! SCHEMA, and the two halves of that are different claims:
//!
//!   * a run that reports only a total can be stored at all — which it
//!     could not before 20260910151729, because `input_tokens` and
//!     `output_tokens` were `NOT NULL` and no coding agent on this pod
//!     has a split to put in them;
//!   * the total and the split cannot drift apart in the table, because
//!     the writer derives one from the other and a CHECK refuses any
//!     row that disagrees. §9a asks for a collapse where one is
//!     possible and a pin where it is not; Postgres cannot GENERATE
//!     `total_tokens` (a generated column could not then be supplied
//!     for a total-only run), so the pin is the constraint, and a pin
//!     nobody tests is a comment.
//!
//! The raw INSERTs below are deliberate: they go around the Rust
//! writer, which is the only way to ask whether the DATABASE refuses a
//! malformed row or merely trusts its callers.

use boss_core::actor::ActorId;
use boss_core::agent::BudgetDecision;
use boss_jobs::agent_runs::{
    AgentRunLog, NewAgentRun, PgAgentRuns, PricingBasis, RunFilter, RunOutcome, TokenUsage,
    rebuild_agent_runs,
};
use boss_testing::TestDb;
use chrono::{TimeZone, Utc};

fn a_run(run_id: &str, tokens: TokenUsage) -> NewAgentRun {
    NewAgentRun {
        run_id: run_id.into(),
        actor_id: ActorId::agent("claude", "opus-5"),
        started_at: Utc.with_ymd_and_hms(2026, 9, 10, 2, 37, 27).unwrap(),
        finished_at: Utc.with_ymd_and_hms(2026, 9, 10, 2, 47, 58).unwrap(),
        outcome: RunOutcome::Success,
        error: None,
        // The 2026-09-10 shape: the model rode inside the actor id.
        model: None,
        tokens,
        tool_calls: 52,
        job_id: None,
        branch: Some("fix/the-mirrors-own-merge-is-not-foreign-work".into()),
        detail: serde_json::json!({"host": "dev-pod"}),
    }
}

fn filer() -> ActorId {
    ActorId::agent("claude", "opus-5[1m]")
}

/// The first real caller's run, as it could actually be reported:
/// 142,982 tokens, 52 tool calls, 631 seconds, and no split anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_total_only_run_is_stored_recorded_and_unpriced() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    let out = log
        .record_run(
            &a_run("run-mirror-drift", TokenUsage::TotalOnly { total: 142_982 }),
            &filer(),
        )
        .await
        .expect("a total-only run is a well-formed run");
    assert!(out.recorded);

    let held = log
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .pop()
        .expect("one run");
    assert_eq!(held.run.tokens, TokenUsage::TotalOnly { total: 142_982 });
    assert_eq!(held.duration_secs(), 631, "duration is derived, not stored");
    assert_eq!(
        held.usd_micros, None,
        "the seeded `opus-5` row declares no blend, so a bare total on it has no price"
    );
    assert_eq!(held.priced_by, None);
    assert_eq!(held.pricing_basis(), None, "no figure, no basis");

    // What the columns actually hold: the total present, the split NULL
    // rather than zero. Zero would read as "no input tokens", which is
    // a measurement nobody took.
    let row: (i64, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT total_tokens, input_tokens, output_tokens FROM agent_runs WHERE run_id = $1",
    )
    .bind("run-mirror-drift")
    .fetch_one(&db.pool)
    .await
    .expect("the row is there");
    assert_eq!(row, (142_982, None, None));

    // One transaction, one fact: the projection and the outbox event
    // commit together.
    let (kind, total): (String, serde_json::Value) =
        sqlx::query_as("SELECT kind, payload -> 'total_tokens' FROM event_outbox WHERE kind = $1")
            .bind("agents.run.recorded")
            .fetch_one(&db.pool)
            .await
            .expect("the event is on the outbox");
    assert_eq!(kind, "agents.run.recorded");
    assert_eq!(total, serde_json::json!(142_982));
}

/// A reporter that HAS the split: the stored total is derived from it,
/// and the run prices off the seeded card.
#[tokio::test(flavor = "multi_thread")]
async fn a_split_run_stores_a_derived_total_and_prices() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    log.record_run(
        &a_run(
            "run-split",
            TokenUsage::Split {
                input: 128_684,
                output: 14_298,
            },
        ),
        &filer(),
    )
    .await
    .expect("records");

    let row: (i64, Option<i64>, Option<i64>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT total_tokens, input_tokens, output_tokens, usd_micros, priced_by \
         FROM agent_runs WHERE run_id = $1",
    )
    .bind("run-split")
    .fetch_one(&db.pool)
    .await
    .expect("the row is there");
    assert_eq!(
        (row.0, row.1, row.2),
        (142_982, Some(128_684), Some(14_298)),
        "the caller never sent a total; the writer derived it"
    );
    // 128,684 * $5 + 14,298 * $25 per MTok, off the seeded opus-5 row.
    assert_eq!(row.3, Some(1_000_870));
    assert_eq!(row.4.as_deref(), Some("opus-5"));
}

/// The pin itself. A hand-written row whose total disagrees with its
/// split is refused by the database, not merely by the Rust writer.
#[tokio::test(flavor = "multi_thread")]
async fn the_database_refuses_a_total_that_disagrees_with_its_split() {
    let db = TestDb::new().await;

    let err = insert_raw(&db, "run-disagrees", Some(11), Some(10), Some(2))
        .await
        .expect_err("11 is not 10 + 2");
    assert!(
        err.contains("agent_runs_total_matches_split_check"),
        "the refusal names the constraint: {err}"
    );
}

/// Half a split is not a shape. Completing it by subtracting from the
/// total would invent the other half.
#[tokio::test(flavor = "multi_thread")]
async fn the_database_refuses_half_a_split() {
    let db = TestDb::new().await;

    let err = insert_raw(&db, "run-half", Some(12), Some(10), None)
        .await
        .expect_err("a split is both halves or neither");
    assert!(
        err.contains("agent_runs_split_is_whole_check"),
        "the refusal names the constraint: {err}"
    );
}

/// A run that reports NO count is a row with a NULL total — unknown,
/// not zero, the same distinction `usd_micros` draws for an unpriced
/// run (backlog 65c9c05a). Until 2026-09-19 the column was NOT NULL,
/// so `boss dispatch --report` without `--tokens` wrote a 0 with a
/// `detail.tokens_reported: false` beside it, and 13 of 42 live rows
/// read as a measurement of zero to any query that did not know to
/// check the flag.
#[tokio::test(flavor = "multi_thread")]
async fn the_database_holds_a_run_that_reported_no_tokens_as_null() {
    let db = TestDb::new().await;

    insert_raw(&db, "run-nothing", None, None, None)
        .await
        .expect("a run with no count is a record of the run");

    let (total, input, output): (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT total_tokens, input_tokens, output_tokens FROM agent_runs WHERE run_id = $1",
    )
    .bind("run-nothing")
    .fetch_one(&db.pool)
    .await
    .expect("the row");
    assert_eq!((total, input, output), (None, None, None));

    // And it reads back through the adapter as the shape that means
    // unknown, rather than as a zero the port invented.
    let held = PgAgentRuns::new(db.pool.clone())
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .pop()
        .expect("the row is there");
    assert_eq!(held.run.tokens, TokenUsage::Unreported);
    assert_eq!(held.run.tokens.total(), None);
    assert_eq!(held.usd_micros, None, "no tokens is no price");
}

/// TODAY'S FAILING ORDER, in the schema (backlog b5a3a174): a run's row
/// written before its report holds no count, and the report that
/// carries the count takes its place — once — as a second fact on the
/// log that a rebuild replays to the SAME row. Until this the row was
/// insert-once whatever it held, and 21 of the 56 rows of 2026-10-08
/// refused the report that priced them.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_replaces_a_row_that_held_no_count_once_and_a_rebuild_agrees() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    let first = log
        .record_run(&a_run("run-late-report", TokenUsage::Unreported), &filer())
        .await
        .expect("a run with no count is a record of the run");
    assert!(first.recorded && !first.replaced);
    assert_eq!(first.run.usd_micros, None, "no count is no price, not $0");

    let report = a_run(
        "run-late-report",
        TokenUsage::Split {
            input: 128_683,
            output: 14_299,
        },
    );
    let second = log.record_run(&report, &filer()).await.expect("records");
    assert!(second.recorded && second.replaced, "the report did its job");
    assert_eq!(second.run.run.tokens, report.tokens);
    assert_eq!(second.run.usd_micros, Some(1_000_890));
    assert_eq!(second.run.pricing_basis(), Some(PricingBasis::Split));
    assert_eq!(
        second.run.run.detail["replaced"]["recorded_at"],
        serde_json::json!(first.run.recorded_at),
        "the row names the placeholder it replaced"
    );
    assert_eq!(second.run.run.detail["host"], "dev-pod");

    // ONCE. A third report, with another count, collapses onto the row.
    let third = log
        .record_run(
            &a_run("run-late-report", TokenUsage::TotalOnly { total: 7 }),
            &filer(),
        )
        .await
        .expect("collapses");
    assert!(!third.recorded && !third.replaced);
    assert_eq!(third.run, second.run);

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_runs")
        .fetch_one(&db.pool)
        .await
        .expect("counts");
    assert_eq!(rows, 1, "one run, one row");
    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = 'agents.run.recorded'")
            .fetch_one(&db.pool)
            .await
            .expect("counts");
    assert_eq!(events, 2, "the placeholder and the record that replaced it");

    // DETERMINISM: relay both facts and rebuild — the row is the live
    // one, price and provenance included, not the placeholder the first
    // event alone would leave behind.
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         SELECT event_id, kind, source, timestamp, payload FROM event_outbox \
         WHERE kind = 'agents.run.recorded' ORDER BY id",
    )
    .execute(&db.pool)
    .await
    .expect("relay the events");
    let report = rebuild_agent_runs(&db.pool).await.expect("rebuilds");
    assert_eq!(report.runs_inserted, 1);
    assert_eq!(report.runs_replaced, 1);
    let rebuilt = log
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .pop()
        .expect("the rebuilt row");
    assert_eq!(rebuilt, second.run, "a rebuild lands on the live row");
}

/// THE OTHER SIDE OF THE CUTOVER. The 13 rows written before
/// 20260919194503 carry `total_tokens = 0` for "the harness printed no
/// usage line", distinguishable only by a companion
/// `detail.tokens_reported: false`, and `agent_runs` is insert-once, so
/// they cannot be corrected by re-reporting and MUST NOT be rewritten —
/// a rebuild from the log would put the zeros straight back. So the
/// reinterpretation lives in the read relation: a legacy zero reads as
/// no count at all, which is what it was (backlog f19589ac).
#[tokio::test(flavor = "multi_thread")]
async fn a_pre_cutover_zero_reads_back_as_no_count() {
    let db = TestDb::new().await;

    insert_legacy(
        &db,
        "run-fake-zero",
        0,
        serde_json::json!({"tokens_reported": false}),
    )
    .await
    .expect("the legacy shape is exactly what the table already holds");

    // The ROW is untouched — this is a reading, not a backfill.
    let stored: Option<i64> =
        sqlx::query_scalar("SELECT total_tokens FROM agent_runs WHERE run_id = $1")
            .bind("run-fake-zero")
            .fetch_one(&db.pool)
            .await
            .expect("the row");
    assert_eq!(stored, Some(0), "history is not rewritten");

    let held = PgAgentRuns::new(db.pool.clone())
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .pop()
        .expect("the row is there");
    assert_eq!(held.run.tokens, TokenUsage::Unreported);
    assert_eq!(held.run.tokens.total(), None, "a fake zero is not a zero");
}

/// And the reinterpretation is bounded by the evidence, not by a
/// remembered date: a zero WITHOUT the flag is a row that said it
/// measured zero, and it keeps saying so.
#[tokio::test(flavor = "multi_thread")]
async fn a_zero_that_claims_to_be_measured_stays_measured() {
    let db = TestDb::new().await;

    insert_legacy(
        &db,
        "run-real-zero",
        0,
        serde_json::json!({"host": "dev-pod"}),
    )
    .await
    .expect("a stated zero is storable");

    let held = PgAgentRuns::new(db.pool.clone())
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .pop()
        .expect("the row is there");
    assert_eq!(held.run.tokens, TokenUsage::TotalOnly { total: 0 });
}

/// The pre-cutover shape, written the only way it can be: around the
/// Rust writer, which no longer emits it.
async fn insert_legacy(
    db: &TestDb,
    run_id: &str,
    total: i64,
    detail: serde_json::Value,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO agent_runs \
         (run_id, actor_id, started_at, finished_at, outcome, total_tokens, detail, recorded_at) \
         VALUES ($1, 'claude:opus-5', NOW(), NOW(), 'success', $2, $3, NOW())",
    )
    .bind(run_id)
    .bind(total)
    .bind(detail)
    .execute(&db.pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// A measured split with no total is refused. The equality CHECK was
/// total while `total_tokens` was NOT NULL; once it can be NULL the
/// comparison evaluates to NULL for such a row, and Postgres treats a
/// NULL CHECK as SATISFIED — so the constraint had to state the
/// presence explicitly or the split would have lost its pin silently
/// (backlog 65c9c05a).
#[tokio::test(flavor = "multi_thread")]
async fn the_database_refuses_a_split_with_no_total_beside_it() {
    let db = TestDb::new().await;

    let err = insert_raw(&db, "run-untotalled", None, Some(10), Some(2))
        .await
        .expect_err("a measured split has a total, and it equals the split");
    assert!(
        err.contains("agent_runs_total_matches_split_check"),
        "the refusal names the constraint: {err}"
    );
}

/// An INSERT that goes around the Rust writer, so the question asked is
/// what the SCHEMA permits.
async fn insert_raw(
    db: &TestDb,
    run_id: &str,
    total: Option<i64>,
    input: Option<i64>,
    output: Option<i64>,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO agent_runs \
         (run_id, actor_id, started_at, finished_at, outcome, total_tokens, input_tokens, \
          output_tokens, recorded_at) \
         VALUES ($1, 'claude:opus-5', NOW(), NOW(), 'success', $2, $3, $4, NOW())",
    )
    .bind(run_id)
    .bind(total)
    .bind(input)
    .bind(output)
    .execute(&db.pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// --------------------------------------------------------------------
// THE MODEL IS A COLUMN (design 6fda05ae, resolution model-on-run).
// The port test proves the rule; these prove the schema holds it, the
// live write reads the agent's default from the `agents` table inside
// the recording transaction, and a rebuild reproduces the column for
// an event written before the column existed.
// --------------------------------------------------------------------

/// `agent-claude` is the one row 20260915212644 seeds, with
/// `default_model = 'opus-5[1m]'`; a run by it that names no model is
/// priced against that default, read from the table, not from a copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_registered_agents_run_is_stored_with_the_registry_default_model() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    let run = NewAgentRun {
        run_id: "run-registered".into(),
        actor_id: ActorId::RegisteredAgent("agent-claude".into()),
        ..a_run(
            "run-registered",
            TokenUsage::Split {
                input: 128_684,
                output: 14_298,
            },
        )
    };
    let out = log.record_run(&run, &filer()).await.expect("records");
    assert_eq!(out.run.model(), Some("opus-5[1m]"));

    let row: (String, Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT actor_id, model, usd_micros, priced_by FROM agent_runs WHERE run_id = $1",
    )
    .bind("run-registered")
    .fetch_one(&db.pool)
    .await
    .expect("the row is there");
    assert_eq!(
        row.0, "agent-claude",
        "the actor is the registered id, model-free"
    );
    assert_eq!(
        row.1.as_deref(),
        Some("opus-5[1m]"),
        "the model is its own column"
    );
    // opus-5[1m] is priced at the opus-5 rate: 1,000,870 micro-USD.
    assert_eq!(row.2, Some(1_000_870));
    assert_eq!(row.3.as_deref(), Some("opus-5[1m]"));

    // The event carries the resolved model, so the rebuild below never
    // has to ask the registry.
    let model: serde_json::Value =
        sqlx::query_scalar("SELECT payload -> 'model' FROM event_outbox WHERE kind = $1")
            .bind("agents.run.recorded")
            .fetch_one(&db.pool)
            .await
            .expect("the event is on the outbox");
    assert_eq!(model, serde_json::json!("opus-5[1m]"));
}

/// A run by a registered id that names its own model keeps it: the
/// agent's default is a fallback, not an override.
#[tokio::test(flavor = "multi_thread")]
async fn a_registered_agents_run_that_names_its_model_keeps_it() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    let run = NewAgentRun {
        run_id: "run-named".into(),
        actor_id: ActorId::RegisteredAgent("agent-claude".into()),
        model: Some("haiku-4-5".into()),
        ..a_run(
            "run-named",
            TokenUsage::Split {
                input: 900,
                output: 100,
            },
        )
    };
    let out = log.record_run(&run, &filer()).await.expect("records");
    assert_eq!(out.run.model(), Some("haiku-4-5"));
    assert_eq!(out.run.priced_by.as_deref(), Some("haiku-4-5"));
    assert_eq!(out.run.usd_micros, Some(1_400));
}

/// A legacy colon-form report is stored with the model it implies, so
/// the column answers for every row and no reader parses an actor id.
#[tokio::test(flavor = "multi_thread")]
async fn a_colon_form_run_is_stored_with_the_model_its_actor_id_carries() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    log.record_run(
        &a_run("run-colon", TokenUsage::TotalOnly { total: 142_982 }),
        &filer(),
    )
    .await
    .expect("records");
    let model: Option<String> =
        sqlx::query_scalar("SELECT model FROM agent_runs WHERE run_id = $1")
            .bind("run-colon")
            .fetch_one(&db.pool)
            .await
            .expect("the row is there");
    assert_eq!(model.as_deref(), Some("opus-5"));
}

/// The rebuild reproduces the column from an event written BEFORE the
/// column existed — the same rule the migration's backfill applies,
/// so a rebuilt table and a migrated one agree (determinism).
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_derives_the_model_for_an_event_written_before_the_column() {
    let db = TestDb::new().await;
    // A 2026-09-10-shaped payload: no `model` key at all.
    let payload = serde_json::json!({
        "run_id": "run-old",
        "actor_id": "claude:opus-5[1m]",
        "started_at": "2026-09-10T02:37:27Z",
        "finished_at": "2026-09-10T02:47:58Z",
        "outcome": "success",
        "error": null,
        "input_tokens": null,
        "output_tokens": null,
        "total_tokens": 142982,
        "tool_calls": 52,
        "job_id": null,
        "branch": "fix/x",
        "detail": {},
        "usd_micros": null,
        "priced_by": null,
        "_actor": "claude:opus-5[1m]"
    });
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         VALUES (gen_random_uuid(), 'agents.run.recorded', 'jobs', NOW(), $1)",
    )
    .bind(&payload)
    .execute(&db.pool)
    .await
    .expect("seed the legacy event");

    let report = rebuild_agent_runs(&db.pool).await.expect("rebuilds");
    assert_eq!(report.runs_inserted, 1);

    let row: (String, Option<String>) =
        sqlx::query_as("SELECT actor_id, model FROM agent_runs WHERE run_id = 'run-old'")
            .fetch_one(&db.pool)
            .await
            .expect("the rebuilt row is there");
    assert_eq!(row.0, "claude:opus-5[1m]", "the log is not rewritten");
    assert_eq!(
        row.1.as_deref(),
        Some("opus-5[1m]"),
        "the model is derived from the colon form, as the backfill derives it"
    );
}

/// The migration's backfill and the rebuild's derivation are the SAME
/// rule written twice — once in SQL for the rows that exist, once in
/// Rust for the events they came from — and §9a says a fact that lives
/// twice gets an equality test. This runs the actual migration file
/// (idempotent by construction) over a row shaped as every row was
/// before the column, and asks the two answers to agree.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_and_the_rebuild_derive_the_same_model() {
    let db = TestDb::new().await;
    // A pre-column row, written around the Rust writer with model NULL.
    sqlx::query(
        "INSERT INTO agent_runs \
         (run_id, actor_id, started_at, finished_at, outcome, total_tokens, recorded_at) \
         VALUES ('run-pre', 'claude:opus-5[1m]', NOW(), NOW(), 'success', 1, NOW())",
    )
    .execute(&db.pool)
    .await
    .expect("a pre-column row");

    let migration = boss_testing::repo_root()
        .join("infra/postgres/schema/20260915223855-the-model-is-a-fact-about-the-run.sql");
    let sql = std::fs::read_to_string(&migration).expect("the migration file is in the tree");
    sqlx::raw_sql(&sql)
        .execute(&db.pool)
        .await
        .expect("the migration re-applies cleanly");

    let backfilled: Option<String> =
        sqlx::query_scalar("SELECT model FROM agent_runs WHERE run_id = 'run-pre'")
            .fetch_one(&db.pool)
            .await
            .expect("the row is there");
    assert_eq!(backfilled.as_deref(), Some("opus-5[1m]"));

    // The Rust half of the same rule, on the same actor id.
    let run = NewAgentRun {
        actor_id: ActorId::agent("claude", "opus-5[1m]"),
        ..a_run("run-pre", TokenUsage::TotalOnly { total: 1 })
    };
    assert_eq!(run.model(), backfilled.as_deref());
}

// --------------------------------------------------------------------
// A RUN IS ALLOWED OR DENIED AGAINST A BUDGET (backlog 7dd9f28c). The
// port test proves the CONTRACT over the in-memory map; this half
// proves the SCHEMA: the caps are read off the live `agents` row, the
// decision lands in `agent_runs.budget`, a refusal lands on the outbox
// and NOT in the table, and a rebuild replays the decision.
// --------------------------------------------------------------------

/// Cap the one seeded agent — a data change on its row, no deploy —
/// at 20,000 micro-USD/hour. Every `priced_run` below is 1,000 tokens
/// at opus-5[1m] (900 in, 100 out) = 7,000 micro-USD, so the cap
/// admits two and refuses the third.
async fn cap_the_agent(db: &TestDb, hourly: Option<i64>, concurrent: Option<i32>) {
    sqlx::query(
        "UPDATE agents SET hourly_budget_usd_micros = $1, max_concurrent_runs = $2 \
         WHERE id = 'agent-claude'",
    )
    .bind(hourly)
    .bind(concurrent)
    .execute(&db.pool)
    .await
    .expect("the seeded row takes a cap");
}

fn priced_run(run_id: &str, hh: u32, mm: u32) -> NewAgentRun {
    let started = Utc.with_ymd_and_hms(2026, 9, 15, hh, mm, 0).unwrap();
    NewAgentRun {
        run_id: run_id.into(),
        actor_id: ActorId::RegisteredAgent("agent-claude".into()),
        started_at: started,
        finished_at: started + chrono::Duration::minutes(1),
        ..a_run(
            run_id,
            TokenUsage::Split {
                input: 900,
                output: 100,
            },
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_caps_are_read_off_the_agents_row_and_the_decision_is_stored() {
    let db = TestDb::new().await;
    cap_the_agent(&db, Some(20_000), None).await;
    let log = PgAgentRuns::new(db.pool.clone());

    let first = log
        .record_run(&priced_run("run-1", 1, 0), &filer())
        .await
        .expect("nothing spent: admitted");
    assert_eq!(
        first.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: Some(20_000)
        })
    );
    let second = log
        .record_run(&priced_run("run-2", 1, 10), &filer())
        .await
        .expect("7,000 spent: admitted");
    assert_eq!(
        second.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: Some(13_000)
        })
    );

    // The column holds the decision as the wire spells it.
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT budget FROM agent_runs WHERE run_id = 'run-2'")
            .fetch_one(&db.pool)
            .await
            .expect("the row is there");
    assert_eq!(
        stored,
        serde_json::json!({"kind": "allow", "remaining_usd_micros": 13_000})
    );
}

/// Backlog e6b2066f: over the cap is a READING on the row, and the run
/// is recorded like any other — nothing is refused, so no
/// `agents.run.denied` reaches the outbox.
#[tokio::test(flavor = "multi_thread")]
async fn an_over_cap_run_is_a_row_whose_budget_reads_deny() {
    let db = TestDb::new().await;
    cap_the_agent(&db, Some(20_000), None).await;
    let log = PgAgentRuns::new(db.pool.clone());
    for (id, mm) in [("run-1", 0), ("run-2", 10), ("run-3", 20)] {
        log.record_run(&priced_run(id, 1, mm), &filer())
            .await
            .expect("under the cap");
    }

    // 21,000 spent in the hour before 01:30, cap 20,000.
    let out = log
        .record_run(&priced_run("run-4", 1, 30), &filer())
        .await
        .expect("over the cap is still recorded");
    let Some(BudgetDecision::Deny { reason }) = &out.run.budget else {
        panic!("{:?}", out.run.budget);
    };
    assert!(reason.contains("21000 of 20000"), "{reason}");

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs")
        .fetch_one(&db.pool)
        .await
        .expect("counts");
    assert_eq!(rows, 4, "the over-cap run is a row");
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT budget FROM agent_runs WHERE run_id = 'run-4'")
            .fetch_one(&db.pool)
            .await
            .expect("the row is there");
    assert_eq!(stored["kind"], "deny");
    let denied: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind = 'agents.run.denied'")
            .fetch_one(&db.pool)
            .await
            .expect("counts");
    assert_eq!(denied, 0, "nothing was refused");
}

/// The row's `max_concurrent_runs` is still a column, and the recorder
/// no longer reads it (backlog 3e927996: a robot's runs are bounded by
/// its `robots:<model>` pool alone). A cap of one with an overlapping run
/// reads as allowed.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_started_while_another_was_in_flight_is_not_read_against_the_retired_cap() {
    let db = TestDb::new().await;
    cap_the_agent(&db, None, Some(1)).await;
    let log = PgAgentRuns::new(db.pool.clone());

    // 01:00 -> 01:10.
    let long = NewAgentRun {
        finished_at: Utc.with_ymd_and_hms(2026, 9, 15, 1, 10, 0).unwrap(),
        ..priced_run("run-long", 1, 0)
    };
    log.record_run(&long, &filer()).await.expect("first in");
    let mid = log
        .record_run(&priced_run("run-mid", 1, 5), &filer())
        .await
        .expect("recorded, one of one in flight at 01:05");
    assert!(
        matches!(&mid.run.budget, Some(BudgetDecision::Allow { .. })),
        "{:?}",
        mid.run.budget
    );
}

/// The seeded row has its caps NULL, and that is the live shape: the
/// run is admitted with nothing to count down, never refused.
#[tokio::test(flavor = "multi_thread")]
async fn the_seeded_agent_is_unbudgeted_and_admitted() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    let out = log
        .record_run(&priced_run("run-free", 1, 0), &filer())
        .await
        .expect("NULL caps admit");
    assert_eq!(
        out.run.budget,
        Some(BudgetDecision::Allow {
            remaining_usd_micros: None
        })
    );
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT budget FROM agent_runs WHERE run_id = 'run-free'")
            .fetch_one(&db.pool)
            .await
            .expect("the row is there");
    assert_eq!(
        stored,
        serde_json::json!({"kind": "allow", "remaining_usd_micros": null})
    );
}

/// Determinism: the decision is replayed from the event, not re-judged.
/// Move the cap after recording; the rebuilt row still says what was
/// decided on the day.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_replays_the_decision_rather_than_rejudging_it() {
    let db = TestDb::new().await;
    cap_the_agent(&db, Some(20_000), None).await;
    let log = PgAgentRuns::new(db.pool.clone());
    log.record_run(&priced_run("run-1", 1, 0), &filer())
        .await
        .expect("admitted with 20,000 left");
    // The outbox is what a live write fills; the rebuild reads
    // audit_log, so move the event across as the relay would.
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         SELECT event_id, kind, source, timestamp, payload FROM event_outbox \
         WHERE kind = 'agents.run.recorded'",
    )
    .execute(&db.pool)
    .await
    .expect("relay the event");
    cap_the_agent(&db, Some(5), None).await;

    let report = rebuild_agent_runs(&db.pool).await.expect("rebuilds");
    assert_eq!(report.runs_inserted, 1);
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT budget FROM agent_runs WHERE run_id = 'run-1'")
            .fetch_one(&db.pool)
            .await
            .expect("the rebuilt row is there");
    assert_eq!(
        stored,
        serde_json::json!({"kind": "allow", "remaining_usd_micros": 20_000}),
        "the cap moved to 5 afterwards; the record keeps the decision made under 20,000"
    );
}

/// An event written before budgets were consulted carries no `budget`
/// key; it rebuilds to NULL — no decision — not to an allow.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_of_a_pre_budget_event_holds_no_decision() {
    let db = TestDb::new().await;
    let payload = serde_json::json!({
        "run_id": "run-old",
        "actor_id": "claude:opus-5[1m]",
        "model": "opus-5[1m]",
        "started_at": "2026-09-10T02:37:27Z",
        "finished_at": "2026-09-10T02:47:58Z",
        "outcome": "success",
        "error": null,
        "input_tokens": null,
        "output_tokens": null,
        "total_tokens": 142982,
        "tool_calls": 52,
        "job_id": null,
        "branch": "fix/x",
        "detail": {},
        "usd_micros": null,
        "priced_by": null,
        "_actor": "claude:opus-5[1m]"
    });
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         VALUES (gen_random_uuid(), 'agents.run.recorded', 'jobs', NOW(), $1)",
    )
    .bind(&payload)
    .execute(&db.pool)
    .await
    .expect("seed the pre-budget event");
    rebuild_agent_runs(&db.pool).await.expect("rebuilds");
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT budget FROM agent_runs WHERE run_id = 'run-old'")
            .fetch_one(&db.pool)
            .await
            .expect("the rebuilt row is there");
    assert_eq!(stored, None, "no decision was made, and the row says so");
}

/// The SEEDED card is the registry, so this is the pin on the migration
/// itself (20260924001627, backlog e6b2066f): every row declares a
/// cache-read and a cache-write rate, `opus-5[1m]` no longer declares a
/// blend, and a metered run — the four counts a transcript holds — is
/// priced at all four rates and replayed by the rebuild with its cache
/// columns.
///
/// 40 x $5 + 30,000 x $6.25 + 1,470,000 x $0.50 + 9,000 x $25 per MTok
/// is $1.1477. The same run's harness total (its final context,
/// ~150,000) priced at the retired $7.50 blend read $1.13 while its
/// processed total was 1,509,040.
#[tokio::test(flavor = "multi_thread")]
async fn the_seeded_card_prices_a_metered_run_and_declares_no_blend() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());

    let (share, read, write): (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT blended_input_share_ppm, cache_read_usd_micros_per_mtok, \
         cache_write_usd_micros_per_mtok FROM agent_rate_card WHERE model = $1",
    )
    .bind("opus-5[1m]")
    .fetch_one(&db.pool)
    .await
    .expect("the seeded row is there");
    assert_eq!(share, None, "the blend is retired: a total is not a spend");
    assert_eq!((read, write), (Some(500_000), Some(6_250_000)));
    let unrated: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_rate_card \
         WHERE cache_read_usd_micros_per_mtok IS NULL OR cache_write_usd_micros_per_mtok IS NULL",
    )
    .fetch_one(&db.pool)
    .await
    .expect("counts");
    assert_eq!(unrated, 0, "every seeded model can price a metered run");

    let mut total = a_run("run-total", TokenUsage::TotalOnly { total: 200_000 });
    total.actor_id = ActorId::agent("claude", "opus-5[1m]");
    let out = log.record_run(&total, &filer()).await.expect("records");
    assert_eq!(out.run.usd_micros, None, "unpriced, not blended");

    let mut run = a_run(
        "run-metered",
        TokenUsage::Metered {
            input: 40,
            cache_write: 30_000,
            cache_read: 1_470_000,
            output: 9_000,
        },
    );
    run.actor_id = ActorId::agent("claude", "opus-5[1m]");
    let out = log.record_run(&run, &filer()).await.expect("records");
    assert_eq!(out.run.usd_micros, Some(1_147_700));
    assert_eq!(out.run.pricing_basis(), Some(PricingBasis::Metered));
    assert_eq!(out.run.run.tokens, run.tokens, "read back as recorded");

    // The rebuild replays the figure and the four counts. The outbox is
    // what a live write fills; the rebuild reads audit_log, so move the
    // events across as the relay would.
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         SELECT event_id, kind, source, timestamp, payload FROM event_outbox \
         WHERE kind = 'agents.run.recorded'",
    )
    .execute(&db.pool)
    .await
    .expect("relay the events");
    rebuild_agent_runs(&db.pool).await.expect("rebuilds");
    let held = log
        .list_runs(&RunFilter::default())
        .await
        .expect("lists")
        .into_iter()
        .find(|r| r.run.run_id == "run-metered")
        .expect("the metered run");
    assert_eq!(held.usd_micros, Some(1_147_700));
    assert_eq!(held.run.tokens, run.tokens);
    assert_eq!(held.pricing_basis(), Some(PricingBasis::Metered));
}

#[tokio::test(flavor = "multi_thread")]
async fn lifetime_report_replays_rates_and_historical_floor_without_repricing() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    let mut report = a_run(
        "legacy-floor",
        TokenUsage::Metered {
            input: 40,
            cache_write: 30_000,
            cache_read: 1_470_000,
            output: 9_000,
        },
    );
    report.actor_id = ActorId::agent("claude", "opus-5[1m]");
    report.detail["metered"]["cache_write_1h_tokens"] = 10_000.into();
    let legacy = log.record_run(&report, &filer()).await.unwrap().run;
    assert_eq!(legacy.usd_micros, Some(1_147_700));

    let seed_without_source = sqlx::query(
        "UPDATE agent_rate_card SET cache_write_1h_usd_micros_per_mtok = 8000000 \
         WHERE model = 'opus-5[1m]'",
    )
    .execute(&db.pool)
    .await;
    assert!(seed_without_source.is_err());

    // A synthetic registry entry in this test database only.
    sqlx::query(
        "UPDATE agent_rate_card SET cache_write_1h_usd_micros_per_mtok = 8000000, \
         cache_write_1h_rate_source = 'https://pricing.example/model', \
         cache_write_1h_rate_observed_on = DATE '2026-11-26' WHERE model = 'opus-5[1m]'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    report.run_id = "prospective-price".into();
    report.detail["cache_write_lifetimes"] = serde_json::json!({
        "five_minute_tokens": 20_000, "one_hour_tokens": 10_000,
    });
    let exact = log.record_run(&report, &filer()).await.unwrap().run;
    assert_eq!(exact.usd_micros, Some(1_165_200));
    let evidence = &exact.run.detail["cache_write_lifetime_pricing"]["cache_write_one_hour"];
    assert_eq!(evidence["usd_micros_per_mtok"], 8_000_000);
    assert_eq!(evidence["source"], "https://pricing.example/model");
    assert_eq!(evidence["observed_on"], "2026-11-26");

    sqlx::query(
        "UPDATE agent_rate_card SET cache_write_1h_usd_micros_per_mtok = 10000000 \
         WHERE model = 'opus-5[1m]'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         SELECT event_id, kind, source, timestamp, payload FROM event_outbox \
         WHERE kind = 'agents.run.recorded'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    rebuild_agent_runs(&db.pool).await.unwrap();
    let rows = log.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&legacy), "{rows:?}");
    assert!(rows.contains(&exact), "{rows:?}");
}

/// The model the dispatched runs ACTUALLY ran on (backlog 6bb85880,
/// measured 2026-09-24: every turn of the newest subagent transcripts
/// says `claude-opus-5-5`) is priced at ITS published rates — $4 in,
/// $5 5-minute cache write, $0.20 cache read (0.05x, not the 0.1x the
/// other rows carry), $20 out per MTok, read from Anthropic's pricing
/// page 2026-09-25 — under both spellings a transcript can yield, and
/// never at Opus 5's. The same 1,509,040-token run priced above at
/// $1.1477 on `opus-5[1m]` is:
///
///   40 x $4 + 30,000 x $5 + 1,470,000 x $0.20 + 9,000 x $20 per MTok
///   = $0.00016 + $0.15 + $0.294 + $0.18 = $0.62416
#[tokio::test(flavor = "multi_thread")]
async fn opus_5_5_is_priced_at_its_own_published_rates() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    for (i, model) in ["opus-5-5", "opus-5-5[1m]"].into_iter().enumerate() {
        let mut run = a_run(
            &format!("run-opus-5-5-{i}"),
            TokenUsage::Metered {
                input: 40,
                cache_write: 30_000,
                cache_read: 1_470_000,
                output: 9_000,
            },
        );
        run.actor_id = ActorId::agent("claude", model);
        let out = log.record_run(&run, &filer()).await.expect("records");
        assert_eq!(out.run.usd_micros, Some(624_160), "{model}");
        assert_eq!(out.run.priced_by.as_deref(), Some(model), "its own row");
    }
}

/// THE WHOLE CARD IS THE PUBLISHED PAGE, row by row (backlog 8e1a2a6f).
/// 20260924001627 derived every cache-read rate as 0.1x input, and the
/// page prices Fable 5.1's at 0.025x: the card read $1.00 where the page
/// reads $0.25, on the component that is ~97% of a run's tokens. Every
/// figure below was read off
/// https://platform.claude.com/docs/en/about-claude/pricing on
/// 2026-09-25 (input, output, cache hits and refreshes, 5m cache writes,
/// in micro-USD per MTok) — not derived by a multiplier — and every row's
/// note names that read date.
///
/// The card stopped being one vendor's page on 2026-10-01 (backlog
/// 5840c068): `gpt-6.1-sol` was read off
/// https://developers.openai.com/api/docs/pricing and `gemini-2.5-pro`
/// off https://ai.google.dev/gemini-api/docs/pricing that day, so each
/// row below is held to ITS page's read date, not to one date for all.
/// `gpt-6.2-sol` joined on 2026-11-24 (backlog e80977eb), read off that
/// pricing page and https://developers.openai.com/api/docs/models/gpt-6.2-sol.
#[tokio::test(flavor = "multi_thread")]
async fn the_rate_card_is_each_published_page_as_read() {
    let db = TestDb::new().await;
    let card: Vec<(String, i64, i64, Option<i64>, Option<i64>, String)> = sqlx::query_as(
        "SELECT model, input_usd_micros_per_mtok, output_usd_micros_per_mtok, \
         cache_read_usd_micros_per_mtok, cache_write_usd_micros_per_mtok, note \
         FROM agent_rate_card ORDER BY model",
    )
    .fetch_all(&db.pool)
    .await
    .expect("reads the card");
    let mut read: Vec<(&str, i64, i64, Option<i64>, Option<i64>)> = vec![
        (
            "fable-5",
            10_000_000,
            50_000_000,
            Some(1_000_000),
            Some(12_500_000),
        ),
        (
            "fable-5-1",
            10_000_000,
            50_000_000,
            Some(250_000),
            Some(12_500_000),
        ),
        (
            "haiku-4-5",
            1_000_000,
            5_000_000,
            Some(100_000),
            Some(1_250_000),
        ),
        (
            "opus-4-8",
            5_000_000,
            25_000_000,
            Some(500_000),
            Some(6_250_000),
        ),
        (
            "opus-5",
            5_000_000,
            25_000_000,
            Some(500_000),
            Some(6_250_000),
        ),
        (
            "opus-5-5",
            4_000_000,
            20_000_000,
            Some(200_000),
            Some(5_000_000),
        ),
        (
            "opus-5-5[1m]",
            4_000_000,
            20_000_000,
            Some(200_000),
            Some(5_000_000),
        ),
        (
            "opus-5-6",
            4_000_000,
            20_000_000,
            Some(200_000),
            Some(5_000_000),
        ),
        (
            "opus-5-6[1m]",
            4_000_000,
            20_000_000,
            Some(200_000),
            Some(5_000_000),
        ),
        (
            "opus-5[1m]",
            5_000_000,
            25_000_000,
            Some(500_000),
            Some(6_250_000),
        ),
        (
            "sonnet-4-6",
            3_000_000,
            15_000_000,
            Some(300_000),
            Some(3_750_000),
        ),
        (
            "sonnet-5",
            2_000_000,
            10_000_000,
            Some(200_000),
            Some(2_500_000),
        ),
        // Standard tier, short context: input / cached input / output /
        // cache writes, as the page's own columns read.
        (
            "gpt-6.1-sol",
            2_000_000,
            10_000_000,
            Some(100_000),
            Some(2_500_000),
        ),
        // agent-codex's model since backlog e80977eb (David 2026-11-24):
        // the same page and the model's own page, read 2026-11-24, price
        // it as 6.1 is priced, Standard short context, 30m cache writes.
        (
            "gpt-6.2-sol",
            2_000_000,
            10_000_000,
            Some(100_000),
            Some(2_500_000),
        ),
        // GPT-6 Sol's own Standard short-context page, fetched 2026-10-04.
        // API USD proxy per MTok, not actual Codex credit spend.
        (
            "gpt-6-sol",
            2_000_000,
            10_000_000,
            Some(200_000),
            Some(2_500_000),
        ),
        // Paid tier, prompts <= 200k. The page publishes no cache-write
        // price; a token that misses the implicit cache is input, so the
        // write rate is the input rate (the migration says why).
        (
            "gemini-2.5-pro",
            1_250_000,
            10_000_000,
            Some(125_000),
            Some(1_250_000),
        ),
    ];
    let mut got: Vec<(&str, i64, i64, Option<i64>, Option<i64>)> = card
        .iter()
        .map(|(m, i, o, r, w, _)| (m.as_str(), *i, *o, *r, *w))
        .collect();
    // Sorted here, not by ORDER BY: the database's collation places
    // `opus-5[1m]` before `opus-5-5`, and a byte order does not.
    got.sort();
    read.sort();
    assert_eq!(got, read, "the card, row by row, against the page");
    for (model, .., note) in &card {
        let read_on = match model.as_str() {
            "gpt-6-sol" => "fetched 2026-10-04",
            "gpt-6.2-sol" => "read 2026-11-24",
            "gpt-6.1-sol" | "gemini-2.5-pro" => "read 2026-10-01",
            "opus-5-6" | "opus-5-6[1m]" => "read 2026-12-31",
            _ => "read 2026-09-25",
        };
        if model == "gpt-6-sol" {
            for evidence in [
                "developers.openai.com/api/docs/models/gpt-6-sol",
                "USD proxy per MTok",
                "not actual Codex credit spend or an invoice",
            ] {
                assert!(
                    note.contains(evidence),
                    "{model}'s note omits {evidence}: {note}"
                );
            }
        }
        assert!(
            note.contains(read_on),
            "{model}'s note does not name its page's read date ({read_on}): {note}"
        );
    }

    // The same 1,509,040-token run as above, on Fable 5.1:
    //   40 x $10 + 30,000 x $12.50 + 1,470,000 x $0.25 + 9,000 x $50
    //   = $0.0004 + $0.375 + $0.3675 + $0.45 = $1.1929
    // (at the old $1.00 cache read it priced $2.2954).
    let log = PgAgentRuns::new(db.pool.clone());
    let mut run = a_run(
        "run-fable-5-1",
        TokenUsage::Metered {
            input: 40,
            cache_write: 30_000,
            cache_read: 1_470_000,
            output: 9_000,
        },
    );
    run.actor_id = ActorId::agent("claude", "fable-5-1");
    let out = log.record_run(&run, &filer()).await.expect("records");
    assert_eq!(out.run.usd_micros, Some(1_192_900));
}

/// THE WORK PROFILE IS TELEMETRY BESIDE THE RECORD (backlog 2f23f4c6):
/// it is held in its own table, a re-report replaces it, the window
/// read returns it, and a rebuild of `agent_runs` — which DELETEs every
/// row and replays the log — leaves it where it was. A column on the
/// projection would have been wiped by that rebuild; this is the claim
/// that it is not.
#[tokio::test(flavor = "multi_thread")]
async fn a_work_profile_survives_a_rebuild_and_a_re_report_replaces_it() {
    use boss_jobs::agent_runs::{ClassTotal, WorkProfile};
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    log.record_run(
        &a_run("run-profiled", TokenUsage::TotalOnly { total: 10 }),
        &filer(),
    )
    .await
    .expect("records");

    let first = WorkProfile {
        tool_calls: 4,
        calls_before_first_edit: Some(3),
        ..WorkProfile::default()
    };
    let at = Utc.with_ymd_and_hms(2026, 9, 26, 5, 0, 0).unwrap();
    log.record_profile("run-profiled", &first, at)
        .await
        .expect("a profile records");
    let mut longer = first.clone();
    longer.tool_calls = 9;
    longer.by_class.build_test = ClassTotal {
        calls: 2,
        wall_ms: 90_000,
        result_bytes: 1_200,
    };
    let later = at + chrono::Duration::minutes(5);
    log.record_profile("run-profiled", &longer, later)
        .await
        .expect("a re-report replaces the reading");

    // Move the run's event across as the relay would: a rebuild refuses
    // to replay past a committed write the log does not hold yet
    // (design b046f510).
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         SELECT event_id, kind, source, timestamp, payload FROM event_outbox \
         WHERE kind = 'agents.run.recorded'",
    )
    .execute(&db.pool)
    .await
    .expect("relay the event");
    rebuild_agent_runs(&db.pool).await.expect("rebuilds");

    let window = |from, to| log.list_profiles(from, to);
    let held = window(
        at - chrono::Duration::days(7),
        later + chrono::Duration::seconds(1),
    )
    .await
    .expect("reads");
    assert_eq!(held.len(), 1, "one row per run, replaced not appended");
    assert_eq!(held[0].profile, longer);
    assert_eq!(held[0].recorded_at, later);
    assert!(
        window(
            later + chrono::Duration::seconds(1),
            later + chrono::Duration::days(1)
        )
        .await
        .expect("reads")
        .is_empty(),
        "the window's edge is honoured"
    );
    assert!(
        window(later, at).await.is_err(),
        "an inverted window is refused, not answered empty"
    );
}

/// The per-protocol reading's one read of the jobs table (backlog
/// 05bf580b): `jobs.kind` for each id the table holds, and an id it
/// does not hold ABSENT rather than an error or a dropped answer — the
/// caller buckets that run as an unknown packet.
#[tokio::test(flavor = "multi_thread")]
async fn job_kinds_names_each_held_packets_protocol_and_omits_the_rest() {
    let db = TestDb::new().await;
    let log = PgAgentRuns::new(db.pool.clone());
    let seed = |kind: &'static str| {
        let pool = db.pool.clone();
        async move {
            let id = uuid::Uuid::new_v4();
            sqlx::query(
                "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, priority, status, opened_on) \
                 VALUES ($1, $2, 'custom', 'main', 'T', 'emp-o', 'standard', 'open', CURRENT_DATE)",
            )
            .bind(id)
            .bind(kind)
            .execute(&pool)
            .await
            .expect("job");
            id
        }
    };
    let backlog = seed("backlog-item").await;
    let design = seed("design-doc").await;
    let unheld = uuid::Uuid::new_v4();

    let kinds = log
        .job_kinds(&[backlog, design, unheld])
        .await
        .expect("reads");
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    assert_eq!(
        kinds.get(&backlog).map(String::as_str),
        Some("backlog-item")
    );
    assert_eq!(kinds.get(&design).map(String::as_str), Some("design-doc"));
    assert!(!kinds.contains_key(&unheld), "an unheld id is absent");
    assert!(
        log.job_kinds(&[]).await.expect("reads").is_empty(),
        "no ids, no kinds"
    );
}
