//! Postgres adapter round-trip: rule CRUD + audit log integrity.

use std::sync::Mutex;

use boss_policy::port::{JudgedWrite, PolicyRepository, RestsOn};
use boss_policy::postgres::PgPolicy;
use boss_policy::{Action, PolicyError, PolicyRule, Resource, Scope, UserOverride};
use boss_testing::TestDb;

#[tokio::test(flavor = "multi_thread")]
async fn rule_upsert_and_lookup_round_trip() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());

    let rule = PolicyRule::new("sales-rep", Resource::job(), Action::Read, Scope::Territory);
    policy.upsert_rule(&rule, "test").await.expect("upsert");

    let back = policy
        .rule_for(&rule.id)
        .await
        .expect("rule_for")
        .expect("present");
    assert_eq!(back.role, "sales-rep");
    assert_eq!(back.scope, Scope::Territory);
    assert!(back.active);

    // Upserting again updates scope + leaves id stable.
    let rule2 = PolicyRule::new("sales-rep", Resource::job(), Action::Read, Scope::All);
    policy
        .upsert_rule(&rule2, "test2")
        .await
        .expect("re-upsert");
    let back2 = policy.rule_for(&rule.id).await.unwrap().unwrap();
    assert_eq!(back2.scope, Scope::All);

    // Two audit rows exist (both upserts).
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM policy_rule_audit WHERE target_id = $1")
            .bind(&rule.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(count.0, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn deactivate_rule_hides_from_list() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());

    let r = PolicyRule::new("service-tech", Resource::job(), Action::Close, Scope::Self_);
    policy.upsert_rule(&r, "t").await.unwrap();
    assert_eq!(policy.list_rules().await.unwrap().len(), 1);

    policy.deactivate_rule(&r.id, "t").await.unwrap();
    assert_eq!(policy.list_rules().await.unwrap().len(), 0);

    // rule_for still returns the row (with active=false) for admin inspection.
    let back = policy.rule_for(&r.id).await.unwrap().unwrap();
    assert!(!back.active);

    // One upsert + one deactivate in audit.
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM policy_rule_audit WHERE target_id = $1")
            .bind(&r.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(count.0, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_override_respects_expiry() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());

    let active = UserOverride {
        id: "ov-active".into(),
        user_id: "emp-1".into(),
        resource: Resource::employee(),
        action: Action::Read,
        scope: Scope::All,
        reason: "covering HR".into(),
        expires_at: None,
    };
    let expired = UserOverride {
        id: "ov-expired".into(),
        user_id: "emp-1".into(),
        resource: Resource::job(),
        action: Action::Close,
        scope: Scope::All,
        reason: "old".into(),
        expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
    };
    policy.upsert_user_override(&active, "t").await.unwrap();
    policy.upsert_user_override(&expired, "t").await.unwrap();

    let list = policy.list_user_overrides("emp-1").await.unwrap();
    assert_eq!(list.len(), 1, "expired override should be filtered out");
    assert_eq!(list[0].id, "ov-active");
}

// ----- backlog b8e75382 (F5): the judgement sees what the write changes ----
//
// The write doors used to read the row through one port call and write
// through another: an expired override on the conflict key was judged a
// Create and then revived by the upsert. The judge now runs inside the
// write's transaction, on the locked row, expired or inactive included —
// and a refusal there writes nothing, audit row included.

async fn audit_rows(db: &TestDb, target: &str) -> i64 {
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM policy_rule_audit WHERE target_id = $1")
            .bind(target)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    count.0
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_write_is_judged_on_its_row_inactive_or_not() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let r = PolicyRule::new("service-tech", Resource::job(), Action::Close, Scope::Self_);
    policy.upsert_rule(&r, "t").await.unwrap();
    policy.deactivate_rule(&r.id, "t").await.unwrap();

    let seen = Mutex::new(None);
    let widen = PolicyRule::new("service-tech", Resource::job(), Action::Close, Scope::All);
    let refuse = |existing: Option<&PolicyRule>| {
        *seen.lock().unwrap() = Some(existing.cloned());
        Err("refused by the test".to_string())
    };
    let err = policy
        .upsert_rule_judged(&widen, "t", &refuse)
        .await
        .expect_err("the judge refused");
    assert!(matches!(err, PolicyError::Refused(_)), "{err:?}");
    let seen = seen.into_inner().unwrap().expect("the judge ran");
    assert_eq!(
        seen.map(|r| (r.active, r.scope)),
        Some((false, Scope::Self_))
    );

    let back = policy.rule_for(&r.id).await.unwrap().unwrap();
    assert!(!back.active, "a refused write changed nothing");
    assert_eq!(back.scope, Scope::Self_);
    assert_eq!(audit_rows(&db, &r.id).await, 2, "and audited nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_override_write_is_judged_on_the_expired_row_it_rewrites() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let lapsed = UserOverride {
        id: "ov-lapsed".into(),
        user_id: "emp-1".into(),
        resource: Resource::job(),
        action: Action::Close,
        scope: Scope::All,
        reason: "last quarter".into(),
        expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
    };
    policy.upsert_user_override(&lapsed, "t").await.unwrap();

    let revive = UserOverride {
        id: "ov-revive".into(),
        expires_at: None,
        reason: "back again".into(),
        ..lapsed.clone()
    };
    let seen = Mutex::new(None);
    let refuse = |existing: Option<&UserOverride>| {
        *seen.lock().unwrap() = Some(existing.map(|o| o.id.clone()));
        Err("refused by the test".to_string())
    };
    let err = policy
        .upsert_user_override_judged(&revive, "t", &refuse)
        .await
        .expect_err("the judge refused");
    assert!(matches!(err, PolicyError::Refused(_)), "{err:?}");
    assert_eq!(
        seen.into_inner().unwrap(),
        Some(Some("ov-lapsed".to_string())),
        "the judge saw the expired row on the conflict key"
    );
    assert_eq!(policy.list_user_overrides("emp-1").await.unwrap(), vec![]);
    assert_eq!(audit_rows(&db, "ov-revive").await, 0);

    // Accepted, the write rewrites that row rather than adding one.
    policy
        .upsert_user_override_judged(&revive, "t", &|_| Ok(()))
        .await
        .unwrap();
    let live = policy.list_user_overrides("emp-1").await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, "ov-lapsed");
    assert_eq!(live[0].reason, "back again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retirement_is_judged_on_the_row_it_retires() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let deny = UserOverride {
        id: "ov-deny".into(),
        user_id: "emp-2".into(),
        resource: Resource::ledger(),
        action: Action::Read,
        scope: Scope::None,
        reason: "suspended".into(),
        expires_at: None,
    };
    policy.upsert_user_override(&deny, "t").await.unwrap();

    let seen = Mutex::new(None);
    let refuse = |existing: Option<&UserOverride>| {
        *seen.lock().unwrap() = Some(existing.map(|o| o.scope.clone()));
        Err("refused by the test".to_string())
    };
    let err = policy
        .deactivate_user_override_judged("ov-deny", "t", &refuse)
        .await
        .expect_err("the judge refused");
    assert!(matches!(err, PolicyError::Refused(_)), "{err:?}");
    assert_eq!(seen.into_inner().unwrap(), Some(Some(Scope::None)));
    assert_eq!(
        policy.list_user_overrides("emp-2").await.unwrap(),
        vec![deny],
        "the deny still stands"
    );
    assert_eq!(
        policy.user_override("ov-deny").await.unwrap().map(|o| o.id),
        Some("ov-deny".to_string())
    );
    assert!(matches!(
        policy
            .deactivate_user_override_judged("ov-none", "t", &|_| Ok(()))
            .await,
        Err(PolicyError::NotFound(_))
    ));
}

/// S2 of the hold review of car a8becd52: a new override whose id
/// another (user, resource, action) already owns is refused as a
/// Conflict — the in-memory stand-in used to replace that row, and this
/// adapter answered the primary key's violation as a storage failure.
/// Both rows stand and nothing is audited.
#[tokio::test(flavor = "multi_thread")]
async fn an_override_id_owned_by_another_key_is_a_conflict() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let deny = UserOverride {
        id: "ov-1".into(),
        user_id: "emp-1".into(),
        resource: Resource::ledger(),
        action: Action::Read,
        scope: Scope::None,
        reason: "suspended".into(),
        expires_at: None,
    };
    policy.upsert_user_override(&deny, "t").await.unwrap();

    let squatter = UserOverride {
        user_id: "emp-2".into(),
        scope: Scope::All,
        reason: "same id, another user".into(),
        ..deny.clone()
    };
    let err = policy
        .upsert_user_override(&squatter, "t")
        .await
        .expect_err("the id is taken");
    assert!(matches!(err, PolicyError::Conflict(_)), "{err:?}");
    assert_eq!(
        policy.list_user_overrides("emp-1").await.unwrap(),
        vec![deny]
    );
    assert_eq!(policy.list_user_overrides("emp-2").await.unwrap(), vec![]);
    assert_eq!(audit_rows(&db, "ov-1").await, 1, "only the first write");
}

/// Two asks for one packet at once leave one audit row: the loser is told
/// to ask again, or is answered with the winner's row.
#[tokio::test(flavor = "multi_thread")]
async fn two_racing_asks_for_one_packet_write_once() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let rules = [Scope::Team, Scope::All]
        .map(|scope| PolicyRule::new("month-closer", Resource::ledger(), Action::Read, scope));
    let allow = |_: Option<&PolicyRule>| Ok(());
    let (a, b) = tokio::join!(
        policy.write_for_packet("p-1", "emp-1", &[], JudgedWrite::Rule(&rules[0], &allow)),
        policy.write_for_packet("p-1", "emp-1", &[], JudgedWrite::Rule(&rules[1], &allow)),
    );
    for lost in [&a, &b].into_iter().filter_map(|r| r.as_ref().err()) {
        assert!(matches!(lost, PolicyError::Conflict(_)), "{lost:?}");
    }
    let rows: Vec<(i64, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT id, after FROM policy_rule_audit WHERE packet_id = 'p-1'")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    for won in [a, b].into_iter().flatten() {
        assert_eq!(won.audit_row, rows[0].0);
    }
    let live = policy.rule_for(&rules[0].id).await.unwrap().unwrap();
    assert_eq!(rows[0].1, Some(serde_json::json!(live)));
}

/// Until one statement in this test's database waits for a lock.
async fn someone_waits(db: &TestDb) {
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// A role's grant on every kind of job, which a signed grant on one kind
/// rests on.
fn on_every_kind(scope: Scope) -> PolicyRule {
    PolicyRule::new("month-closer", Resource::job(), Action::Read, scope)
}

/// Review 50496262 F1: a row the signed words rest on, changed by a write
/// still in flight when the packet's write begins, is read only once that
/// write has committed. The packet then writes neither row.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_the_signed_words_rest_on_cannot_change_before_the_write() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let wide = on_every_kind(Scope::Team);
    policy.upsert_rule(&wide, "t").await.unwrap();
    let signed = [RestsOn::Rule {
        id: wide.id.clone(),
        row: Some(wide.clone()),
    }];
    let one = Resource::job_of_kind("ship-a-change");
    let rule = PolicyRule::new("month-closer", one, Action::Read, Scope::Self_);
    let mut earlier = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE policy_rules SET scope = 'all' WHERE id = $1")
        .bind(&wide.id)
        .execute(&mut *earlier)
        .await
        .unwrap();
    let allow = |_: Option<&PolicyRule>| Ok(());
    let later = policy.write_for_packet("p-1", "emp-1", &signed, JudgedWrite::Rule(&rule, &allow));
    let commits = async {
        someone_waits(&db).await;
        earlier.commit().await.unwrap();
    };
    let (later, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(later, commits)
    })
    .await
    .expect("the packet's write waits for the one in flight");
    let why = later.expect_err("the words are stale").to_string();
    assert!(
        why.contains(&wide.id) && why.contains("has changed"),
        "{why}"
    );
    assert_eq!(policy.rule_for(&rule.id).await.unwrap(), None);
    assert_eq!(policy.written_for_packet("p-1").await.unwrap(), None);
}

/// Review f66108f8, F2: the judge is asked once the write holds its locks,
/// not when the write is sent, so what it judges by its own clock is judged
/// at its turn. Refused there, it leaves neither row nor a spent packet.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_write_is_judged_when_its_turn_comes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let standing = on_every_kind(Scope::Team);
    policy.upsert_rule(&standing, "t").await.unwrap();
    let grant = UserOverride {
        id: "ov-1".into(),
        user_id: "emp-1".into(),
        resource: Resource::ledger(),
        action: Action::Read,
        scope: Scope::All,
        reason: "covering".into(),
        expires_at: None,
    };
    let mut earlier = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE policy_rules SET scope = 'all' WHERE id = $1")
        .bind(&standing.id)
        .execute(&mut *earlier)
        .await
        .unwrap();
    let its_turn = AtomicBool::new(false);
    let judge = |_: Option<&UserOverride>| {
        let asked = if its_turn.load(Ordering::SeqCst) {
            "at its turn"
        } else {
            "early"
        };
        Err(format!("judged {asked}"))
    };
    let later = policy.write_for_packet("p-1", "emp-1", &[], JudgedWrite::Override(&grant, &judge));
    let commits = async {
        someone_waits(&db).await;
        its_turn.store(true, Ordering::SeqCst);
        earlier.commit().await.unwrap();
    };
    let (later, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(later, commits)
    })
    .await
    .expect("the packet's write waits for the one in flight");
    let why = later.expect_err("the judge refuses").to_string();
    assert!(why.contains("judged at its turn"), "{why}");
    assert_eq!(policy.user_override(&grant.id).await.unwrap(), None);
    assert_eq!(policy.written_for_packet("p-1").await.unwrap(), None);
}

/// The other order: once the packet's write has read what it rests on, no
/// other write changes that until the packet's has committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_the_signed_words_rest_on_holds_until_the_write_commits() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let wide = on_every_kind(Scope::Team);
    policy.upsert_rule(&wide, "t").await.unwrap();
    let signed = [RestsOn::Rule {
        id: wide.id.clone(),
        row: Some(wide.clone()),
    }];
    let one = Resource::job_of_kind("ship-a-change");
    let rule = PolicyRule::new("month-closer", one, Action::Read, Scope::Self_);
    let racing = std::sync::Mutex::new(None);
    // The judge is asked inside the packet's transaction, after its facts
    // were read, so a write that starts here is the one that must wait.
    let judge = |_: Option<&PolicyRule>| {
        let other = PgPolicy::new(db.pool.clone());
        let task =
            tokio::spawn(
                async move { other.upsert_rule(&on_every_kind(Scope::All), "racer").await },
            );
        *racing.lock().unwrap() = Some(task);
        let waited = tokio::task::block_in_place(|| {
            let limit = std::time::Duration::from_secs(20);
            tokio::runtime::Handle::current()
                .block_on(tokio::time::timeout(limit, someone_waits(&db)))
        });
        waited.map_err(|_| "the other write did not wait".to_string())
    };
    let written = policy
        .write_for_packet("p-1", "emp-1", &signed, JudgedWrite::Rule(&rule, &judge))
        .await
        .unwrap();
    let task = racing.lock().unwrap().take().expect("the racer started");
    task.await.unwrap().unwrap();
    let after: i64 =
        sqlx::query_scalar("SELECT id FROM policy_rule_audit WHERE changed_by = 'racer'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(
        after > written.audit_row,
        "{after} then {}",
        written.audit_row
    );
}

/// The unique index is what spends a packet when both asks read "not
/// written yet": the later one waits on the earlier one's row, is refused,
/// and leaves neither a rule nor an audit row of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_packet_another_writer_has_spent_meanwhile_writes_nothing() {
    let db = TestDb::new().await;
    let policy = PgPolicy::new(db.pool.clone());
    let rule = PolicyRule::new("month-closer", Resource::ledger(), Action::Read, Scope::All);
    let mut earlier = db.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO policy_rule_audit (kind, target_id, changed_by, packet_id) \
         VALUES ('rule.upsert', 'elsewhere', 'emp-1', 'p-1')",
    )
    .execute(&mut *earlier)
    .await
    .unwrap();
    let allow = |_: Option<&PolicyRule>| Ok(());
    let later = policy.write_for_packet("p-1", "emp-1", &[], JudgedWrite::Rule(&rule, &allow));
    let commits = async {
        // Commit only once the later write is waiting on this row.
        someone_waits(&db).await;
        earlier.commit().await.unwrap();
    };
    let (later, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        tokio::join!(later, commits)
    })
    .await
    .expect("the later write waits and is then answered");
    assert!(matches!(later, Err(PolicyError::Conflict(_))), "{later:?}");
    assert_eq!(policy.rule_for(&rule.id).await.unwrap(), None);
    let done = policy.written_for_packet("p-1").await.unwrap();
    assert_eq!(done.map(|w| w.after), Some(serde_json::Value::Null));
}
