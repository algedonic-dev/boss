//! The launch route behind the REAL launcher and observer credential doors,
//! against a private TestDb, never production. Each refusal is read back
//! from PostgreSQL itself: no row, no fact.

use super::*;
use crate::root_invocation::RootBinding;
use crate::root_invocation::observer::factory_pod::launch::{
    FACTORY_LOOP_ADAPTER, factory_pod_name,
};
use crate::root_invocation::observer::factory_pod::launch_record::launcher_of;
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::job::JobId;
use boss_testing::TestDb;
use http_body_util::BodyExt;
use serde_json::Value;
use std::path::PathBuf;
use tower::ServiceExt;

const CREDENTIAL: &str = "fixture-launcher-credential-0123456789abcdef0123456789abcdef";
const OTHER_ADAPTER_CREDENTIAL: &str =
    "fixture-launcher-credential-fedcba9876543210fedcba9876543210";
const OBSERVER_CREDENTIAL: &str = "fixture-observer-credential-0123456789abcdef0123456789abcd";

/// The slot directory the broker's launcher Secret would mount: one
/// credential for the factory-loop launcher, one for another adapter's.
fn launcher_slots() -> PathBuf {
    let dir = boss_testing::scratch_dir("root-launch-route-launcher");
    boss_testing::write_file(
        &dir.join(format!("{FACTORY_LOOP_ADAPTER}.current")),
        CREDENTIAL,
    );
    boss_testing::write_file(
        &dir.join("app-conversation.current"),
        OTHER_ADAPTER_CREDENTIAL,
    );
    dir
}

fn observer_slots() -> PathBuf {
    let dir = boss_testing::scratch_dir("root-launch-route-observer");
    boss_testing::write_file(
        &dir.join(format!("{FACTORY_LOOP_ADAPTER}.current")),
        OBSERVER_CREDENTIAL,
    );
    dir
}

/// The route behind both doors, with no machine gate: the handler's own
/// judgement. [`composed`] is the production composition, gate included.
fn app(db: &TestDb) -> Router {
    crate::launcher_credential::mount(
        crate::observer_credential::mount(
            router(LaunchRecordsApiState {
                pool: db.pool.clone(),
            }),
            observer_slots(),
        ),
        launcher_slots(),
    )
}

fn launch(invocation: u128, pod_uid: u128) -> LaunchRecord {
    let binding = RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture-root".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(invocation),
        adapter: FACTORY_LOOP_ADAPTER.into(),
    };
    LaunchRecord {
        launcher: launcher_of(FACTORY_LOOP_ADAPTER),
        pod_name: factory_pod_name(&binding),
        binding,
        pod_uid: Uuid::from_u128(pod_uid),
    }
}

fn post(headers: &[(&str, &str)], body: Value) -> Request<Body> {
    let mut req = Request::post(LAUNCHES_PATH).header("content-type", "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

fn as_launcher() -> Vec<(&'static str, &'static str)> {
    vec![(crate::launcher_credential::HEADER, CREDENTIAL)]
}

fn body(record: &LaunchRecord) -> Value {
    serde_json::to_value(record).unwrap()
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

/// (rows, facts) as PostgreSQL holds them, read independently of anything
/// the route answered.
async fn counts(db: &TestDb) -> (i64, i64) {
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_factory_pod_launches")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(LAUNCH_RECORDED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (rows, facts)
}

#[tokio::test]
async fn a_credentialed_launcher_records_a_launch_once_and_a_refiling_writes_nothing() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    let (status, answer) = send(app(&db), post(&as_launcher(), body(&record))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["outcome"], "recorded");
    assert_eq!(answer["launcher"], "automation:launcher:factory-loop");
    assert_eq!(answer["adapter"], FACTORY_LOOP_ADAPTER);
    assert_eq!(answer["invocation"], record.binding.invocation.to_string());
    assert_eq!(answer["kind"], LAUNCH_RECORDED_KIND);
    assert_eq!(counts(&db).await, (1, 1));
    // Kept as filed, and signed by the authenticated launcher.
    let store = PgLaunchRecords::new(db.pool.clone());
    assert_eq!(
        store.launch(record.binding.invocation).await,
        Ok(Some(record.clone()))
    );
    let payload: Value = sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = $1")
        .bind(LAUNCH_RECORDED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(payload["_actor"], "automation:launcher:factory-loop");
    // The same record again: a launcher whose answer was lost learns it
    // landed, and nothing more is written.
    let (status, answer) = send(app(&db), post(&as_launcher(), body(&record))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "already-recorded");
    assert_eq!(counts(&db).await, (1, 1));
}

/// No credential, a typed agent id, an unknown credential, the observer's
/// credential and two launcher headers: none is a launcher, and nothing is
/// written.
#[tokio::test]
async fn only_a_presented_launcher_credential_files_a_launch() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    let user = r#"{"id":"agent-claude","name":"x","roles":["platform-admin"],"scopes":[]}"#;
    for headers in [
        vec![],
        vec![("x-boss-user", user)],
        vec![(
            crate::launcher_credential::HEADER,
            "fixture-launcher-credential-unknown-unknown-unknown-unknown",
        )],
        vec![(crate::observer_credential::HEADER, OBSERVER_CREDENTIAL)],
        vec![
            (crate::launcher_credential::HEADER, CREDENTIAL),
            (crate::launcher_credential::HEADER, CREDENTIAL),
        ],
    ] {
        let (status, answer) = send(app(&db), post(&headers, body(&record))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?}: {answer}");
        assert_eq!(answer["outcome"], "refused", "{headers:?}");
        assert!(!answer.to_string().contains(CREDENTIAL));
    }
    assert_eq!(counts(&db).await, (0, 0));
}

/// One caller holding both the launcher's and the observer's credential
/// could start a seat and report its end: refused, nothing written.
#[tokio::test]
async fn a_caller_that_is_also_an_observer_files_no_launch() {
    let db = TestDb::new().await;
    let mut headers = as_launcher();
    headers.push((crate::observer_credential::HEADER, OBSERVER_CREDENTIAL));
    let (status, answer) = send(app(&db), post(&headers, body(&launch(20, 30)))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert!(
        answer["why"].as_str().unwrap().contains("observer"),
        "{answer}"
    );
    assert_eq!(counts(&db).await, (0, 0));
}

/// A credential speaks for its own adapter's launcher only: another
/// adapter's launcher, or a record naming another launcher, writes nothing.
#[tokio::test]
async fn a_launcher_files_only_its_own_adapters_launches_naming_itself() {
    let db = TestDb::new().await;
    let other = vec![(crate::launcher_credential::HEADER, OTHER_ADAPTER_CREDENTIAL)];
    let (status, answer) = send(app(&db), post(&other, body(&launch(20, 30)))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let mut naming_the_observer = launch(20, 30);
    naming_the_observer.launcher = crate::observer_credential::actor_of(FACTORY_LOOP_ADAPTER);
    let (status, answer) = send(app(&db), post(&as_launcher(), body(&naming_the_observer))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let mut naming_an_agent = launch(20, 30);
    naming_an_agent.launcher = ActorId::RegisteredAgent("agent-fixture-root".into());
    let (status, answer) = send(app(&db), post(&as_launcher(), body(&naming_an_agent))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(counts(&db).await, (0, 0));
}

/// The rule's own refusals reach the caller by name, and write nothing.
#[tokio::test]
async fn a_record_the_rule_refuses_is_unprocessable_and_writes_nothing() {
    let db = TestDb::new().await;
    let mut wrong_name = launch(20, 30);
    wrong_name.pod_name = "factory-seat-someone-else".into();
    let mut nil_uid = launch(21, 31);
    nil_uid.pod_uid = Uuid::nil();
    let mut nil_invocation = launch(22, 32);
    nil_invocation.binding.invocation = Uuid::nil();
    nil_invocation.pod_name = factory_pod_name(&nil_invocation.binding);
    for record in [wrong_name, nil_uid, nil_invocation] {
        let (status, answer) = send(app(&db), post(&as_launcher(), body(&record))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(answer["outcome"], "refused");
    }
    // Not a record at all, and a record with a field the rule never reads.
    let mut extra = body(&launch(23, 33));
    extra["observer"] = Value::String("automation:observer:factory-loop".into());
    for raw in [json!({ "launch": "please" }), extra] {
        let (status, answer) = send(app(&db), post(&as_launcher(), raw)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert!(!answer.to_string().contains("please"), "{answer}");
    }
    assert_eq!(counts(&db).await, (0, 0));
}

/// A launch record never changes: another pod for a recorded invocation,
/// or a recorded pod under another invocation, is a conflict.
#[tokio::test]
async fn a_second_differing_launch_is_a_conflict_and_the_first_stands() {
    let db = TestDb::new().await;
    let first = launch(20, 30);
    let (status, _) = send(app(&db), post(&as_launcher(), body(&first))).await;
    assert_eq!(status, StatusCode::CREATED);
    for other in [launch(20, 31), launch(21, 30)] {
        let (status, answer) = send(app(&db), post(&as_launcher(), body(&other))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    }
    assert_eq!(counts(&db).await, (1, 1));
    assert_eq!(
        PgLaunchRecords::new(db.pool.clone())
            .launch(first.binding.invocation)
            .await,
        Ok(Some(first))
    );
}

// THE COMPOSED ROUTER (review f8d0b4f7 F1 on car b1986b15). The fixture
// above omits the machine gate that wraps every jobs route in production,
// so its passing credential-only case exercised an authority path the
// deployed composition did not serve: in `enforce` the gate refused a
// launcher with no estate token before the launcher door ran. These tests
// compose the route as boss-jobs-api does — the runner, observer and
// launcher credential doors in that order, then the machine gate in
// `enforce` with an estate token slot and the launcher's gate door — with
// synthetic credentials only.

const ESTATE: &str = "fixture-estate-token-0123456789abcdef0123456789abcdef";
const UNRELATED: &str = "/api/jobs/fixture-unrelated";

/// The production composition around the launch route and one unrelated
/// route standing for every other jobs route.
fn composed(db: &TestDb) -> Router {
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    let launchers = launcher_slots();
    let routes = router(LaunchRecordsApiState {
        pool: db.pool.clone(),
    })
    // `any`, not get/post: the request-latency route inventory reads every
    // `.route(` in the tree, test files included, and a fixture write route
    // is no owner route to time.
    .route(UNRELATED, axum::routing::any(|| async { "unrelated" }));
    let app = crate::runner_credential::mount(
        routes,
        boss_testing::scratch_dir("root-launch-route-runner"),
    );
    let app = crate::observer_credential::mount(app, observer_slots());
    let door = crate::launcher_credential::gate_door(launchers.clone());
    let app = crate::launcher_credential::mount(app, launchers);
    let gate = MachineGate::new(
        "jobs",
        &["/api/jobs/health"],
        Reading::new(Mode::Enforce, Slots::new(Some(ESTATE.into()), None, None)),
    )
    .with_doors(vec![door]);
    gated(app, Arc::new(gate))
}

fn request(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut req = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    match body {
        Some(body) => req
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    }
}

fn as_estate() -> Vec<(&'static str, &'static str)> {
    vec![(boss_core::machine_token::HEADER, ESTATE)]
}

#[tokio::test]
async fn the_composed_router_in_enforce_files_a_launch_on_the_launcher_credential_alone() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    let (status, answer) = send(composed(&db), post(&as_launcher(), body(&record))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["outcome"], "recorded");
    assert_eq!(answer["launcher"], "automation:launcher:factory-loop");
    assert_eq!(counts(&db).await, (1, 1));
    // The broker's verify-by-effect read reaches the launcher door too.
    let (status, who) = send(
        composed(&db),
        request(
            "GET",
            crate::launcher_credential::WHOAMI_PATH,
            &as_launcher(),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{who}");
    assert_eq!(who["resolved"], true);
    assert_eq!(who["actor_id"], "automation:launcher:factory-loop");
    assert!(!who.to_string().contains(CREDENTIAL));
}

/// The launcher's credential opens its two operations and nothing else:
/// every other route, method and read keeps the estate token's policy.
#[tokio::test]
async fn the_composed_router_keeps_every_other_route_under_the_estate_token() {
    let db = TestDb::new().await;
    let launcher = as_launcher();
    for (method, path) in [
        ("POST", UNRELATED),
        ("GET", UNRELATED),
        ("GET", LAUNCHES_PATH),
        ("POST", crate::launcher_credential::WHOAMI_PATH),
        ("GET", crate::observer_credential::WHOAMI_PATH),
        ("GET", crate::runner_credential::WHOAMI_PATH),
    ] {
        let (status, answer) = send(composed(&db), request(method, path, &launcher, None)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {answer}"
        );
    }
    // The estate token's policy is unchanged on those routes.
    for (method, path) in [
        ("POST", UNRELATED),
        ("GET", crate::observer_credential::WHOAMI_PATH),
    ] {
        let (status, answer) = send(composed(&db), request(method, path, &as_estate(), None)).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {answer}");
    }
    assert_eq!(counts(&db).await, (0, 0));
}

/// Only a launcher's credential, presented alone and held by one adapter's
/// slot, passes the gate on the launch route. The observer's credential
/// opens nothing there; the estate token still reaches the handler, which
/// files nothing without a launcher. Nothing is written by any of them.
#[tokio::test]
async fn the_composed_router_admits_no_other_credential_to_the_launch_route() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    let user = r#"{"id":"agent-claude","name":"x","roles":["platform-admin"],"scopes":[]}"#;
    let launcher = crate::launcher_credential::HEADER;
    for headers in [
        vec![],
        vec![("x-boss-user", user)],
        vec![(crate::observer_credential::HEADER, OBSERVER_CREDENTIAL)],
        vec![(
            launcher,
            "fixture-launcher-credential-unknown-unknown-unknown-unknown",
        )],
        vec![(launcher, CREDENTIAL), (launcher, CREDENTIAL)],
        // An estate caller is judged by the estate slots, never by a door.
        vec![
            (launcher, CREDENTIAL),
            (boss_core::machine_token::HEADER, "not-the-estate-token"),
        ],
    ] {
        let (status, answer) = send(composed(&db), post(&headers, body(&record))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{headers:?}: {answer}");
        assert!(!answer.to_string().contains(CREDENTIAL));
    }
    let (status, answer) = send(composed(&db), post(&as_estate(), body(&record))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    // Both credentials at once pass the gate as a launcher, and the route
    // still refuses the caller that is also an observer.
    let mut both = as_launcher();
    both.push((crate::observer_credential::HEADER, OBSERVER_CREDENTIAL));
    let (status, answer) = send(composed(&db), post(&both, body(&record))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(counts(&db).await, (0, 0));
}
