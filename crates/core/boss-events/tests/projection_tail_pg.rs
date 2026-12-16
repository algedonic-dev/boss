use boss_events::projection_tail::{self, Selection};
use boss_events::statement_budget::{
    FIXTURE_BUDGET, MEASURED_STALL, StatementBudget, after_the_measured_stall,
};
use boss_testing::TestDb;

// Every read here states its budget (backlog ebbf38c6). The tail took a
// literal 2 s until then, so a test judging what it SELECTS lost to a
// loaded gate drive instead; these take a fold fixture's budget from a
// clock that has already lost the measured stall, and the two tests at
// the end judge the budget itself. The stall and the fixture budget are
// the crate's own, spelled once in `statement_budget` (backlog 03a5dbdc).

/// A budget the stall has spent: one millisecond short of it, the sharpest
/// there is. This was a copy of production's 2 s until backlog 03a5dbdc,
/// and it is not one now on purpose: the 2 s is the claims history's in
/// boss-jobs, which depends on this crate, so no test here can read it,
/// and this crate's reads own no production budget of their own — they
/// spend the one their caller hands them. What the refusal needs is a
/// budget shorter than the stall, and boss-jobs' fixture_budget holds
/// every production budget it has shorter than the stall at compile
/// time, so each of them refuses as this one does.
const SPENT_BUDGET: std::time::Duration =
    MEASURED_STALL.saturating_sub(std::time::Duration::from_millis(1));

/// `budget`, measured from a clock that has already lost the stall.
fn after_the_stall(budget: std::time::Duration) -> StatementBudget {
    StatementBudget::until(after_the_measured_stall() + budget)
}
fn fixture() -> StatementBudget {
    after_the_stall(FIXTURE_BUDGET)
}
fn one_fact_selection() -> Selection<'static> {
    Selection {
        source: "jobs",
        kinds: &["jobs.pool.published"],
        payload_keys: &["name"],
        metadata_keys: &[],
        witness_keys: &[],
        doubled_kinds: &[],
    }
}
async fn one_fact(db: &TestDb) {
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) VALUES($1,now(),'jobs','jobs.pool.published','{\"name\":\"vcpu\"}'::jsonb)")
        .bind(uuid::Uuid::new_v4()).execute(&db.pool).await.unwrap();
}

/// The seam: a read on the fixture budget answers after a stall longer
/// than production's whole 2 s, so what it returns is the read's and never
/// the gate drive's.
#[tokio::test]
async fn a_tail_read_on_a_fixture_budget_outlasts_a_stall_past_production() {
    let db = TestDb::new().await;
    one_fact(&db).await;
    let tail = projection_tail::read(&db.pool, 0, 1024, one_fact_selection(), fixture())
        .await
        .unwrap();
    assert_eq!(tail.facts.len(), 1);
}

/// The guarded refusal, deterministically: the same read on a budget the
/// stall has spent (production's 2 s is one, held so by boss-jobs), from a
/// clock that has lost the stall, refuses by name before it reads
/// anything. It fails if the read stops spending the budget it is handed,
/// which is the defect it was (backlog ebbf38c6).
#[tokio::test]
async fn a_tail_read_whose_budget_the_stall_has_spent_refuses_by_name() {
    let db = TestDb::new().await;
    one_fact(&db).await;
    let refused = projection_tail::read(
        &db.pool,
        0,
        1024,
        one_fact_selection(),
        after_the_stall(SPENT_BUDGET),
    )
    .await;
    match refused {
        Err(why) => assert!(why.contains("pre-commit statement budget expired"), "{why}"),
        Ok(tail) => panic!(
            "a spent budget must refuse, not read {} fact(s)",
            tail.facts.len()
        ),
    }
}

#[tokio::test]
async fn a_tail_never_advances_through_a_partial_original_producer_group() {
    use boss_core::{event::Event, port::EventBus};
    use boss_events::outbox::{drain_outbox_once, record_event_in_tx};
    let db = TestDb::new().await;
    let job = uuid::Uuid::new_v4();
    let a = Event::new(
        "jobs",
        "jobs.job.created",
        serde_json::json!({"id":job,"status":"open"}),
        chrono::Utc::now(),
    );
    let b = Event::new(
        "jobs",
        "jobs.job.updated",
        serde_json::json!({"id":job,"status":"closed"}),
        chrono::Utc::now(),
    );
    let mut tx = db.pool.begin().await.unwrap();
    record_event_in_tx(&mut tx, &a).await.unwrap();
    record_event_in_tx(&mut tx, &b).await.unwrap();
    tx.commit().await.unwrap();
    let bus: std::sync::Arc<dyn EventBus> = boss_testing::RecordingEventBus::new();
    drain_outbox_once(&db.pool, &bus, 1).await.unwrap();
    let read = || Selection {
        source: "jobs",
        kinds: &["jobs.job.created", "jobs.job.updated"],
        payload_keys: &["id", "status"],
        metadata_keys: &[],
        witness_keys: &[],
        doubled_kinds: &[],
    };
    assert!(
        projection_tail::read(&db.pool, 0, 1024, read(), fixture())
            .await
            .is_err(),
        "a visible prefix of one producer transaction is not complete"
    );
    drain_outbox_once(&db.pool, &bus, 100).await.unwrap();
    let all = projection_tail::read(&db.pool, 0, 1024, read(), fixture())
        .await
        .unwrap();
    assert_eq!(all.facts.len(), 2);
    let group = all.facts[0].original_group.as_ref().unwrap();
    assert!(group.validate(all.through).unwrap());
    assert_eq!(group.event_ids, vec![a.id, b.id]);
    assert_eq!(
        all.facts[1].original_group.as_ref().unwrap().reference.id,
        group.reference.id
    );
    assert!(
        projection_tail::read(&db.pool, 0, 1, read(), fixture())
            .await
            .is_err(),
        "a batch bound cannot split the original group"
    );
}

#[tokio::test]
async fn a_native_tail_preserves_raw_decimal_text_and_progress_across_unrelated_facts() {
    let db = TestDb::new().await;
    let first = uuid::Uuid::new_v4();
    let unrelated = uuid::Uuid::new_v4();
    let raw = r#"{"name":"vcpu","capacity":{"state":"configured","amount":0.1234567890123456789012345678},"metadata":{"waiting_on":{"resource":"vcpu"},"private":"not-a-projection-field"}}"#;
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) VALUES($1,now(),'jobs','jobs.pool.published',$2::jsonb)")
        .bind(first).bind(raw).execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO audit_log(event_id,timestamp,source,kind,payload) VALUES($1,now(),'other','jobs.job.updated','{\"unrelated\":\"not-needed\"}'::jsonb)")
        .bind(unrelated).execute(&db.pool).await.unwrap();
    let read = || Selection {
        source: "jobs",
        kinds: &["jobs.pool.published"],
        payload_keys: &["name", "capacity", "metadata"],
        metadata_keys: &["waiting_on"],
        witness_keys: &[],
        doubled_kinds: &[],
    };
    let batch = projection_tail::read(&db.pool, 0, 1, read(), fixture())
        .await
        .unwrap();
    assert_eq!(batch.facts.len(), 1);
    assert_eq!(batch.facts[0].event_id, first);
    assert!(
        batch.facts[0]
            .payload
            .contains("0.1234567890123456789012345678"),
        "raw source must not round through f64"
    );
    assert!(!batch.facts[0].payload.contains("not-a-projection-field"));
    assert!(
        batch.observed_head > batch.through,
        "the prefix must expose its measured remaining work"
    );
    let next = projection_tail::read(&db.pool, batch.through, 1, read(), fixture())
        .await
        .unwrap();
    assert_eq!(next.facts[0].event_id, unrelated);
    assert_eq!(
        next.facts[0].payload, "{}",
        "unrelated rows carry sequence/identity, not whole foreign payloads"
    );
    assert_eq!(next.through, next.observed_head);
    assert!(
        projection_tail::read(&db.pool, next.through, 0, read(), fixture())
            .await
            .is_err()
    );
    assert!(
        projection_tail::read(&db.pool, next.through + 1, 1, read(), fixture())
            .await
            .is_err()
    );
}

// A batch over the byte bound (backlog 8a808611). Until then the tail
// refused it, and its caller asked for the same rows from the same cursor
// every five seconds: `/api/claims` stood still for hours on five station
// claims of 2.1 MB each. Each fixture is written the way a producer writes
// one, through the outbox, so its groups are the relay's own.

/// One producer transaction of `members` facts, each naming itself in
/// `text` and padded to `bytes`; answers its event ids in order.
async fn producer_group(db: &TestDb, members: usize, bytes: usize) -> Vec<uuid::Uuid> {
    let mut tx = db.pool.begin().await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..members {
        let event = boss_core::event::Event::new(
            "jobs",
            "jobs.job.updated",
            serde_json::json!({"text":"x".repeat(bytes)}),
            chrono::Utc::now(),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .unwrap();
        ids.push(event.id);
    }
    tx.commit().await.unwrap();
    ids
}
async fn relay(db: &TestDb) {
    let bus: std::sync::Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    while boss_events::outbox::drain_outbox_once(&db.pool, &bus, 500)
        .await
        .unwrap()
        .delivered
        > 0
    {}
}
fn text_selection() -> Selection<'static> {
    Selection {
        source: "jobs",
        kinds: &["jobs.job.updated"],
        payload_keys: &["text"],
        metadata_keys: &[],
        witness_keys: &[],
        doubled_kinds: &[],
    }
}
/// Read from the start to the head, as the caller does: each read begins
/// where the last one ended. Answers each step's event ids.
async fn steps_to_the_head(db: &TestDb) -> Vec<Vec<uuid::Uuid>> {
    let (mut after, mut steps) = (0, Vec::new());
    loop {
        let tail = projection_tail::read(&db.pool, after, 1024, text_selection(), fixture())
            .await
            .unwrap_or_else(|why| panic!("stopped at {after}: {why}"));
        assert!(tail.through > after, "a read from {after} made no progress");
        assert!(
            tail.facts
                .iter()
                .all(|f| f.seq > after && f.seq <= tail.through)
        );
        steps.push(tail.facts.iter().map(|f| f.event_id).collect());
        after = tail.through;
        if after == tail.observed_head {
            return steps;
        }
    }
}

#[tokio::test]
async fn a_stretch_over_the_byte_bound_is_read_in_steps_of_whole_groups() {
    let db = TestDb::new().await;
    let mut groups = Vec::new();
    for _ in 0..6 {
        groups.push(producer_group(&db, 3, 700_000).await);
    }
    relay(&db).await;
    // 2.1 MB a group: three fit under 8 MiB and a fourth does not.
    assert_eq!(
        steps_to_the_head(&db).await,
        vec![groups[..3].concat(), groups[3..].concat()],
        "whole groups, every fact once, in the log's order"
    );
}

#[tokio::test]
async fn one_group_over_the_byte_bound_by_itself_is_read_alone_and_whole() {
    let db = TestDb::new().await;
    let before = producer_group(&db, 1, 10).await;
    let heavy = producer_group(&db, 10, 900_000).await;
    let after = producer_group(&db, 2, 10).await;
    relay(&db).await;
    assert_eq!(
        steps_to_the_head(&db).await,
        vec![before, heavy, after],
        "the heavy group rides alone, and nothing is skipped or read twice"
    );
}

/// The second size check: the bodies are tiny, but every member carries
/// its group's whole roster, so two groups of 330 weigh over 8 MiB.
#[tokio::test]
async fn original_evidence_over_the_byte_bound_cuts_the_batch_too() {
    let db = TestDb::new().await;
    let first = producer_group(&db, 330, 10).await;
    let second = producer_group(&db, 330, 10).await;
    relay(&db).await;
    assert_eq!(steps_to_the_head(&db).await, vec![first, second]);
}

/// The ordinary case is still one read.
#[tokio::test]
async fn a_batch_under_the_byte_bound_is_read_at_once() {
    let db = TestDb::new().await;
    let mut groups = Vec::new();
    for _ in 0..4 {
        groups.push(producer_group(&db, 3, 1_000).await);
    }
    relay(&db).await;
    assert_eq!(steps_to_the_head(&db).await, vec![groups.concat()]);
}
