//! A saved Job View filtering on priority finds a packet older than the
//! scan ceiling (backlog 9ca42fe5, design 67f17da0 D6; review 9af22dac
//! F3).
//!
//! WHY. The resolver reads the newest `SCAN_CEILING` rows of a source
//! and evaluates the whole filter on them; a term it can push into SQL
//! narrows those rows BEFORE the cap. Car 2b-2b-2c's first form stopped
//! pushing `priority` when the column became a SMALLINT, and the review
//! measured the cost: with one urgent packet behind 5,000 newer
//! Standard ones, `priority = "urgent"` answered zero matches (and
//! `truncated`) where it had answered one. That car kept the TEXT word
//! beside the number for this one reader. A View now reads the number
//! (D7): text compared with it becomes the numbers it names, which push
//! as bounds, so a View saved with an old word reaches the rows it
//! reached before, and a band's name and a number reach theirs.

use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::TestDb;
use boss_views::port::{ViewResolver, ViewsRepo};
use boss_views::query::SCAN_CEILING;
use boss_views::types::{ViewInput, ViewLayout, ViewSource, Visibility};
use std::sync::Arc;

fn ops() -> User {
    User {
        id: "emp-ops".to_string(),
        role: "ops".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pressing_packet_behind_five_thousand_newer_ones_is_found() {
    let db = TestDb::new().await;
    let pool = &db.pool;

    // The older urgent packet, then SCAN_CEILING newer Standard ones:
    // 5,001 rows, the one that matches outside the newest 5,000.
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, priority, \
         status, opened_on, created_at) \
         VALUES (gen_random_uuid(), 'ad-hoc', 'custom', 's', 'the older urgent one', \
                 'emp-ops', 'urgent', 'open', CURRENT_DATE, NOW() - INTERVAL '1 day')",
    )
    .execute(pool)
    .await
    .expect("the older urgent packet");
    // A High one, a number no old word names: its word column says
    // `standard`, so no filter on the word could ask for it.
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, priority, \
         priority_number, status, opened_on, created_at) \
         VALUES (gen_random_uuid(), 'ad-hoc', 'custom', 's', 'the older high one', \
                 'emp-ops', 'standard', 500, 'open', CURRENT_DATE, NOW() - INTERVAL '1 day')",
    )
    .execute(pool)
    .await
    .expect("the older high packet");
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, priority, \
         status, opened_on, created_at) \
         SELECT gen_random_uuid(), 'ad-hoc', 'custom', 's', 'newer ' || i, 'emp-ops', \
                'standard', 'open', CURRENT_DATE, NOW() \
           FROM generate_series(1, $1::bigint) AS i",
    )
    .bind(SCAN_CEILING)
    .execute(pool)
    .await
    .expect("the newer Standard packets");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(pool)
        .await
        .expect("count");
    assert_eq!(rows, SCAN_CEILING + 2, "the fixture is past the ceiling");

    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ops", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let who = ops();
    let resolve = |filter: &'static str| {
        let (pool, policy, who) = (pool.clone(), policy.clone(), who.clone());
        async move {
            let repo = boss_views::PgViewsRepo::new(pool.clone());
            let view = repo
                .create(
                    &who.id,
                    &ViewInput {
                        title: "urgent work".into(),
                        source: ViewSource::Jobs,
                        filter: filter.into(),
                        columns: vec![],
                        layout: ViewLayout::Table,
                        visibility: Visibility::Private,
                    },
                )
                .await
                .expect("view creates");
            boss_views::PgViewResolver::new(pool, policy)
                .resolve(&view, &who, 50)
                .await
                .expect("resolve succeeds")
        }
    };

    let urgent = resolve("priority = \"urgent\"").await;
    assert_eq!(urgent.matched, 1, "the older urgent packet is found");
    assert_eq!(urgent.pushed_down, 2, "both bounds narrow before the cap");
    assert!(!urgent.truncated, "one candidate scanned, not the ceiling");
    assert_eq!(urgent.rows[0]["priority"], 800, "{:?}", urgent.rows);
    assert_eq!(urgent.rows[0]["title"], "the older urgent one");

    for filter in [
        "priority = \"high\"",
        "priority = 500",
        "priority >= 400 AND priority < 800",
        "priority != \"standard\" AND priority <= 500",
    ] {
        let high = resolve(filter).await;
        assert_eq!(high.matched, 1, "{filter}: {:?}", high.rows);
        assert!(!high.truncated, "{filter}");
        assert_eq!(high.rows[0]["title"], "the older high one", "{filter}");
        assert_eq!(high.rows[0]["priority"], 500, "{filter}");
    }

    // The residual still runs on the served row: a second term the
    // pushdown leaves to it narrows the one candidate to none.
    let none = resolve("priority = \"urgent\" AND title = \"another\"").await;
    assert_eq!(none.matched, 0);
}
