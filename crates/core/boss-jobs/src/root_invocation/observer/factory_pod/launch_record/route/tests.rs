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
pub(in super::super) const OBSERVER_CREDENTIAL: &str =
    "fixture-observer-credential-0123456789abcdef0123456789abcd";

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

pub(in super::super) fn launch(invocation: u128, pod_uid: u128) -> LaunchRecord {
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

/// A stored row that is no launch record, put there past the store: a
/// launcher told 503 would file again for ever, so it is told another thing.
#[cfg(test)]
pub(in super::super) async fn insert_malformed(db: &TestDb, record: &LaunchRecord) {
    let mut malformed = body(record);
    malformed["extra"] = json!(1);
    sqlx::query(
        "INSERT INTO root_factory_pod_launches (invocation, pod_uid, launcher, record) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(record.binding.invocation)
    .bind(record.pod_uid)
    .bind(record.launcher.to_string())
    .bind(malformed)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_launch_met_by_a_malformed_record_is_not_told_the_store_is_down() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    insert_malformed(&db, &record).await;
    let (status, answer) = send(app(&db), post(&as_launcher(), body(&record))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(counts(&db).await, (1, 0));

    // Control: a store that really is down is the one that answers 503.
    let app = app(&db);
    db.pool.close().await;
    let (status, answer) = send(app, post(&as_launcher(), body(&record))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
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
// `enforce` with an estate token slot and the launcher's and observer's gate
// doors — with synthetic credentials only.

const ESTATE: &str = "fixture-estate-token-0123456789abcdef0123456789abcdef";
const UNRELATED: &str = "/api/jobs/fixture-unrelated";

/// The production composition around the launch route and one unrelated
/// route standing for every other jobs route.
pub(in super::super) fn composed(db: &TestDb) -> Router {
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    let launchers = launcher_slots();
    let observers = observer_slots();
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
    let observer_door = crate::observer_credential::gate_door(observers.clone());
    let app = crate::observer_credential::mount(app, observers);
    let door = crate::launcher_credential::gate_door(launchers.clone());
    let app = crate::launcher_credential::mount(app, launchers);
    let gate = MachineGate::new(
        "jobs",
        &["/api/jobs/health"],
        Reading::new(Mode::Enforce, Slots::new(Some(ESTATE.into()), None, None)),
    )
    .with_doors(vec![door, observer_door]);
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

// THE READ (2026-12-15): the observer asks which pod one invocation was
// launched as, over the same two compositions.

fn as_observer() -> Vec<(&'static str, &'static str)> {
    vec![(crate::observer_credential::HEADER, OBSERVER_CREDENTIAL)]
}

fn ask(headers: &[(&str, &str)], invocation: Uuid) -> Request<Body> {
    let path = format!("{LAUNCHES_PATH}?invocation={invocation}");
    request("GET", &path, headers, None)
}

pub(in super::super) async fn kept(db: &TestDb, record: &LaunchRecord) {
    let (status, answer) = send(app(db), post(&as_launcher(), body(record))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}

/// On its own credential alone, through the gate in `enforce`: the record
/// comes back whole and names the invocation asked about, and the read
/// writes nothing.
#[tokio::test]
async fn the_composed_router_in_enforce_answers_the_observer_the_launch_it_asks_about() {
    let db = TestDb::new().await;
    let (asked, other) = (launch(20, 30), launch(21, 31));
    kept(&db, &other).await;
    kept(&db, &asked).await;
    let invocation = asked.binding.invocation;
    let (status, answer) = send(composed(&db), ask(&as_observer(), invocation)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({
            "outcome": "recorded",
            "invocation": invocation,
            "launch": body(&asked),
        })
    );
    assert_eq!(counts(&db).await, (2, 2));
}

/// No record is the handler's own named answer about this invocation, so a
/// 404 from anything in front of the route cannot be read as one.
#[tokio::test]
async fn an_invocation_with_no_launch_is_answered_by_name() {
    let db = TestDb::new().await;
    kept(&db, &launch(21, 31)).await;
    let invocation = Uuid::from_u128(20);
    let (status, answer) = send(composed(&db), ask(&as_observer(), invocation)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["outcome"], "not-recorded");
    assert_eq!(answer["invocation"], invocation.to_string());
    assert!(answer.get("launch").is_none(), "{answer}");
}

/// A record that cannot be read and a store that cannot be asked are told
/// apart, and neither is ever "not recorded".
#[tokio::test]
async fn an_unreadable_launch_and_an_outage_are_neither_each_other_nor_no_launch() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    insert_malformed(&db, &record).await;
    let invocation = record.binding.invocation;
    let (status, answer) = send(composed(&db), ask(&as_observer(), invocation)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    assert_eq!(answer["outcome"], "malformed");
    assert_eq!(answer["invocation"], invocation.to_string());

    let app = composed(&db);
    db.pool.close().await;
    let (status, answer) = send(app, ask(&as_observer(), invocation)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["outcome"], "unavailable");
    assert_eq!(answer["invocation"], invocation.to_string());
}

/// No credential, a typed agent id, an unknown value, the launcher's own
/// and two observer headers stop at the gate. The estate token passes it
/// and is told nothing by the handler: every seat's door holds that token.
#[tokio::test]
async fn only_a_presented_observer_credential_reads_a_launch() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    kept(&db, &record).await;
    let invocation = record.binding.invocation;
    let observer = crate::observer_credential::HEADER;
    let user = r#"{"id":"agent-claude","name":"x","roles":["platform-admin"],"scopes":[]}"#;
    let told_nothing = |answer: &Value| {
        assert!(!answer.to_string().contains(&record.pod_name), "{answer}");
        assert!(!answer.to_string().contains(OBSERVER_CREDENTIAL));
    };
    for headers in [
        vec![],
        vec![("x-boss-user", user)],
        vec![(
            observer,
            "fixture-observer-credential-unknown-unknown-unknown-unkn",
        )],
        vec![
            (observer, OBSERVER_CREDENTIAL),
            (observer, OBSERVER_CREDENTIAL),
        ],
        as_launcher(),
    ] {
        let (status, answer) = send(composed(&db), ask(&headers, invocation)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{headers:?}: {answer}");
        told_nothing(&answer);
    }
    let mut both = as_observer();
    both.extend(as_launcher());
    for headers in [as_estate(), both] {
        let (status, answer) = send(composed(&db), ask(&headers, invocation)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?}: {answer}");
        assert_eq!(answer["outcome"], "refused");
        told_nothing(&answer);
    }
}

/// A credential speaks for its own adapter's roots alone.
#[tokio::test]
async fn another_adapters_observer_is_not_told_a_factory_launch() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    kept(&db, &record).await;
    let slots = boss_testing::scratch_dir("root-launch-route-other-observer");
    let other = "fixture-observer-credential-fedcba9876543210fedcba9876543";
    boss_testing::write_file(&slots.join("app-conversation.current"), other);
    let app = crate::observer_credential::mount(
        router(LaunchRecordsApiState {
            pool: db.pool.clone(),
        }),
        slots,
    );
    let headers = [(crate::observer_credential::HEADER, other)];
    let (status, answer) = send(app, ask(&headers, record.binding.invocation)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert!(!answer.to_string().contains(&record.pod_name), "{answer}");
}

/// A read names exactly one invocation. Anything else is refused before the
/// store is asked, and is never answered as an invocation with no launch.
#[tokio::test]
async fn a_read_that_does_not_name_one_invocation_is_refused() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    kept(&db, &record).await;
    let id = record.binding.invocation;
    for query in [
        String::new(),
        "?invocation=".into(),
        "?invocation=please".into(),
        format!("?pod_uid={}", record.pod_uid),
        format!("?invocation={id}&invocation={id}"),
        format!("?invocation={id}&limit=1"),
    ] {
        let path = format!("{LAUNCHES_PATH}{query}");
        let (status, answer) =
            send(composed(&db), request("GET", &path, &as_observer(), None)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {answer}");
        assert_eq!(answer["outcome"], "refused", "{path}");
        assert!(!answer.to_string().contains("please"), "{answer}");
    }
}

// THE LIST (design 3c174524 D1): which launches are still to be watched,
// over the production composition.

fn list(headers: &[(&str, &str)], query: &str) -> Request<Body> {
    let path = format!("{LAUNCHES_PATH}?list=unfinished{query}");
    request("GET", &path, headers, None)
}

#[tokio::test]
async fn the_observer_is_listed_its_unfinished_launches_and_the_page_it_asked_for() {
    let db = TestDb::new().await;
    let page = |after: Option<Uuid>, unfinished: &[Uuid]| {
        json!({
            "outcome": "listed",
            "adapter": FACTORY_LOOP_ADAPTER,
            "after": after,
            "unfinished": unfinished,
            "cut": false,
        })
    };
    let (status, answer) = send(composed(&db), list(&as_observer(), "")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, page(None, &[]));

    let (one, two) = (launch(20, 30), launch(21, 31));
    kept(&db, &one).await;
    kept(&db, &two).await;
    let (one, two) = (one.binding.invocation, two.binding.invocation);
    let (_, answer) = send(composed(&db), list(&as_observer(), "")).await;
    assert_eq!(answer, page(None, &[one, two]));
    let on = format!("&after={one}");
    let (_, answer) = send(composed(&db), list(&as_observer(), &on)).await;
    assert_eq!(answer, page(Some(one), &[two]));
    // It wrote nothing: two launches, and the two facts of their filing.
    assert_eq!(counts(&db).await, (2, 2));
}

/// The same callers the read of one launch refuses, refused the same way.
#[tokio::test]
async fn only_a_presented_observer_credential_is_listed_anything() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    kept(&db, &record).await;
    let id = record.binding.invocation.to_string();
    let mut both = as_observer();
    both.extend(as_launcher());
    for (headers, refusal) in [
        (vec![], StatusCode::UNAUTHORIZED),
        (as_launcher(), StatusCode::UNAUTHORIZED),
        (as_estate(), StatusCode::FORBIDDEN),
        (both, StatusCode::FORBIDDEN),
    ] {
        let (status, answer) = send(composed(&db), list(&headers, "")).await;
        assert_eq!(status, refusal, "{headers:?}: {answer}");
        assert!(!answer.to_string().contains(&id), "{answer}");
    }
}

#[tokio::test]
async fn another_adapters_observer_is_listed_no_factory_launch() {
    let db = TestDb::new().await;
    let record = launch(20, 30);
    kept(&db, &record).await;
    let slots = boss_testing::scratch_dir("root-launch-list-other-observer");
    let other = "fixture-observer-credential-fedcba9876543210fedcba9876543";
    boss_testing::write_file(&slots.join("app-conversation.current"), other);
    let app = crate::observer_credential::mount(
        router(LaunchRecordsApiState {
            pool: db.pool.clone(),
        }),
        slots,
    );
    let headers = [(crate::observer_credential::HEADER, other)];
    let (status, answer) = send(app.clone(), list(&headers, "")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["adapter"], "app-conversation");
    assert_eq!(answer["unfinished"], json!([]));
    // Nor does it learn that the launch exists: an unknown one answers the
    // same.
    let mut answers = Vec::new();
    for after in [record.binding.invocation, Uuid::from_u128(404)] {
        answers.push(send(app.clone(), list(&headers, &format!("&after={after}"))).await);
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(answers[0].1["outcome"], "refused");
}

#[tokio::test]
async fn a_store_that_cannot_be_read_is_never_an_empty_list() {
    let db = TestDb::new().await;
    let app = composed(&db);
    db.pool.close().await;
    let after = format!("&after={}", Uuid::from_u128(20));
    for query in ["", after.as_str()] {
        let (status, answer) = send(app.clone(), list(&as_observer(), query)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
        assert_eq!(answer["outcome"], "unavailable");
        assert!(answer.get("unfinished").is_none(), "{answer}");
    }
}

#[tokio::test]
async fn a_list_asked_for_in_any_other_shape_is_refused() {
    let db = TestDb::new().await;
    kept(&db, &launch(20, 30)).await;
    let id = Uuid::from_u128(20);
    for query in [
        "?list=all".into(),
        "?list=".into(),
        format!("?after={id}"),
        format!("?invocation={id}&list=unfinished"),
        format!("?invocation={id}&after={id}"),
        "?list=unfinished&after=please".into(),
        format!("?list=unfinished&after={id}&after={id}"),
        "?list=unfinished&list=unfinished".into(),
        "?list=unfinished&adapter=app-conversation".into(),
        "?list=unfinished&limit=1".into(),
    ] {
        let path = format!("{LAUNCHES_PATH}{query}");
        let (status, answer) =
            send(composed(&db), request("GET", &path, &as_observer(), None)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {answer}");
        assert_eq!(answer["outcome"], "refused", "{path}");
        assert!(!answer.to_string().contains("please"), "{answer}");
    }
}
