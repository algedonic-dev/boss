//! The days a scheduled rule is still owed (backlog 14d4b4ca) read the
//! same on both adapters. The schedule runner's own tests ask
//! `InMemoryOwed`; production is answered by `PgOwedFirings`. Each case
//! states its answer and holds both to it. Instants are whole seconds, so
//! Postgres's microseconds and the double's nanoseconds compare equal.

use boss_dispatcher::rules::owed_firings::{InMemoryOwed, Owed, OwedFirings, PgOwedFirings};
use chrono::{DateTime, Duration, TimeZone, Utc};

boss_testing::adapters_agree! {
    adapters {
        in_memory => (InMemoryOwed::default(), ()),
        postgres => {
            let db = boss_testing::TestDb::new().await;
            (PgOwedFirings::new(db.pool.clone()), db)
        },
    }
    cases {
        a_day_is_owed_once_under_its_first_bound,
        days_are_read_oldest_first_and_rules_in_byte_order,
        an_owed_day_is_settled_by_one_caller,
        a_lost_day_says_when_and_why_until_it_is_pruned,
        a_lost_day_that_comes_round_again_is_owed_anew,
    }
}

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(Utc::now().timestamp(), 0).unwrap()
}

fn owed(rule: &str, day: &str, owed_since: DateTime<Utc>) -> Owed {
    Owed {
        rule: rule.into(),
        day: day.parse().unwrap(),
        owed_since,
        reason: "its `when` guard: the jobs API did not answer".into(),
        lost_at: None,
    }
}

async fn a_day_is_owed_once_under_its_first_bound<S: OwedFirings>(store: &S, adapter: &str) {
    let first = owed("weekly", "2026-12-21", now());
    store.owe(&first).await.unwrap();
    let again = owed("weekly", "2026-12-21", now() + Duration::hours(5));
    store.owe(&again).await.unwrap();
    assert_eq!(store.load().await.unwrap(), [first], "{adapter}");
}

async fn days_are_read_oldest_first_and_rules_in_byte_order<S: OwedFirings>(
    store: &S,
    adapter: &str,
) {
    let rows = [
        owed("weekly", "2026-12-20", now()),
        owed("a-z", "2026-12-21", now()),
        owed("ab", "2026-12-21", now()),
    ];
    for row in rows.iter().rev() {
        store.owe(row).await.unwrap();
    }
    assert_eq!(store.load().await.unwrap(), rows, "{adapter}");
}

async fn an_owed_day_is_settled_by_one_caller<S: OwedFirings>(store: &S, adapter: &str) {
    let row = owed("weekly", "2026-12-21", now());
    let other = owed("weekly", "2026-12-14", now());
    store.owe(&row).await.unwrap();
    store.owe(&other).await.unwrap();
    assert!(store.settle(&row.rule, row.day).await.unwrap(), "{adapter}");
    assert!(
        !store.settle(&row.rule, row.day).await.unwrap(),
        "{adapter}"
    );
    assert_eq!(store.load().await.unwrap(), [other], "{adapter}");
}

async fn a_lost_day_says_when_and_why_until_it_is_pruned<S: OwedFirings>(store: &S, adapter: &str) {
    let ancient = Owed {
        lost_at: Some(now() - Duration::days(400)),
        ..owed("weekly", "2025-11-17", now() - Duration::days(401))
    };
    let lost = Owed {
        lost_at: Some(now()),
        reason: "its `when` guard: still no answer".into(),
        ..owed("weekly", "2026-12-21", now() - Duration::hours(24))
    };
    for row in [&ancient, &lost] {
        store.owe(row).await.unwrap();
        store.lose(row).await.unwrap();
    }
    assert_eq!(store.load().await.unwrap(), [lost], "{adapter}");
}

/// A clock reset brings the same day round.
async fn a_lost_day_that_comes_round_again_is_owed_anew<S: OwedFirings>(store: &S, adapter: &str) {
    let lost = Owed {
        lost_at: Some(now()),
        ..owed("weekly", "2026-12-21", now() - Duration::hours(24))
    };
    store.owe(&lost).await.unwrap();
    store.lose(&lost).await.unwrap();
    let anew = owed("weekly", "2026-12-21", now());
    store.owe(&anew).await.unwrap();
    assert_eq!(store.load().await.unwrap(), [anew], "{adapter}");
}
