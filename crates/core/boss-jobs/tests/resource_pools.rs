#[cfg(feature = "postgres")]
mod unmarked_stations;

use boss_core::actor::ActorId;
use boss_jobs::pools::{InMemoryPools, PgPools, PoolRegistry, PoolSpec, seed_pools};
use boss_jobs::{InMemoryStations, StationRegistry, StationSpec};
use chrono::{DateTime, Utc};
use serde_json::json;

fn pool(name: &str, version: i32) -> PoolSpec {
    serde_json::from_value(json!({
        "name":name,"version":version,"status":"active","unit":"slot",
        "kind":"flow","capacity":{"state":"unknown"},"department":null,
        "created_at":"2026-10-31T00:00:00Z"
    }))
    .expect("declaration")
}

async fn seed_contract(registry: &dyn PoolRegistry) {
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("platform-workflow-seed".into());
    let first = pool("robots:fable", 1);
    seed_pools(registry, std::slice::from_ref(&first), &actor, now, false)
        .await
        .expect("seed");
    seed_pools(registry, std::slice::from_ref(&first), &actor, now, false)
        .await
        .expect("repeat");
    let rows = registry.list_versions(&first.name).await.expect("versions");
    assert_eq!(rows.len(), 1, "repeat must not invent history");
    assert_eq!(
        serde_json::to_value(&rows[0]).expect("wire")["capacity"],
        json!({"state":"unknown"})
    );
    let mut changed = first.clone();
    changed.unit = "changed without a version".into();
    assert!(
        seed_pools(registry, &[changed], &actor, now, false)
            .await
            .is_err()
    );
    let mut second = pool(&first.name, 2);
    second.capacity =
        serde_json::from_value(json!({"state":"configured","amount":"0"})).expect("explicit zero");
    seed_pools(registry, &[second], &actor, now, false)
        .await
        .expect("version bump");
    let rows = registry.list_versions(&first.name).await.expect("history");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .filter(|p| p.status == boss_jobs::registry::WorkflowStatus::Active)
            .count(),
        1
    );
    assert!(
        registry.publish_declared(first, &actor, now).await.is_err(),
        "stale writer may not retire the newer version"
    );
}

/// The one station both adapters stand a judged write beside.
fn suite_desk() -> StationSpec {
    StationSpec {
        version: 1,
        ..StationSpec::draft(
            "suite-pool-desk",
            "The desk a pool write is judged beside",
            boss_jobs::StationKind::Group,
            boss_jobs::station_queue::StationPredicate {
                kind: Some("ship-a-change".into()),
                ..Default::default()
            },
            DateTime::<Utc>::UNIX_EPOCH,
        )
    }
}

async fn stand_the_desk(stations: &dyn StationRegistry) {
    let actor = ActorId::Automation("pools-door-test".into());
    stations
        .publish_declared(suite_desk(), &actor, DateTime::<Utc>::UNIX_EPOCH)
        .await
        .expect("stand the desk");
}

// One statement of the port contract, executed against both adapters.
// The adapter-specific tests below additionally inspect each event store.
boss_testing::adapters_agree! {
    adapters {
        in_memory => {
            let stations = InMemoryStations::new();
            stand_the_desk(&stations).await;
            (InMemoryPools::default().with_stations(&stations), ())
        },
        postgres => {
            let db = boss_testing::TestDb::new().await;
            sqlx::raw_sql(
                "CREATE COLLATION suite_pool_locale (provider = icu, locale = 'en-u-ka-shifted');
                 ALTER TABLE resource_pools ALTER COLUMN name TYPE text COLLATE suite_pool_locale;",
            )
            .execute(&db.pool)
            .await
            .expect("use a locale that puts collation-ab before collation-a-z");
            stand_the_desk(&boss_jobs::PgStations::new(db.pool.clone())).await;
            (PgPools::new(db.pool.clone()), db)
        },
    }
    cases {
        both_adapters_preserve_the_declared_seed_contract,
        both_adapters_publish_and_retire_through_the_live_door,
        both_adapters_hold_a_signed_publish_to_its_baseline_inside_the_write,
        active_pools_are_ordered_by_name_bytes,
        a_judged_pool_write_is_shown_what_it_changes_and_a_refusal_writes_nothing,
    }
}

/// Backlog 2e49ef93: the door's writes ask their judge from inside the
/// write, so it is handed the pools before and after and the stations that
/// stand there. A refusal is a `Conflict` naming the pool and why.
async fn a_judged_pool_write_is_shown_what_it_changes_and_a_refusal_writes_nothing<
    R: PoolRegistry,
>(
    registry: &R,
    adapter: &str,
) {
    use boss_jobs::pools::PoolError;
    use boss_jobs::registry::WorkflowStatus::{Active, Retired};
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("pools-door-test".into());
    let live = |pools: &[PoolSpec]| {
        pools
            .iter()
            .find(|p| p.name == "robots:door")
            .map(|p| p.version)
    };
    let judge = |leaves: Option<i32>| {
        move |before: &[PoolSpec], after: &[PoolSpec], stations: &[StationSpec]| {
            assert_eq!(live(before), Some(1));
            assert_eq!(live(after), leaves);
            assert!(stations.iter().any(|s| s.name == "suite-pool-desk"));
            Err("a desk with no pool".to_string())
        }
    };
    let refused = |refusal: Option<PoolError>| match refusal {
        Some(PoolError::Conflict(why)) => assert!(
            why.contains("pool robots:door") && why.contains("a desk with no pool"),
            "{adapter}: {why}"
        ),
        other => panic!("{adapter}: a judged refusal is a conflict: {other:?}"),
    };
    registry
        .publish_declared(pool("robots:door", 1), &actor, now)
        .await
        .expect("v1");
    refused(
        registry
            .publish_judged(pool("robots:door", 2), None, &actor, now, &judge(Some(2)))
            .await
            .err(),
    );
    refused(
        registry
            .retire_judged("robots:door", &actor, now, &judge(None))
            .await
            .err(),
    );
    let lineage = async || {
        registry
            .list_versions("robots:door")
            .await
            .expect("lineage")
            .iter()
            .map(|p| (p.version, p.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(lineage().await, [(1, Active)], "{adapter}: nothing written");

    let agree =
        |_: &[PoolSpec], _: &[PoolSpec], _: &[StationSpec]| -> Result<(), String> { Ok(()) };
    registry
        .publish_judged(pool("robots:door", 2), Some(1), &actor, now, &agree)
        .await
        .expect("a judge that agrees lets it land");
    registry
        .retire_judged("robots:door", &actor, now, &agree)
        .await
        .expect("and leave");
    assert_eq!(lineage().await, [(1, Retired), (2, Retired)], "{adapter}");
}

/// A peer's write begun while a judge runs, on a thread of its own. The
/// answer is whether it landed before the judge did, and its end.
fn begun(
    write: impl std::future::Future<Output = ()> + Send + 'static,
) -> (bool, std::sync::mpsc::Receiver<()>) {
    let (landed, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(write);
        let _ = landed.send(());
    });
    let early = end
        .recv_timeout(std::time::Duration::from_millis(200))
        .is_ok();
    (early, end)
}

/// Review 8e146810, F1: each in-memory registry holds the other still
/// through a judged write, as the Postgres pair does by its table locks.
/// Read before the write's own lock, the peer could change after the judge
/// was shown it. All four judged writes, each with a peer's write begun
/// inside its judge.
#[tokio::test]
async fn the_in_memory_pair_hold_each_other_still_through_a_judged_write() {
    use std::sync::{Arc, Mutex};
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = || ActorId::Automation("pools-door-test".into());
    let pools = InMemoryPools::default();
    let stations = Arc::new(InMemoryStations::new().with_pools(&pools));
    let pools = Arc::new(pools.with_stations(&stations));
    let desk = |version| StationSpec {
        version,
        ..suite_desk()
    };
    pools
        .publish_declared(pool("robots:door", 1), &actor(), now)
        .await
        .expect("v1");
    stations
        .create_draft(desk(1), &actor(), now)
        .await
        .expect("draft");

    let peer = Mutex::new(None);
    let a_pool_write = |version| {
        let (pools, actor) = (pools.clone(), actor());
        *peer.lock().unwrap() = Some(begun(async move {
            let next = pool("robots:peer", version);
            pools.publish_declared(next, &actor, now).await.unwrap();
        }));
        Ok(())
    };
    let a_station_write = |version| {
        let (stations, actor) = (stations.clone(), actor());
        *peer.lock().unwrap() = Some(begun(async move {
            let mut next = suite_desk();
            next.name = "suite-peer-desk".into();
            next.version = version;
            stations.publish_declared(next, &actor, now).await.unwrap();
        }));
        Ok(())
    };
    let waited = |write: &str| {
        let (early, end) = peer.lock().unwrap().take().expect("the judge was asked");
        assert!(!early, "{write}: the peer changed under the judge");
        end.recv_timeout(std::time::Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("{write}: the peer's write never landed after it"));
    };

    stations
        .publish_draft_judged("suite-pool-desk", 1, &actor(), now, &|_, _, _| {
            a_pool_write(1)
        })
        .await
        .expect("publish the station");
    waited("a station publish");
    pools
        .publish_judged(
            pool("robots:door", 2),
            Some(1),
            &actor(),
            now,
            &|_, _, _| a_station_write(1),
        )
        .await
        .expect("publish the pool");
    waited("a pool publish");
    pools
        .retire_judged("robots:door", &actor(), now, &|_, _, _| a_station_write(2))
        .await
        .expect("retire the pool");
    waited("a pool retirement");
    stations
        .retire_judged("suite-pool-desk", &actor(), now, &|_, _, _| a_pool_write(2))
        .await
        .expect("retire the station");
    waited("a station retirement");
}

/// Review 8e146810, F1: bound to no peer, a judged write is refused and
/// names the binding it lacks; it never judges against an empty registry.
/// The unjudged writes ask for no peer.
#[tokio::test]
async fn an_unbound_in_memory_registry_judges_nothing_and_says_what_it_lacks() {
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("pools-door-test".into());
    let (stations, pools) = (InMemoryStations::new(), InMemoryPools::default());
    stations
        .create_draft(suite_desk(), &actor, now)
        .await
        .expect("draft");
    pools
        .publish_declared(pool("robots:door", 1), &actor, now)
        .await
        .expect("v1");
    let mut said = Vec::new();
    said.extend(
        stations
            .publish_draft_judged("suite-pool-desk", 1, &actor, now, &|_, _, _| Ok(()))
            .await
            .map(drop)
            .map_err(|e| e.to_string())
            .err(),
    );
    stations
        .publish("suite-pool-desk", &actor, now)
        .await
        .expect("unjudged");
    said.extend(
        stations
            .retire_judged("suite-pool-desk", &actor, now, &|_, _, _| Ok(()))
            .await
            .map_err(|e| e.to_string())
            .err(),
    );
    said.extend(
        pools
            .publish_judged(pool("robots:door", 2), None, &actor, now, &|_, _, _| Ok(()))
            .await
            .map(drop)
            .map_err(|e| e.to_string())
            .err(),
    );
    said.extend(
        pools
            .retire_judged("robots:door", &actor, now, &|_, _, _| Ok(()))
            .await
            .map(drop)
            .map_err(|e| e.to_string())
            .err(),
    );
    let lacks = [
        "InMemoryStations::with_pools",
        "InMemoryStations::with_pools",
        "InMemoryPools::with_stations",
        "InMemoryPools::with_stations",
    ];
    assert_eq!(said.len(), lacks.len(), "{said:?}");
    for (why, lack) in said.iter().zip(lacks) {
        assert!(why.contains(lack), "{why}");
    }
    assert_eq!(stations.list_active().await.unwrap().len(), 1);
    assert_eq!(pools.list_active().await.unwrap()[0].version, 1);
}

async fn active_pools_are_ordered_by_name_bytes<R: PoolRegistry>(registry: &R, adapter: &str) {
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("pools-door-test".into());
    let expected = ["robots:collation-a-z", "robots:collation-ab"];
    for name in expected.into_iter().rev() {
        registry
            .publish_declared(pool(name, 1), &actor, now)
            .await
            .expect("publish a test pool");
    }
    let actual: Vec<String> = registry
        .list_active()
        .await
        .expect("list active pools")
        .into_iter()
        .map(|row| row.name)
        .filter(|name| name.starts_with("robots:collation-"))
        .collect();
    assert_eq!(actual, expected, "{adapter}");
}

/// Review R1 of car 4019ba69 (2026-11-08): a publish signed over live
/// v1 whose lineage has since gained v2 is refused by the WRITE, naming
/// both versions, and writes nothing — the version floor alone would
/// have taken v3 over a v2 nobody approved. Over the version that is
/// newest it lands; the floor still applies beneath it.
async fn both_adapters_hold_a_signed_publish_to_its_baseline_inside_the_write<R: PoolRegistry>(
    registry: &R,
    adapter: &str,
) {
    use boss_jobs::registry::WorkflowStatus::{Active, Retired};
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("pools-door-test".into());
    registry
        .publish_declared(pool("robots:door", 1), &actor, now)
        .await
        .expect("v1");
    // The baseline the approval was signed over is v1; another publisher
    // lands v2 before the signed write reaches the registry.
    registry
        .publish_declared(pool("robots:door", 2), &actor, now)
        .await
        .expect("v2 from another publisher");
    let refused = registry
        .publish_over(pool("robots:door", 3), 1, &actor, now)
        .await
        .expect_err("a moved baseline is refused by the write");
    let text = refused.to_string();
    assert!(
        text.contains("v1") && text.contains("v2"),
        "{adapter}: names the signed and the live version: {text}"
    );
    let rows = registry
        .list_versions("robots:door")
        .await
        .expect("lineage");
    assert_eq!(
        rows.iter()
            .map(|p| (p.version, p.status))
            .collect::<Vec<_>>(),
        vec![(1, Retired), (2, Active)],
        "{adapter}: the refusal wrote nothing — v2 active, no v3"
    );
    registry
        .publish_over(pool("robots:door", 3), 2, &actor, now)
        .await
        .expect("over the version that is live, the signed row lands");
    assert!(
        registry
            .publish_over(pool("robots:door", 3), 3, &actor, now)
            .await
            .is_err(),
        "{adapter}: the version floor holds beneath the baseline"
    );
    let rows = registry
        .list_versions("robots:door")
        .await
        .expect("lineage");
    assert_eq!(
        rows.iter()
            .map(|p| (p.version, p.status))
            .collect::<Vec<_>>(),
        vec![(1, Retired), (2, Retired), (3, Active)],
        "{adapter}"
    );
}

async fn both_adapters_preserve_the_declared_seed_contract<R: PoolRegistry>(
    registry: &R,
    _adapter: &str,
) {
    seed_contract(registry).await;
}

/// The live pools door's registry half (backlog f399458f): a publish
/// bumps the lineage and retires the incumbent, a retire takes the
/// active version out of service and answers the row it retired, and a
/// name with nothing active answers None and writes nothing. The tree
/// file and the live row must be able to agree, so the version is the
/// author's, never minted here.
async fn both_adapters_publish_and_retire_through_the_live_door<R: PoolRegistry>(
    registry: &R,
    adapter: &str,
) {
    use boss_jobs::registry::WorkflowStatus::{Active, Retired};
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let actor = ActorId::Automation("pools-door-test".into());
    registry
        .publish_declared(pool("robots:door", 1), &actor, now)
        .await
        .expect("v1");
    let mut second = pool("robots:door", 2);
    second.capacity =
        serde_json::from_value(json!({"state":"configured","amount":"6"})).expect("six");
    registry
        .publish_declared(second, &actor, now)
        .await
        .expect("v2 bumps the lineage");
    let rows = registry
        .list_versions("robots:door")
        .await
        .expect("lineage");
    assert_eq!(
        rows.iter()
            .map(|p| (p.version, p.status))
            .collect::<Vec<_>>(),
        vec![(1, Retired), (2, Active)],
        "{adapter}: oldest first, one active"
    );

    let retired = registry
        .retire("robots:door", &actor, now)
        .await
        .expect("retire")
        .expect("an active version was retired");
    assert_eq!((retired.version, retired.status), (2, Retired), "{adapter}");
    assert!(
        registry
            .list_active()
            .await
            .expect("active")
            .iter()
            .all(|p| p.name != "robots:door"),
        "{adapter}: a retired pool is not served as live"
    );
    let rows = registry
        .list_versions("robots:door")
        .await
        .expect("lineage");
    assert_eq!(
        rows.iter()
            .map(|p| (p.version, p.status))
            .collect::<Vec<_>>(),
        vec![(1, Retired), (2, Retired)],
        "{adapter}: retire is a status change, never a deletion"
    );
    assert!(
        registry
            .retire("robots:door", &actor, now)
            .await
            .expect("second retire")
            .is_none(),
        "{adapter}: nothing active, nothing retired"
    );
    assert!(
        registry
            .publish_declared(pool("robots:door", 2), &actor, now)
            .await
            .is_err(),
        "{adapter}: a retired version number is never reused"
    );
    registry
        .publish_declared(pool("robots:door", 3), &actor, now)
        .await
        .expect("a retired lineage republishes above its newest");
}

#[tokio::test]
async fn in_memory_pool_retire_records_one_fact_naming_the_row_it_retired() {
    let registry = InMemoryPools::default();
    both_adapters_publish_and_retire_through_the_live_door(&registry, "in-memory").await;
    let kinds: Vec<String> = registry
        .recorded_events()
        .expect("events")
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            boss_jobs::pools::PUBLISHED,
            boss_jobs::pools::PUBLISHED,
            boss_jobs::pools::RETIRED,
            boss_jobs::pools::PUBLISHED,
        ],
        "one fact per write, and the empty retire writes none"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_pool_retire_lands_its_fact_in_the_same_transaction() {
    let db = boss_testing::TestDb::new().await;
    let registry = PgPools::new(db.pool.clone());
    both_adapters_publish_and_retire_through_the_live_door(&registry, "postgres").await;
    let retired: Vec<(String, i32, String)> = sqlx::query_as(
        "SELECT payload->>'name', (payload->>'version')::INT, payload->>'status' \
         FROM event_outbox WHERE kind = 'jobs.pool.retired'",
    )
    .fetch_all(&db.pool)
    .await
    .expect("outbox");
    assert_eq!(
        retired,
        vec![("robots:door".to_string(), 2, "retired".to_string())]
    );
}

/// An account row that names an agent takes that agent's next claim
/// (backlog e97cb864), so a row that could not grant it, that lends the
/// account, or that gives the agent a second one is refused at publish.
#[test]
fn an_account_row_names_one_agent_it_can_grant() {
    use boss_jobs::pools::{authored_row, registry_change_failures, validate_account_draws};
    let row = |name: &str, change: serde_json::Value| {
        let mut row = json!({"name":name,"version":1,"status":"active","unit":"slot",
            "kind":"flow","shape":"capacity","capacity":{"state":"configured","amount":"3"},
            "draws":["agent-claude"]});
        for (key, value) in change.as_object().expect("object") {
            row[key] = value.clone();
        }
        row
    };
    let a = "account:anthropic:claude-a";
    let good = authored_row(&row(a, json!({}))).expect("publishable");
    assert_eq!(good.draws, ["agent-claude"]);
    for (name, change) in [
        ("robots:opus", json!({})),
        ("account:claude-a", json!({})),
        (a, json!({"capacity":{"state":"unknown"}})),
        (a, json!({"capacity":{"state":"configured","amount":"0"}})),
        (a, json!({"shape":"rate"})),
        (a, json!({"shape":null})),
        (a, json!({"unit":"USD/h"})),
        (a, json!({"draws":["agent-claude","agent-claude-b"]})),
        (a, json!({"draws":["agent-claude","agent-claude"]})),
        (a, json!({"draws":["claude@algedonic.dev"]})),
    ] {
        let refused = authored_row(&row(name, change.clone()))
            .expect_err("a row that cannot grant its agent a slot")
            .to_string();
        assert!(refused.contains("account"), "{name} {change}: {refused}");
    }
    // A row naming nobody is an account no claim draws yet: publishable
    // with its capacity still unknown.
    let mut idle = row(a, json!({"capacity":{"state":"unknown"}}));
    idle.as_object_mut().expect("object").remove("draws");
    assert!(authored_row(&idle).expect("publishable").draws.is_empty());
    let mut second = good.clone();
    second.name = "account:anthropic:second".into();
    let both = [good.clone(), second.clone()];
    let failures = registry_change_failures(std::slice::from_ref(&good), &both, &[], &[]);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].contains("agent-claude"), "{failures:?}");
    second.status = boss_jobs::registry::WorkflowStatus::Retired;
    assert!(validate_account_draws(&[good, second]).is_empty());
}

/// One agent's second account is refused by the seed too when the first
/// is a LIVE row no tree file holds (backlog e97cb864, F1 of car
/// f06a32e4's review): the account rows go live through the pools door,
/// so a lint over the tree's files alone could not see them.
#[tokio::test]
async fn the_seed_refuses_a_second_account_for_an_agent_a_live_row_names() {
    let account = |name: &str, version: i32, draws: &[&str]| -> PoolSpec {
        serde_json::from_value(json!({"name":name,"version":version,"status":"active",
            "unit":"slot","kind":"flow","shape":"capacity",
            "capacity":{"state":"configured","amount":"3"},"draws":draws}))
        .expect("account row")
    };
    let registry = InMemoryPools::default();
    let registry: &dyn PoolRegistry = &registry;
    let actor = ActorId::Automation("platform-workflow-seed".into());
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let live = account("account:anthropic:live", 1, &["agent-claude"]);
    registry
        .publish_declared(live.clone(), &actor, now)
        .await
        .expect("the live door's row");
    let tree = account("account:anthropic:tree", 1, &["agent-claude"]);
    let beside = pool("robots:fable", 1);
    for dry_run in [true, false] {
        let refused = seed_pools(
            registry,
            &[beside.clone(), tree.clone()],
            &actor,
            now,
            dry_run,
        )
        .await
        .expect_err("two accounts for one agent")
        .to_string();
        for named in ["agent-claude", &live.name, &tree.name] {
            assert!(refused.contains(named), "{named}: {refused}");
        }
        assert_eq!(
            registry.list_active().await.expect("rows").len(),
            1,
            "a refused seed writes nothing"
        );
    }
    // The tree that takes the agent off the live row as it names the new
    // one leaves one account, and a row the live lineage moved past is not
    // published, so it names nobody.
    let off = account("account:anthropic:live", 2, &[]);
    seed_pools(registry, &[off, tree.clone()], &actor, now, false)
        .await
        .expect("one account when the seed ends");
    seed_pools(registry, &[live, tree], &actor, now, false)
        .await
        .expect("a superseded row is left to the live lineage");
}

/// The live door runs the seed's four cross-registry lints (a pool's
/// station, the station tree, every active protocol's bills) on the
/// registry before and after the change, and refuses only what the
/// change breaks (backlog f399458f).
#[test]
fn the_door_lint_names_only_what_a_change_breaks() {
    use boss_jobs::pools::registry_change_failures;
    let mut stationed = pool("robots:door", 1);
    stationed.station = Some("no-such-station".into());
    let failures = registry_change_failures(&[], std::slice::from_ref(&stationed), &[], &[]);
    assert!(
        failures.iter().any(|f| f.contains("no-such-station")),
        "{failures:?}"
    );
    // A failure the live registry already holds is not this change's.
    assert!(
        registry_change_failures(
            std::slice::from_ref(&stationed),
            std::slice::from_ref(&stationed),
            &[],
            &[]
        )
        .is_empty()
    );
    // Retiring a pool an active protocol's step bills is refused, naming
    // the protocol and the step.
    let workflow = boss_jobs::registry::WorkflowSpec::platform_seed(
        "bills-the-door",
        "Bills the door",
        "platform",
        vec!["custom".into()],
        vec![boss_jobs::registry::StepSpec {
            title: "work".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            resources: Some(serde_json::from_value(json!({"model":"door"})).expect("bill")),
            ..Default::default()
        }],
    );
    let live = [pool("robots:door", 1)];
    let failures = registry_change_failures(&live, &[], &[], std::slice::from_ref(&workflow));
    assert!(
        failures
            .iter()
            .any(|f| f.contains("bills-the-door") && f.contains("robots:door")),
        "{failures:?}"
    );
}

#[tokio::test]
async fn in_memory_pool_seed_is_versioned_idempotent_and_keeps_unknown_distinct_from_zero() {
    let registry = InMemoryPools::default();
    seed_contract(&registry).await;
    assert_eq!(
        registry.recorded_events().expect("events").len(),
        2,
        "one event per actual publish"
    );
}

#[test]
fn every_authored_resource_dimension_names_a_declared_pool() {
    let pools =
        boss_jobs::pools::load_pools(boss_jobs::pools::platform_pools_path()).expect("pool files");
    let step: boss_jobs::registry::StepSpec = serde_json::from_value(json!({
        "title":"work","kind":"task","ready_when":"true",
        "resources":{"model":"opus","vcpu":"8","ram_gb":"32","disk_gb":"70"}
    }))
    .expect("bill");
    boss_jobs::pools::validate_bill(step.resources.as_ref().expect("retained bill"), &pools)
        .expect("declared pools");
    let mut bad = step.resources.expect("bill");
    bad.model = Some("undeclared-model-class".into());
    assert!(
        boss_jobs::pools::validate_bill(&bad, &pools)
            .unwrap_err()
            .contains("robots:undeclared-model-class")
    );
    bad.model = None;
    bad.vcpu = Some((-1).into());
    assert!(boss_jobs::pools::validate_bill(&bad, &pools).is_err());
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_pool_seed_keeps_the_same_contract_and_outbox() {
    let db = boss_testing::TestDb::new().await;
    let registry = boss_jobs::pools::PgPools::new(db.pool.clone());
    seed_contract(&registry).await;
    let events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind = 'jobs.pool.published'")
            .fetch_one(&db.pool)
            .await
            .expect("outbox");
    assert_eq!(events, 2);
}

#[test]
fn pool_shapes_refuse_ambiguous_capacity_and_unowned_stock() {
    let base = serde_json::to_value(pool("vcpu", 1)).expect("wire");
    for capacity in [
        json!({"state":"unknown","amount":0}),
        json!({"state":"configured"}),
        json!({"state":"configured","amount":12}),
    ] {
        let mut bad = base.clone();
        bad["capacity"] = capacity;
        assert!(
            serde_json::from_value::<PoolSpec>(bad.clone()).is_err(),
            "must refuse {bad}"
        );
    }
    let mut stock = pool("disk:ci-workspaces", 1);
    stock.kind = boss_jobs::pools::PoolKind::Stock;
    assert!(stock.validate().is_err());
    stock.reclaimer = Some("infra/forge/reap-dead-ci-jobs.sh".into());
    stock.validate().expect("named stock owner");
    // reclaimer_kind is a packet kind on a stock, never a path and never
    // on a flow (backlog 5ece507d).
    stock.reclaimer_kind = Some("maintenance-reap-ci-jobs".into());
    stock
        .validate()
        .expect("a stock names the kind its reclaimer files");
    for bad in ["", "infra/forge/reap-dead-ci-jobs.sh", "Maintenance"] {
        stock.reclaimer_kind = Some(bad.into());
        assert!(stock.validate().is_err(), "must refuse kind {bad:?}");
    }
    stock.reclaimer_kind = None;
    let mut flow = pool("vcpu", 1);
    flow.reclaimer_kind = Some("maintenance-reap-ci-jobs".into());
    assert!(flow.validate().is_err(), "a flow returns nothing");
    stock.department = Some("it".into());
    assert!(
        stock.validate().is_err(),
        "department dimension is reserved, not activated"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_failed_pool_outbox_write_rolls_back_the_version_and_retirement() {
    let db = boss_testing::TestDb::new().await;
    let registry = boss_jobs::pools::PgPools::new(db.pool.clone());
    let actor = ActorId::Automation("platform-workflow-seed".into());
    registry
        .publish_declared(pool("vcpu", 1), &actor, DateTime::<Utc>::UNIX_EPOCH)
        .await
        .expect("v1");
    sqlx::raw_sql("CREATE FUNCTION reject_pool_outbox() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.pool.published' THEN RAISE EXCEPTION 'own pool outbox control'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_pool_outbox BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION reject_pool_outbox();").execute(&db.pool).await.expect("own isolated failure seam");
    let error = registry
        .publish_declared(pool("vcpu", 2), &actor, DateTime::<Utc>::UNIX_EPOCH)
        .await
        .expect_err("outbox refuses");
    assert!(error.to_string().contains("own pool outbox control"));
    let rows = registry
        .list_versions("vcpu")
        .await
        .expect("read after rollback");
    assert_eq!(rows.len(), 1, "v2 must roll back");
    assert_eq!(
        rows[0].status,
        boss_jobs::registry::WorkflowStatus::Active,
        "v1 retirement must roll back too"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind='jobs.pool.published'")
            .fetch_one(&db.pool)
            .await
            .expect("facts");
    assert_eq!(count, 1, "no fact for refused v2");
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn the_actual_seed_binary_publishes_the_declared_pool_bundle_once() {
    let db = boss_testing::TestDb::new().await;
    let scratch = boss_testing::scratch_dir("resource-pool-seed-binary");
    let file = scratch.join("workflow.toml");
    boss_testing::write_file(
        &file,
        r#"
[[workflow]]
kind="resources-seed-test"
label="Resource seed test"
category="test"
subject_kinds=["custom"]
[[workflow.step]]
title="start"
kind="trigger"
ready_when="true"
resources={model="opus",vcpu=8,ram_gb=32,disk_gb=70}
[[workflow.step]]
title="done"
kind="outcome"
ready_when="steps.start.done"
terminal={outcome="done"}
"#,
    );
    let stations = unmarked_stations::unmarked_stations(&scratch);
    let declared =
        boss_jobs::pools::load_pools(boss_jobs::pools::platform_pools_path()).expect("bundle");
    for _ in 0..2 {
        let output =
            tokio::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
                .env("BOSS_POSTGRES_URL", db.url())
                .arg("--seed-path")
                .arg(&file)
                .arg("--pools-path")
                .arg(boss_jobs::pools::platform_pools_path())
                // The real pool bundle names real stations
                // (`disk:ci-workspaces` → `forge-ci`), and the seed's
                // pool-station lint refuses a station the run did not
                // load. `--seed-path` is a file here, so no station
                // bundle sits beside it: pair the real pools with the
                // real stations.
                .arg("--stations-path")
                .arg(&stations)
                // And the real stations name real automatons, which the
                // seed refuses unless a registered automation answers to
                // each (backlog d0cf2cdc): pair them with the real
                // automations bundle.
                .arg("--automations-path")
                .arg(boss_jobs::agents::automations::platform_automations_path())
                .output()
                .await
                .expect("actual seed executable");
        print!("{}", String::from_utf8_lossy(&output.stdout));
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "seed exit {:?}",
            output.status.code()
        );
    }
    let registry = boss_jobs::pools::PgPools::new(db.pool.clone());
    let actual = registry.list_active().await.expect("actual active rows");
    assert_eq!(actual.len(), declared.len());
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind='jobs.pool.published'")
            .fetch_one(&db.pool)
            .await
            .expect("copied publish facts");
    assert_eq!(
        count,
        declared.len() as i64,
        "second seed publishes no duplicate fact"
    );
    for wanted in declared {
        let found = actual
            .iter()
            .find(|p| p.name == wanted.name)
            .expect("declared row");
        assert_eq!(found.capacity, wanted.capacity);
        assert_eq!(found.version, wanted.version);
    }
}

/// The words that open the seed's verdict when bundles did not seed
/// after writes began. infra/oss-quickstart/init.sh quotes them to tell
/// that verdict from a whole-run refusal that wrote nothing (review
/// f1fe4d25 B1), so the test below holds both copies to this one.
#[cfg(feature = "postgres")]
const NOT_SEEDED_VERDICT: &str = "bundle(s) NOT SEEDED";

/// Backlog 07ed1269: one refused bundle must not leave every LATER
/// bundle unseeded behind it. The pools bundle is seeded first; a pool
/// row edited without a version bump is a correct refusal, and until
/// this car the binary returned on it, so every bundle after it was
/// never published and the quickstart's init (which warns and carries
/// on) came up with those rows missing. Now an independent bundle — the
/// cadence rules here — is still seeded, and the run exits nonzero
/// naming the refused one.
///
/// But NOT the bundles judged against the pools (review f1fe4d25 B2):
/// the workflow bundle's step bill names `vcpu`, a NEW pool in
/// the refused bundle, which `seed_bundle` withholds whole. Publishing
/// the workflow anyway would admit a protocol whose every claim is
/// refused (pools.rs, "the pools' `models` go live before a bill that
/// reads them"), so it is withheld and named as withheld.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_pool_bundle_withholds_its_dependents_and_seeds_the_rest() {
    let db = boss_testing::TestDb::new().await;
    let actor = ActorId::Automation("platform-workflow-seed".into());
    PgPools::new(db.pool.clone())
        .publish_declared(
            pool("fixture:refused", 1),
            &actor,
            DateTime::<Utc>::UNIX_EPOCH,
        )
        .await
        .expect("the live v1 the bundle will disagree with");
    let scratch = boss_testing::scratch_dir("seed-carries-on-past-a-refusal");
    let workflow = scratch.join("workflow.toml");
    boss_testing::write_file(
        &workflow,
        r#"
[[workflow]]
kind="billed-against-a-refused-pool"
label="Billed against a refused pool"
category="test"
subject_kinds=["custom"]
[[workflow.step]]
title="start"
kind="trigger"
ready_when="true"
resources={vcpu=1}
[[workflow.step]]
title="done"
kind="outcome"
ready_when="steps.start.done"
terminal={outcome="done"}
"#,
    );
    let pools = scratch.join("pools");
    boss_testing::create_dir(&pools);
    boss_testing::write_file(
        &pools.join("fixture+refused.toml"),
        "[[pool]]\nname='fixture:refused'\nversion=1\nstatus='active'\n\
         unit='changed without a version'\nkind='flow'\ncapacity={state='unknown'}\n",
    );
    boss_testing::write_file(
        &pools.join("vcpu.toml"),
        "[[pool]]\nname='vcpu'\nversion=1\nstatus='active'\n\
         unit='slot'\nkind='flow'\ncapacity={state='unknown'}\n",
    );
    let cadence = scratch.join("cadence");
    boss_testing::create_dir(&cadence);
    boss_testing::write_file(
        &cadence.join("fixture-after-a-refusal.toml"),
        "[[cadence_rule]]\nname='fixture-after-a-refusal'\nversion=1\nstatus='active'\n\
         verb='run'\nbasis='clock'\nat_times=['06:05']\n",
    );
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
        .env("BOSS_POSTGRES_URL", db.url())
        .arg("--seed-path")
        .arg(&workflow)
        .arg("--pools-path")
        .arg(&pools)
        .arg("--cadence-path")
        .arg(&cadence)
        .output()
        .await
        .expect("actual seed executable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    print!("{stdout}");
    eprint!("{stderr}");
    assert!(
        !output.status.success(),
        "a refused bundle is a failed seed: {stderr}"
    );
    assert!(
        stderr.contains("fixture:refused") && stderr.contains("[pools]"),
        "the verdict names the refused bundle and its row: {stderr}"
    );
    assert!(
        stderr.contains("[workflows]") && stderr.contains("WITHHELD because [pools]"),
        "the verdict names the workflow bundle as withheld, and why: {stderr}"
    );
    assert!(
        stderr.contains(NOT_SEEDED_VERDICT),
        "the verdict opens with the words init.sh quotes: {stderr}"
    );
    let init =
        std::fs::read_to_string(boss_testing::repo_root().join("infra/oss-quickstart/init.sh"))
            .expect("init.sh");
    assert!(
        init.contains(NOT_SEEDED_VERDICT),
        "init.sh tells this verdict from a whole-run refusal by quoting its words"
    );
    let billed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflows \
         WHERE kind='billed-against-a-refused-pool' AND status='active'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("workflow rows");
    assert_eq!(
        billed, 0,
        "a bill naming a pool the refused bundle withheld is not published"
    );
    let carried_on: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cadence_rules \
         WHERE name='fixture-after-a-refusal' AND status='active'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("cadence rows");
    assert_eq!(
        carried_on, 1,
        "a bundle not judged against the pools is still seeded after their refusal"
    );
}

/// Factory taxonomy M3 (item 0a78f8f8): the seed judges a step's
/// `role:<slug>` executor against the live Class registry before any
/// publish — the employee ROLE codes, not departments or statuses that
/// share the subject kind, and not a retired role.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn the_seed_reads_the_live_employee_roles_for_the_executor_lint() {
    let db = boss_testing::TestDb::new().await;
    sqlx::query(
        "INSERT INTO classes (subject_kind, code, display_name, member_attribute, sort_order, retired_at) \
         VALUES ('employee', 'retired-role-fixture', 'Retired', 'role', 999, '2026-11-04T00:00:00Z')",
    )
    .execute(&db.pool)
    .await
    .expect("retired role fixture");
    let roles = boss_jobs::step_executor::live_role_codes(&db.pool)
        .await
        .expect("classes read");
    assert!(roles.contains("platform-admin"), "{roles:?}");
    assert!(
        !roles.contains("it"),
        "a department is not a role: {roles:?}"
    );
    assert!(!roles.contains("full-time"), "{roles:?}");
    assert!(!roles.contains("retired-role-fixture"), "{roles:?}");
}

/// Pass item 3 of design ccfe87ff (backlog 56efd9c2): the seed is the one
/// publish door a pool row has, and it refuses a pool naming a station no
/// active row of the station bundle declares — by name, before it opens a
/// database connection. The URL names a host that cannot resolve, so a
/// lint that let the row through would fail on the connect instead, and
/// that failure does not name the station.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn the_seed_refuses_a_pool_naming_an_undeclared_station_before_any_publish() {
    let scratch = boss_testing::scratch_dir("pool-station-seed-refusal");
    let workflow = scratch.join("workflow.toml");
    boss_testing::write_file(
        &workflow,
        r#"
[[workflow]]
kind="pool-station-seed-test"
label="Pool station seed test"
category="test"
subject_kinds=["custom"]
[[workflow.step]]
title="start"
kind="trigger"
ready_when="true"
[[workflow.step]]
title="done"
kind="outcome"
ready_when="steps.start.done"
terminal={outcome="done"}
"#,
    );
    let stations = unmarked_stations::unmarked_stations(&scratch);
    let pools = scratch.join("pools");
    boss_testing::create_dir(&pools);
    let row = |station: &str| {
        format!(
            "[[pool]]\nname='disk:fixture'\nversion=1\nstatus='active'\nunit='GiB'\n\
             kind='stock'\nreclaimer='infra/forge/reap-dead-ci-jobs.sh'\n\
             capacity={{state='unknown'}}\nstation='{station}'\n"
        )
    };
    let run = |pools: &std::path::Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
            .env(
                "BOSS_POSTGRES_URL",
                "postgres://boss@unreached.invalid/none",
            )
            .arg("--seed-path")
            .arg(&workflow)
            .arg("--pools-path")
            .arg(pools)
            .arg("--stations-path")
            .arg(&stations)
            .output()
            .expect("actual seed executable")
    };
    boss_testing::write_file(&pools.join("disk+fixture.toml"), &row("no-such-station"));
    let output = run(&pools);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("no-such-station") && stderr.contains("disk:fixture"),
        "the refusal names the pool and the station: {stderr}"
    );
    // The control: a declared station passes the lint and the run goes on
    // to the connect, which fails without naming any station.
    boss_testing::write_file(&pools.join("disk+fixture.toml"), &row("gates"));
    let output = run(&pools);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "unreachable database: {stderr}");
    assert!(!stderr.contains("names station"), "{stderr}");
}
