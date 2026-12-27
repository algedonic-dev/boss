use boss_jobs::cadence::{CadenceRepository, InMemoryCadence, NewFiring};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

async fn contract(repo: &dyn CadenceRepository) {
    let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
    let mut originals = Vec::new();
    for (id, stamp) in [
        ("history-a", "2026-10-16T00:00:00.000001Z"),
        ("history-c", "2026-10-16T00:00:00.000002Z"),
        ("history-b", "2026-10-16T00:00:00.000002Z"),
    ] {
        let row = NewFiring {
            firing_id: id.into(),
            rule_name: "history-fixture".into(),
            verb: "reconcile".into(),
            basis: "wall".into(),
            fired_at: at(stamp),
            detail: json!({"original":{"whole":[1,2,3],"id":id},"observations":{"gate_queue":{"state":"unknown"}}}),
        };
        assert!(repo.claim_firing(&row).await.unwrap());
        originals.push(row);
    }
    let mut unrelated = originals[0].clone();
    unrelated.firing_id = "history-unrelated".into();
    unrelated.fired_at = at("2026-10-16T00:00:02Z");
    unrelated.detail = json!({"observations":{"unrelated":{"state":"completed"}}});
    repo.claim_firing(&unrelated).await.unwrap();
    let first = repo
        .firing_history("history-fixture", Some("gate_queue"), None, 2)
        .await
        .unwrap();
    assert_eq!(first, vec![originals[1].clone(), originals[2].clone()]);
    let cursor = first.last().map(|f| (f.fired_at, f.firing_id.clone()));
    // A newly arriving newer row cannot shift an exclusive keyset page.
    let mut newer = originals[0].clone();
    newer.firing_id = "history-new".into();
    newer.fired_at = at("2026-10-16T00:00:01Z");
    repo.claim_firing(&newer).await.unwrap();
    let next = repo
        .firing_history("history-fixture", Some("gate_queue"), cursor, 2)
        .await
        .unwrap();
    assert_eq!(next, vec![originals[0].clone()]);
    assert!(
        repo.firing_history(
            "history-fixture",
            Some("gate_queue"),
            Some((next[0].fired_at, next[0].firing_id.clone())),
            2
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        repo.firing_history("history-fixture", None, None, 0)
            .await
            .is_err()
    );
    assert!(
        repo.firing_history("history-fixture", None, None, 501)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn memory_preserves_original_history_and_exclusive_order() {
    contract(&InMemoryCadence::new(vec![])).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_preserves_original_history_and_exclusive_order() {
    let db = boss_testing::TestDb::new().await;
    contract(&boss_jobs::cadence::PgCadence::new(db.pool.clone())).await;
}

/// Every row of `rule` that carries `key`, read a page at a time with the
/// cursor each page ends on. Pages stop at the first short one, as the
/// supervision reader's do.
async fn walk(
    repo: &dyn CadenceRepository,
    rule: &str,
    key: Option<&str>,
    page: usize,
) -> Vec<NewFiring> {
    let mut all: Vec<NewFiring> = Vec::new();
    loop {
        let cursor = all.last().map(|f| (f.fired_at, f.firing_id.clone()));
        let rows = repo.firing_history(rule, key, cursor, page).await.unwrap();
        let short = rows.len() < page;
        all.extend(rows);
        if short {
            return all;
        }
    }
}

/// Five firings share each instant, their ids differ in the bytes a
/// locale reorders, and most rows do not carry the key asked for: a page
/// ends in the middle of a tie and the next begins there. Whatever the
/// page size, the walk is the one list, on both adapters.
async fn every_page_size_walks_the_same_rows(repo: &dyn CadenceRepository) {
    let base: DateTime<Utc> = "2026-10-16T00:00:00Z".parse().unwrap();
    let mut rows = Vec::new();
    for i in 0..120_i64 {
        let detail = match i % 8 {
            0 => json!({}),
            1 => json!({"observations": null}),
            2 => json!({"observations": ["gate_queue"]}),
            3 => json!({"observations": {"gate_queue": null}}),
            4 => json!({"observations": {"other": {"state": "completed"}}}),
            // Named, but not by a key: `?` alone would take both.
            5 => json!({"observations": "gate_queue"}),
            _ => json!({"observations": {"gate_queue": {"i": i}}}),
        };
        let mut row = NewFiring {
            firing_id: format!(
                "{}{i:03}",
                ["a-", "A-", "a_", "B", "\u{e9}"][(i % 5) as usize]
            ),
            rule_name: "walked".into(),
            verb: "reconcile".into(),
            basis: "wall".into(),
            fired_at: base + Duration::microseconds(i / 5),
            detail,
        };
        if i < 3 {
            row.detail = json!({"observations": {"rare": i}});
        }
        repo.claim_firing(&row).await.unwrap();
        rows.push(row.clone());
        row.firing_id.push_str("-other");
        row.rule_name = "not-walked".into();
        repo.claim_firing(&row).await.unwrap();
    }
    rows.sort_by(|a, b| (&b.fired_at, &b.firing_id).cmp(&(&a.fired_at, &a.firing_id)));
    for (key, count) in [
        (None, 120),
        (Some("gate_queue"), 45),
        // Only the three oldest rows: found after the whole history.
        (Some("rare"), 3),
        (Some("nobody"), 0),
    ] {
        let expected: Vec<NewFiring> = rows
            .iter()
            .filter(|row| {
                key.is_none_or(|key| {
                    row.detail["observations"]
                        .as_object()
                        .is_some_and(|named| named.contains_key(key))
                })
            })
            .cloned()
            .collect();
        assert_eq!(expected.len(), count, "case error for {key:?}");
        for page in [1, 7, 50, 500] {
            assert_eq!(
                walk(repo, "walked", key, page).await,
                expected,
                "{key:?} read {page} at a time"
            );
        }
    }
}

#[tokio::test]
async fn memory_walks_the_same_rows_at_every_page_size() {
    every_page_size_walks_the_same_rows(&InMemoryCadence::new(vec![])).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_walks_the_same_rows_at_every_page_size() {
    let db = boss_testing::TestDb::new().await;
    every_page_size_walks_the_same_rows(&boss_jobs::cadence::PgCadence::new(db.pool.clone())).await;
}

/// The rows a plan's scans of the firings took from the table, kept or
/// filtered away.
fn firings_read(plan: &Value) -> i64 {
    let own = if plan["Relation Name"] == "cadence_firings" {
        ["Actual Rows", "Rows Removed by Filter"]
            .iter()
            .map(|key| plan[key].as_f64().unwrap_or(0.0) as i64)
            .sum::<i64>()
            * plan["Actual Loops"].as_i64().unwrap_or(1)
    } else {
        0
    };
    own + plan["Plans"]
        .as_array()
        .map_or(0, |below| below.iter().map(firings_read).sum())
}

fn buffers(plan: &Value) -> i64 {
    ["Shared Hit Blocks", "Shared Read Blocks"]
        .iter()
        .map(|key| plan[key].as_i64().unwrap_or(0))
        .sum()
}

/// A page of the firings that carry a named observation costs about a
/// page, however long the rule has been firing (backlog aad6c5db).
/// Postgres cannot tell how many rows carry a key inside `detail` and
/// supposed one, so it took the rule's whole history, unpacked every
/// `detail` of it and sorted what was left: 0.96 to 1.35 s of every
/// `GET /api/yard/status` on 2026-12-27. The answer does not show that,
/// so this reads the plan of the statement the adapter itself prepared,
/// under the plan made for its values and the one made for any.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_keyed_page_does_not_read_the_rules_whole_history() {
    let db = boss_testing::TestDb::new().await;
    // One connection, so its prepared statements are the adapter's own.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    // 4000 firings of one rule among 8000 short ones of others, two to an
    // instant, each detail stored out of line; one in five has no key.
    sqlx::raw_sql(
        r#"INSERT INTO cadence_firings (firing_id, rule_name, verb, basis, fired_at, detail)
         SELECT 'plan-' || lpad(i::text, 6, '0'),
                CASE WHEN i % 3 = 0 THEN 'long' ELSE 'short-' || i % 3 END, 'reconcile', 'wall',
                TIMESTAMPTZ '2026-10-31 00:00:00Z' + (i / 6) * INTERVAL '1 minute',
                CASE WHEN i % 3 > 0 THEN '{}'::jsonb ELSE
                  jsonb_build_object('rc', 0, 'long',
                    (SELECT string_agg(md5(i || '-' || n), '') FROM generate_series(1, 200) n))
                  || CASE WHEN i % 5 = 0 THEN '{}'::jsonb
                     ELSE '{"observations":{"gate_queue":{"state":"completed"}}}'::jsonb END END
         FROM generate_series(1, 12000) AS i;
         ANALYZE cadence_firings;"#,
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
    let whole = buffers(
        &explain(
            "SELECT count(detail || '{}'::jsonb) FROM cadence_firings WHERE rule_name = 'long'",
        )
        .await,
    );
    assert!(
        whole > 8000,
        "case error: {whole} buffers, so no detail is stored out of line"
    );

    let repo = boss_jobs::cadence::PgCadence::new(pool.clone());
    let first = repo
        .firing_history("long", Some("gate_queue"), None, 50)
        .await
        .unwrap();
    assert_eq!(first.len(), 50);
    let name: String =
        sqlx::query_scalar("SELECT name::text FROM pg_prepared_statements WHERE statement LIKE $1")
            .bind("%FROM cadence_firings%LIMIT $4%")
            .fetch_one(&pool)
            .await
            .unwrap();
    let last = &first[49];
    let cursor = format!("'{}', '{}'", last.fired_at.to_rfc3339(), last.firing_id);
    for mode in ["force_custom_plan", "force_generic_plan"] {
        sqlx::raw_sql(&format!("SET plan_cache_mode = {mode}"))
            .execute(&pool)
            .await
            .unwrap();
        for before in ["NULL, NULL", cursor.as_str()] {
            let plan = explain(&format!(
                "EXECUTE \"{name}\"('long', {before}, 50, 'gate_queue')"
            ))
            .await;
            assert_eq!(plan["Actual Rows"].as_f64(), Some(50.0), "{plan}");
            let read = firings_read(&plan);
            assert!(
                (50..=400).contains(&read),
                "{mode} after ({before}) read {read} of the rule's 4000 firings: {plan}"
            );
            let touched = buffers(&plan);
            assert!(
                touched < whole / 4,
                "{mode} after ({before}) touched {touched} buffers, the whole history {whole}: {plan}"
            );
        }
    }

    // Should Postgres sort the whole history all the same, the key is
    // asked after the sort: only the details up to the page are unpacked.
    sqlx::raw_sql("SET plan_cache_mode = force_custom_plan; SET enable_incremental_sort = off")
        .execute(&pool)
        .await
        .unwrap();
    let sorted = explain(&format!(
        "EXECUTE \"{name}\"('long', NULL, NULL, 50, 'gate_queue')"
    ))
    .await;
    assert!(
        firings_read(&sorted) >= 4000,
        "case error: the history was not sorted whole: {sorted}"
    );
    let touched = buffers(&sorted);
    assert!(
        touched < whole / 4,
        "a sorted history was unpacked whole, {touched} buffers of {whole}: {sorted}"
    );
}
