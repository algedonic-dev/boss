//! The live pools publish door (backlog f399458f, David 2026-11-08: "we
//! should be able to make these registry changes via a different
//! protocol than the code changes").
//!
//! Until this door a pool row reached the registry only through the
//! platform seed on a converge, so raising `robots:opus` from 4 to 6
//! (item 89b17d21) rode a code car, a gate and a train. The door has the
//! shape of the stations and cadence doors: `GET /api/pools`,
//! `GET /api/pools/{name}/versions`, `POST /api/pools/_validate`,
//! `POST /api/pools/{name}/publish` and `POST /api/pools/{name}/retire`,
//! append-only and versioned, every write one fact, gated on `pool`.
//!
//! What is asserted here, against the real router over the in-memory
//! adapters:
//!
//!  1. A publish lands the DECLARED version over the active row, so the
//!     tree file and the live row can agree; one `jobs.pool.published`
//!     fact signed by the caller.
//!  2. A version not above the lineage's newest is 409 and writes
//!     nothing; a body that disagrees with its path, declares a key this
//!     build does not know, or is not an active row is 400.
//!  3. `_validate` and publish run the same lints: a station no active
//!     row declares is a problem in the dry run and a 422 at publish,
//!     with the same `{ok, problems}` body.
//!  4. A retire answers the row it retired and one `jobs.pool.retired`
//!     fact; a second retire is 404, never a silent success.
//!  5. Every door asks policy on `pool`: a caller who may read jobs and
//!     publish workflows still may not publish or retire a pool.
//!  6. A publish that names the live version it was signed over
//!     (`?over=<version>`) is held to it INSIDE the write: a lineage
//!     that moved between the signer's read and this write is 409 and
//!     writes nothing (review R1 of car 4019ba69).
//!  7. Read on `pool-active` alone answers the active list with four named
//!     fields a row and opens no other pool door; Read on `pool` is asked
//!     first and decides as it always did; and the one user override that
//!     grants the narrow read reaches the recorded car probe's identity
//!     alone (backlog 32258e45).

use boss_policy_client::types::{AccessTier, User};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_clock_client::{ClockClient, ClockNow, InMemoryClockClient, WallClockClient};
use boss_core::port::EventBus;
use boss_core::publish::PublishMode;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::InMemoryJobs;
use boss_jobs::agents::{AgentsRegistry, InMemoryAgents};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{InMemoryPools, PoolRegistry, PoolSpec};
use boss_jobs::{StationRegistry, StationSpec};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope, UserOverride};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn user_header(id: &str, role: &str) -> String {
    serde_json::to_string(&User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

/// A row in the bundle file's shape, as `boss pool publish` sends it.
fn row(version: i32, amount: &str) -> Value {
    json!({
        "name": "robots:door", "version": version, "status": "active",
        "unit": "slot", "kind": "flow",
        "capacity": {"state": "configured", "amount": amount},
        "capacity_from": "the pools door test"
    })
}

fn app() -> (axum::Router, Arc<InMemoryPools>) {
    app_with_agents(None)
}

fn app_with_agents(agents: Option<Arc<dyn AgentsRegistry>>) -> (axum::Router, Arc<InMemoryPools>) {
    app_with_ports(agents, Arc::new(WallClockClient))
}

fn app_with_ports(
    agents: Option<Arc<dyn AgentsRegistry>>,
    record_clock: Arc<dyn ClockClient>,
) -> (axum::Router, Arc<InMemoryPools>) {
    app_beside(boss_jobs::InMemoryStations::new(), agents, record_clock)
}

/// The same app beside `stations`, which its pools are bound to.
fn app_beside(
    stations: boss_jobs::InMemoryStations,
    agents: Option<Arc<dyn AgentsRegistry>>,
    record_clock: Arc<dyn ClockClient>,
) -> (axum::Router, Arc<InMemoryPools>) {
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::pool(), Scope::All)
            .allow(
                "platform-admin",
                Action::Publish,
                Resource::pool(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Retire,
                Resource::pool(),
                Scope::All,
            )
            // Reads every packet and publishes every protocol, and still
            // holds nothing on `pool`.
            .allow("author", Action::Read, Resource::job(), Scope::All)
            .allow("author", Action::Publish, Resource::workflow(), Scope::All)
            .allow("author", Action::Retire, Resource::workflow(), Scope::All)
            .build(),
    );
    app_judged_by(policy, stations, agents, record_clock)
}

/// The same app under `policy`, for a test whose subject is who a grant
/// reaches.
fn app_judged_by(
    policy: Arc<dyn PolicyClient>,
    stations: boss_jobs::InMemoryStations,
    agents: Option<Arc<dyn AgentsRegistry>>,
    record_clock: Arc<dyn ClockClient>,
) -> (axum::Router, Arc<InMemoryPools>) {
    let stations = Arc::new(stations);
    let pools = Arc::new(InMemoryPools::default().with_stations(&stations));
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        pools: Some(pools.clone() as Arc<dyn PoolRegistry>),
        stations: Some(stations),
        claims_history_clock: record_clock,
        agents,
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(WallClockClient),
        )
    };
    (router(state), pools)
}

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    role: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_as(app, method, path, &user_header("emp-david", role), body).await
}

/// The same call under a whole `x-boss-user` header, for a test whose
/// subject is one identity rather than its role.
async fn call_as(
    app: &axum::Router,
    method: &str,
    path: &str,
    header: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", header)
        .body(match body {
            Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
            None => Body::empty(),
        })
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

fn kinds(pools: &InMemoryPools) -> Vec<String> {
    pools
        .recorded_events()
        .expect("events")
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

#[tokio::test]
async fn a_publish_lands_the_declared_version_and_bumps_the_lineage() {
    let (app, pools) = app();
    let admin = "platform-admin";
    let (st, body) = call(
        &app,
        "POST",
        "/api/pools/robots:door/publish",
        admin,
        Some(row(1, "4")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        (body["version"].as_i64(), body["status"].as_str()),
        (Some(1), Some("active"))
    );
    let (st, body) = call(
        &app,
        "POST",
        "/api/pools/robots:door/publish",
        admin,
        Some(row(2, "6")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["capacity"]["amount"], "6", "{body}");

    let (st, lineage) = call(&app, "GET", "/api/pools/robots:door/versions", admin, None).await;
    assert_eq!(st, StatusCode::OK, "{lineage}");
    let lineage: Vec<(i64, String)> = lineage
        .as_array()
        .expect("a list")
        .iter()
        .map(|r| {
            (
                r["version"].as_i64().unwrap(),
                r["status"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(lineage, vec![(1, "retired".into()), (2, "active".into())]);

    let (st, active) = call(&app, "GET", "/api/pools", admin, None).await;
    assert_eq!(st, StatusCode::OK, "{active}");
    let served: Vec<PoolSpec> = serde_json::from_value(active).expect("pool rows");
    assert_eq!(served.len(), 1);
    assert_eq!(served[0].version, 2, "the live registry serves v2");

    let events = pools.recorded_events().expect("events");
    assert_eq!(events.len(), 2, "one fact per write");
    assert!(events.iter().all(|e| e.kind == boss_jobs::pools::PUBLISHED));
    assert_eq!(
        events[1].payload["_actor"], "emp-david",
        "signed as the caller"
    );
}

#[tokio::test]
async fn live_pools_only_serve_available_api_credit_balances() {
    let clock_at = |now: &str| ClockNow {
        now: now.parse().expect("fixture instant"),
        simulated: false,
        epoch_start: None,
        epoch_end: None,
        paused: false,
        restart_in_progress: false,
        warp_factor: None,
    };
    let read_at = "2026-12-17T17:00:00Z";
    let expires_at = "2027-01-17T00:00:00Z";
    let before = clock_at("2026-12-17T16:59:59Z");
    let clock = Arc::new(InMemoryClockClient::new(before));
    let (app, pools) = app_with_ports(None, clock.clone());
    let balance = json!({
        "remaining": "0", "read_at": read_at, "expires_at": expires_at,
        "source": "provider-console"
    });
    let mut spec = json!({
        "name": "credits:example:api", "version": 1, "status": "active",
        "unit": "USD", "kind": "stock", "shape": "stock",
        "capacity": {"state": "configured", "amount": "200"},
        "provider_grant": {
            "account": "account:example:api", "basis": "example plan, one billing cycle",
            "granted_at": "2026-12-17T00:00:00Z", "expires_at": expires_at,
            "evidence": "the provider's billing page, read by a person"
        },
        "api_credit_balance": balance,
    });
    let actor = boss_core::actor::ActorId::automation("pools-door-test");
    pools
        .publish_declared(
            serde_json::from_value(spec.clone()).unwrap(),
            &actor,
            before.now,
        )
        .await
        .unwrap();
    spec["name"] = json!("credits:unread:api");
    spec.as_object_mut().unwrap().remove("api_credit_balance");
    pools
        .publish_declared(serde_json::from_value(spec).unwrap(), &actor, before.now)
        .await
        .unwrap();

    for (instant, available) in [
        ("2026-12-17T16:59:59Z", false),
        (read_at, true),
        ("2027-01-16T23:59:59Z", true),
        (expires_at, false),
        ("2027-01-17T00:00:01Z", false),
    ] {
        clock.set(clock_at(instant));
        let (status, rows) = call(&app, "GET", "/api/pools", "platform-admin", None).await;
        assert_eq!(status, StatusCode::OK, "{rows}");
        assert_eq!(rows[0]["name"], "credits:example:api");
        assert_eq!(rows[0]["capacity"]["amount"], "200");
        if available {
            assert_eq!(rows[0]["api_credit_balance"], balance, "{instant}");
        } else {
            assert!(rows[0].get("api_credit_balance").is_none(), "{instant}");
        }
        assert_eq!(rows[1]["name"], "credits:unread:api");
        assert!(rows[1].get("api_credit_balance").is_none(), "{instant}");
    }

    let (status, history) = call(
        &app,
        "GET",
        "/api/pools/credits:example:api/versions",
        "platform-admin",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history[0]["api_credit_balance"], balance);
    assert_eq!(kinds(&pools), vec![boss_jobs::pools::PUBLISHED; 2]);
}

#[tokio::test]
async fn a_version_not_above_the_newest_is_409_and_writes_nothing() {
    let (app, pools) = app();
    let admin = "platform-admin";
    let path = "/api/pools/robots:door/publish";
    assert_eq!(
        call(&app, "POST", path, admin, Some(row(2, "4"))).await.0,
        StatusCode::OK
    );
    for v in [1, 2] {
        let (st, body) = call(&app, "POST", path, admin, Some(row(v, "9"))).await;
        assert_eq!(st, StatusCode::CONFLICT, "v{v}: {body}");
        assert!(
            body.to_string().contains("not above"),
            "names the bound: {body}"
        );
    }
    assert_eq!(kinds(&pools).len(), 1, "a refusal writes nothing");
}

#[tokio::test]
async fn a_body_that_disagrees_with_its_path_or_names_an_unknown_key_is_400() {
    let (app, pools) = app();
    let admin = "platform-admin";
    let (st, body) = call(
        &app,
        "POST",
        "/api/pools/robots:other/publish",
        admin,
        Some(row(1, "4")),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("robots:other"), "{body}");

    let mut typo = row(1, "4");
    typo["reclaimr"] = json!("infra/forge/x.sh");
    let (st, body) = call(
        &app,
        "POST",
        "/api/pools/robots:door/publish",
        admin,
        Some(typo),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("reclaimr"),
        "names the key: {body}"
    );

    let mut retired = row(1, "4");
    retired["status"] = json!("retired");
    let (st, body) = call(
        &app,
        "POST",
        "/api/pools/robots:door/publish",
        admin,
        Some(retired),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("retire"),
        "points at the retire door: {body}"
    );
    assert!(kinds(&pools).is_empty(), "a refusal writes nothing");
}

/// Review 8e146810, F1: the dry run reads the stations the router serves,
/// and the write reads those its pools are bound to. They are one registry,
/// so a pool at a standing station passes both and lands.
#[tokio::test]
async fn a_pool_at_a_standing_station_passes_the_dry_run_and_lands() {
    let now = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    let stations = boss_jobs::InMemoryStations::new();
    stations
        .publish_declared(
            StationSpec {
                version: 1,
                ..StationSpec::draft(
                    "door-desk",
                    "The desk a pool is declared at",
                    boss_jobs::StationKind::Group,
                    boss_jobs::station_queue::StationPredicate {
                        kind: Some("ship-a-change".into()),
                        ..Default::default()
                    },
                    now,
                )
            },
            &boss_core::actor::ActorId::Automation("pools-door-test".into()),
            now,
        )
        .await
        .expect("a standing station");
    let (app, pools) = app_beside(stations, None, Arc::new(WallClockClient));
    let mut stationed = row(1, "4");
    stationed["station"] = json!("door-desk");
    for (path, wanted) in [
        ("/api/pools/_validate", StatusCode::OK),
        ("/api/pools/robots:door/publish", StatusCode::OK),
    ] {
        let body = Some(stationed.clone());
        let (st, said) = call(&app, "POST", path, "platform-admin", body).await;
        assert_eq!(st, wanted, "{path}: {said}");
    }
    assert_eq!(kinds(&pools), ["jobs.pool.published"]);
}

#[tokio::test]
async fn validate_and_publish_run_the_same_lint() {
    let (app, pools) = app();
    let admin = "platform-admin";
    let (st, clean) = call(
        &app,
        "POST",
        "/api/pools/_validate",
        admin,
        Some(row(1, "4")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{clean}");
    assert_eq!(clean["ok"], true, "{clean}");

    let mut stationed = row(1, "4");
    stationed["station"] = json!("no-such-station");
    let (st, dry) = call(
        &app,
        "POST",
        "/api/pools/_validate",
        admin,
        Some(stationed.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "lint failures are data: {dry}");
    assert_eq!(dry["ok"], false, "{dry}");
    assert!(dry.to_string().contains("no-such-station"), "{dry}");

    let (st, refused) = call(
        &app,
        "POST",
        "/api/pools/robots:door/publish",
        admin,
        Some(stationed),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused, dry, "the refusal is the dry run's body");
    assert!(kinds(&pools).is_empty(), "a refusal writes nothing");

    let mut typo = row(1, "4");
    typo["progam"] = json!("x");
    let (st, dry) = call(&app, "POST", "/api/pools/_validate", admin, Some(typo)).await;
    assert_eq!(st, StatusCode::OK, "{dry}");
    assert_eq!(dry["ok"], false, "{dry}");
    assert!(dry.to_string().contains("progam"), "{dry}");
}

/// An account row moves the agent it names, and the claim door reads no
/// account for one with no agents row or no model class (backlog
/// e97cb864, F2 of car f06a32e4's review). Until 2026-12-16 such a row
/// published cleanly and moved nobody, in silence.
#[tokio::test]
async fn an_account_row_naming_an_agent_the_claim_door_cannot_move_is_refused() {
    let agents = Arc::new(InMemoryAgents::new());
    let declared = |id: &str, class: Option<&str>| {
        let mut row = json!({"id": id, "display_name": id, "default_model": "opus-5-5"});
        if let Some(class) = class {
            row["model_class"] = json!(class);
        }
        serde_json::from_value(row).expect("agent")
    };
    agents
        .publish(
            &[
                declared("agent-claude", Some("opus")),
                declared("agent-unclassed", None),
            ],
            PublishMode::InsertIfAbsent,
            &EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("pools-door-test".into()),
            ),
        )
        .await
        .expect("agents");
    let (app, pools) = app_with_agents(Some(agents));
    let admin = "platform-admin";
    let account = |agent: &str| {
        json!({"name": "account:anthropic:one", "version": 1, "status": "active",
            "unit": "slot", "kind": "flow", "shape": "capacity",
            "capacity": {"state": "configured", "amount": "3"},
            "draws": [agent], "capacity_from": "the pools door test"})
    };
    let publish = "/api/pools/account:anthropic:one/publish";
    for (agent, why) in [
        ("agent-absent", "no agents row"),
        ("agent-unclassed", "no model class"),
    ] {
        let (st, dry) = call(
            &app,
            "POST",
            "/api/pools/_validate",
            admin,
            Some(account(agent)),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{dry}");
        assert_eq!(dry["ok"], false, "{dry}");
        for said in [agent, why] {
            assert!(dry.to_string().contains(said), "{said}: {dry}");
        }
        let (st, refused) = call(&app, "POST", publish, admin, Some(account(agent))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        assert_eq!(refused, dry, "the refusal is the dry run's body");
    }
    assert!(kinds(&pools).is_empty(), "a refusal writes nothing");
    let (st, landed) = call(&app, "POST", publish, admin, Some(account("agent-claude"))).await;
    assert_eq!(st, StatusCode::OK, "{landed}");
}

#[tokio::test]
async fn a_retire_answers_the_retired_row_then_404_and_records_once() {
    let (app, pools) = app();
    let admin = "platform-admin";
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/pools/robots:door/publish",
            admin,
            Some(row(1, "4"))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st, body) = call(&app, "POST", "/api/pools/robots:door/retire", admin, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        (body["version"].as_i64(), body["status"].as_str()),
        (Some(1), Some("retired"))
    );
    let (_, active) = call(&app, "GET", "/api/pools", admin, None).await;
    assert_eq!(active, json!([]), "a retired pool is not served");

    let (st, body) = call(&app, "POST", "/api/pools/robots:door/retire", admin, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        kinds(&pools),
        [boss_jobs::pools::PUBLISHED, boss_jobs::pools::RETIRED],
        "one fact per write; the 404 writes none"
    );
}

#[tokio::test]
async fn every_pool_door_asks_policy_on_pool() {
    let (app, pools) = app();
    for (method, path, body) in [
        ("GET", "/api/pools", None),
        ("GET", "/api/pools/robots:door/versions", None),
        ("POST", "/api/pools/_validate", Some(row(1, "4"))),
        ("POST", "/api/pools/robots:door/publish", Some(row(1, "4"))),
        ("POST", "/api/pools/robots:door/retire", None),
    ] {
        let (st, body) = call(&app, method, path, "author", body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    assert!(kinds(&pools).is_empty(), "a refusal writes nothing");
}

/// The grant that opens the active list to the recorded car probe's
/// identity, in the shape `POST /api/policy/user-overrides` takes it. The
/// request a person sends is spelled in
/// `infra/platform/automations/run-car-probe-reader.toml`, and this reads
/// that spelling, so the act owed and the act tested are one text.
fn the_probe_readers_grant() -> UserOverride {
    let row = std::fs::read_to_string(
        boss_testing::repo_root().join("infra/platform/automations/run-car-probe-reader.toml"),
    )
    .expect("the probe reader's automation row");
    let request = row
        .lines()
        .find_map(|l| l.strip_prefix("#   {\"override\":"))
        .and_then(|l| l.strip_suffix('}'))
        .expect("the row spells the override request on one line");
    serde_json::from_str(request).expect("the request is a user override")
}

/// The doors under the rules core ships, plus `overrides`, over a lineage
/// of a retired v1 and an active v2.
async fn a_live_pool_under(
    overrides: impl IntoIterator<Item = UserOverride>,
) -> (axum::Router, Arc<InMemoryPools>) {
    let mut policy = FakePolicyClient::builder().with_default_rules();
    for ov in overrides {
        policy = policy.with_override(ov);
    }
    let (app, pools) = app_judged_by(
        Arc::new(policy.build()),
        boss_jobs::InMemoryStations::new(),
        None,
        Arc::new(WallClockClient),
    );
    for (version, amount) in [(1, "4"), (2, "6")] {
        let mut row = row(version, amount);
        row["models"] = json!(["model-a", "model-b"]);
        let (st, body) = call(
            &app,
            "POST",
            "/api/pools/robots:door/publish",
            "platform-admin",
            Some(row),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }
    (app, pools)
}

/// `emp-david`'s override on Read of `resource`: a denial at scope none.
fn davids_override(resource: Resource, scope: Scope) -> UserOverride {
    UserOverride {
        id: format!("david-{}", resource.as_str()),
        user_id: "emp-david".into(),
        resource,
        action: Action::Read,
        scope,
        reason: "the pools door test".into(),
        expires_at: None,
    }
}

/// What Read on `pool-active` alone is answered for `a_live_pool_under`:
/// the whole body, so a field the door adds is a failure here.
fn the_membership() -> Value {
    json!([{
        "name": "robots:door", "version": 2, "status": "active",
        "models": ["model-a", "model-b"]
    }])
}

/// Design 5c5a76a2 Q1 (David, 2026-11-26), backlog 32258e45: a recorded
/// probe was refused `GET /api/pools`, so a car about a pool could never
/// prove itself. The caller here is the header every machine gate stamps
/// on a probe's read, and it reads which version of each pool is active
/// and the models it lists, and nothing else.
#[tokio::test]
async fn the_probe_reader_reads_the_active_membership_and_no_other_pool_door() {
    let probe = boss_core::roles::reader_header(boss_core::roles::PROBE_READER_ACTOR);
    let (app, pools) = a_live_pool_under(Some(the_probe_readers_grant())).await;

    let (st, active) = call_as(&app, "GET", "/api/pools", &probe, None).await;
    assert_eq!(st, StatusCode::OK, "{active}");
    assert_eq!(active, the_membership(), "the live row, no history");

    let before = kinds(&pools);
    for (method, path, body) in [
        ("GET", "/api/pools/robots:door/versions", None),
        ("POST", "/api/pools/_validate", Some(row(3, "8"))),
        ("POST", "/api/pools/robots:door/publish", Some(row(3, "8"))),
        ("POST", "/api/pools/robots:door/retire", None),
    ] {
        let (st, body) = call_as(&app, method, path, &probe, body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    assert_eq!(kinds(&pools), before, "a refusal writes nothing");
}

/// Review 712f2dfc F1: the narrow read served whole rows, a provider's
/// grant, credit balance and weekly allowance among them. Each kind of row
/// that carries billing is published here; the narrow caller is answered
/// four fields of each, and a caller holding `pool` still reads every row
/// whole, though they hold the narrow grant as well.
#[tokio::test]
async fn the_narrow_read_serves_four_fields_of_rows_that_carry_billing() {
    let policy = FakePolicyClient::builder()
        .with_default_rules()
        .with_override(the_probe_readers_grant())
        .with_override(davids_override(Resource::pool_active(), Scope::All))
        .build();
    let (app, pools) = app_judged_by(
        Arc::new(policy),
        boss_jobs::InMemoryStations::new(),
        None,
        Arc::new(WallClockClient),
    );
    let actor = boss_core::actor::ActorId::automation("pools-door-test");
    let at = "2026-12-17T17:00:00Z";
    let never = "2999-01-01T00:00:00Z";
    for spec in [
        json!({
            "name": "account:example:one", "version": 3, "status": "active",
            "unit": "slot", "kind": "flow", "shape": "capacity",
            "capacity": {"state": "configured", "amount": "3"},
            "draws": ["agent-example"], "capacity_from": "the plan's page",
            "subscription_weekly_usage":
                {"used_percent": 41.5, "resets_at": "2026-12-20T00:00:00Z", "read_at": at}
        }),
        json!({
            "name": "credits:example:api", "version": 1, "status": "active",
            "unit": "USD", "kind": "stock", "shape": "stock",
            "capacity": {"state": "configured", "amount": "200"},
            "provider_grant": {
                "account": "account:example:one", "basis": "example plan",
                "granted_at": at, "expires_at": never,
                "evidence": "the provider's billing page, read by a person"
            },
            "api_credit_balance": {
                "remaining": "12", "read_at": at, "expires_at": never,
                "source": "provider-console"
            }
        }),
        json!({
            "name": "robots:door", "version": 7, "status": "active",
            "unit": "slot", "kind": "flow", "shape": "capacity",
            "capacity": {"state": "configured", "amount": "6"},
            "models": ["model-a", "model-b"], "capacity_from": "the pools door test"
        }),
    ] {
        pools
            .publish_declared(
                serde_json::from_value(spec).expect("a pool row"),
                &actor,
                at.parse().expect("fixture instant"),
            )
            .await
            .expect("published");
    }

    let whole = serde_json::to_value(pools.list_active().await.expect("rows")).unwrap();
    assert!(
        whole[0].get("subscription_weekly_usage").is_some()
            && whole[1].get("provider_grant").is_some()
            && whole[1].get("api_credit_balance").is_some(),
        "the fixture carries what the narrow read must leave out: {whole}"
    );
    let (st, full) = call(&app, "GET", "/api/pools", "platform-admin", None).await;
    assert_eq!(st, StatusCode::OK, "{full}");
    assert_eq!(
        full, whole,
        "Read on `pool` is asked first and reads whole rows"
    );

    let probe = boss_core::roles::reader_header(boss_core::roles::PROBE_READER_ACTOR);
    let (st, narrow) = call_as(&app, "GET", "/api/pools", &probe, None).await;
    assert_eq!(st, StatusCode::OK, "{narrow}");
    assert_eq!(
        narrow,
        json!([
            {"name": "account:example:one", "version": 3, "status": "active", "models": []},
            {"name": "credits:example:api", "version": 1, "status": "active", "models": []},
            {"name": "robots:door", "version": 7, "status": "active",
             "models": ["model-a", "model-b"]},
        ])
    );
}

/// Review 712f2dfc F2: a person denied Read on `pool` was refused this
/// list before `pool-active` existed, and under the shipped rules still
/// is, in the same words the history door refuses them with. Only a
/// grant of `pool-active` a person made beside that denial opens
/// anything, and it opens the four fields, never the rows denied.
#[tokio::test]
async fn a_caller_denied_pool_is_refused_unless_granted_the_narrow_read_by_name() {
    let denied = || davids_override(Resource::pool(), Scope::None);
    let list = "/api/pools";
    let history = "/api/pools/robots:door/versions";
    let read =
        async |app: &axum::Router, path: &str| call(app, "GET", path, "platform-admin", None).await;

    let (app, _) = a_live_pool_under([denied()]).await;
    let (st, refusal) = read(&app, list).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{refusal}");
    assert_eq!((st, refusal), read(&app, history).await);

    let granted = davids_override(Resource::pool_active(), Scope::All);
    let (app, _) = a_live_pool_under([denied(), granted]).await;
    let (st, narrow) = read(&app, list).await;
    assert_eq!(st, StatusCode::OK, "{narrow}");
    assert_eq!(narrow, the_membership());
    let (st, body) = read(&app, history).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
}

/// The grant is the identity's, never its role's: `audit-readonly` is also
/// the external auditor's, the audit-opted guest's and every other machine
/// reader's, and none of them gains the pools. The first read is the
/// control: under these same rules the grant does open the door.
#[tokio::test]
async fn the_probe_readers_grant_reaches_no_other_read_only_caller() {
    use boss_core::roles::{GUEST_EMAIL, PROBE_READER_ACTOR, reader_header};
    let (app, _) = a_live_pool_under(Some(the_probe_readers_grant())).await;
    let probe = reader_header(PROBE_READER_ACTOR);
    let (st, body) = call_as(&app, "GET", "/api/pools", &probe, None).await;
    assert_eq!(st, StatusCode::OK, "the control read: {body}");

    for other in [
        reader_header("emp-audit"),
        reader_header("automation:tag-release-reader"),
        reader_header("operator:unidentified"),
        reader_header(GUEST_EMAIL),
        user_header("emp-smoke", "smoke-tester"),
        user_header(GUEST_EMAIL, "visitor"),
        user_header("emp-any", "guest"),
    ] {
        for path in ["/api/pools", "/api/pools/robots:door/versions"] {
            let (st, body) = call_as(&app, "GET", path, &other, None).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{other} {path}: {body}");
        }
    }

    // And without the override row the shipped rules grant the probe
    // reader nothing: the door opens on the recorded act, not on a deploy.
    let (app, _) = a_live_pool_under(None).await;
    let (st, body) = call_as(&app, "GET", "/api/pools", &probe, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let history = call_as(&app, "GET", "/api/pools/robots:door/versions", &probe, None).await;
    assert_eq!(
        (st, body),
        history,
        "refused on `pool`, as before the grant"
    );
}

/// The race review R1 of car 4019ba69 measured (2026-11-08): a signed
/// approval is a diff against live v1; its publisher reads the lineage
/// (v1), another publisher lands v2, and the signed v3 then POSTs. A door
/// that checks only "above the newest" takes v3 over a v2 nobody
/// approved, and the client's own read cannot close the window. So the
/// signed baseline rides the write as `?over=<version>` and is judged
/// inside the publish's own transaction, against the newest version the
/// lineage holds under the write's lock: not equal, 409, nothing written.
#[tokio::test]
async fn a_signed_baseline_that_moved_between_the_read_and_the_write_is_409_inside_the_write() {
    let (app, pools) = app();
    let admin = "platform-admin";
    let path = "/api/pools/robots:door/publish";
    assert_eq!(
        call(&app, "POST", path, admin, Some(row(1, "4"))).await.0,
        StatusCode::OK
    );

    // The signer's read: the lineage is at v1, and v3 is approved over it.
    let (st, before) = call(&app, "GET", "/api/pools/robots:door/versions", admin, None).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert_eq!(before.as_array().map(Vec::len), Some(1), "{before}");

    // Another publisher lands v2 between that read and the signed write.
    assert_eq!(
        call(&app, "POST", path, admin, Some(row(2, "5"))).await.0,
        StatusCode::OK
    );

    // The signed write, held to the baseline it was approved over.
    let (st, body) = call(
        &app,
        "POST",
        &format!("{path}?over=1"),
        admin,
        Some(row(3, "6")),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let text = body.to_string();
    assert!(
        text.contains("v2") && text.contains("v1"),
        "names the live version and the signed one: {body}"
    );

    let (st, lineage) = call(&app, "GET", "/api/pools/robots:door/versions", admin, None).await;
    assert_eq!(st, StatusCode::OK, "{lineage}");
    let lineage: Vec<(i64, String)> = lineage
        .as_array()
        .expect("a list")
        .iter()
        .map(|r| {
            (
                r["version"].as_i64().unwrap(),
                r["status"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        lineage,
        vec![(1, "retired".into()), (2, "active".into())],
        "v2 stays active and no v3 exists"
    );
    assert_eq!(kinds(&pools).len(), 2, "the refusal wrote no fact");

    // The same row, signed over what IS live, lands.
    let (st, body) = call(
        &app,
        "POST",
        &format!("{path}?over=2"),
        admin,
        Some(row(3, "6")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["version"].as_i64(), Some(3), "{body}");

    // A baseline that is not a version is a refusal, not a publish.
    let (st, body) = call(
        &app,
        "POST",
        &format!("{path}?over=latest"),
        admin,
        Some(row(4, "7")),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        kinds(&pools).len(),
        3,
        "nothing written on a malformed baseline"
    );
}
