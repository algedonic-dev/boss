//! The attestation intake behind the REAL observer credential door, against
//! a private TestDb, never production. Each refusal is read back from
//! PostgreSQL itself: nothing retained, no pin, no fact.

use super::*;
use crate::root_invocation::observer::postgres::ATTESTED_KIND;
use crate::root_invocation::{Lifecycle, LifecycleObservation, RootBinding};
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::job::JobId;
use boss_testing::TestDb;
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::Value;
use std::path::PathBuf;
use tower::ServiceExt;
use uuid::Uuid;

const ADAPTER: &str = "fixture-factory-loop";
const OTHER_ADAPTER: &str = "fixture-app-conversation";
const CREDENTIAL: &str = "fixture-observer-credential-0123456789abcdef0123456789abcdef";
const LAUNCHER_CREDENTIAL: &str = "fixture-launcher-credential-0123456789abcdef0123456789abcdef";
const ESTATE: &str = "fixture-estate-token-0123456789abcdef0123456789abcdef";

fn observer() -> ActorId {
    crate::observer_credential::actor_of(ADAPTER)
}

/// The slot directory the broker's Secret would mount: one credential, for
/// ADAPTER's observer only.
fn slots() -> PathBuf {
    let dir = boss_testing::scratch_dir("root-attestation-intake");
    boss_testing::write_file(&dir.join(format!("{ADAPTER}.current")), CREDENTIAL);
    dir
}

/// The intake, behind the door that alone inserts an AuthenticatedObserver.
fn app(db: &TestDb) -> Router {
    crate::observer_credential::mount(
        router(AttestationIntakeState {
            pool: db.pool.clone(),
        }),
        slots(),
    )
}

/// A grant row written directly, on TestDb, including a two-adapter shape
/// `PgObserverGrantWriter` never writes itself. `#[cfg(test)]` states for
/// the write-fact pin what the parent's `mod tests;` already makes true.
#[cfg(test)]
async fn grant(db: &TestDb, observer: &ActorId, adapters: &[&str]) {
    sqlx::query("INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)")
        .bind(observer.to_string())
        .bind(adapters.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        .execute(&db.pool)
        .await
        .unwrap();
}

async fn granted_db() -> TestDb {
    let db = TestDb::new().await;
    grant(&db, &observer(), &[ADAPTER]).await;
    db
}

fn binding(adapter: &str) -> RootBinding {
    RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture-root".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(20),
        adapter: adapter.into(),
    }
}

fn attestation(adapter: &str, state: Lifecycle, evidence: u128) -> Attestation {
    Attestation {
        observer: observer(),
        harness_incarnation: Uuid::from_u128(30),
        observation: LifecycleObservation {
            binding: binding(adapter),
            state,
            observed_at: Utc::now() - Duration::seconds(1),
            evidence: Uuid::from_u128(evidence),
        },
    }
}

fn running() -> Attestation {
    attestation(ADAPTER, Lifecycle::Running, 40)
}

fn post(credential: Option<&str>, body: Value) -> Request<Body> {
    let mut req = Request::post(ATTESTATIONS_PATH).header("content-type", "application/json");
    if let Some(credential) = credential {
        req = req.header(crate::observer_credential::HEADER, credential);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

fn body(attested: &Attestation) -> Value {
    serde_json::to_value(attested).unwrap()
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

/// (pins, attestations, facts) as PostgreSQL holds them, read independently
/// of anything the route answered.
async fn counts(db: &TestDb) -> (i64, i64, i64) {
    let pins: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestation_pins")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestations")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(ATTESTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (pins, rows, facts)
}

#[tokio::test]
async fn a_credentialed_observer_files_its_adapters_attestation_with_one_fact() {
    let db = granted_db().await;
    let attested = running();
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["outcome"], "attested");
    assert_eq!(answer["observer"], observer().to_string());
    assert_eq!(answer["adapter"], ADAPTER);
    assert_eq!(answer["evidence"], Uuid::from_u128(40).to_string());
    assert_eq!(answer["kind"], ATTESTED_KIND);
    assert_eq!(counts(&db).await, (1, 1, 1));
    // The fact is signed by the observer the door authenticated.
    let payload: Value = sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = $1")
        .bind(ATTESTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(payload["_actor"], Value::String(observer().to_string()));
    let carried: Attestation = serde_json::from_value(payload["attestation"].clone()).unwrap();
    assert_eq!(carried, attested);
}

#[tokio::test]
async fn without_an_observer_credential_nothing_is_attested() {
    let db = granted_db().await;
    // An operator's asserted identity is not an observer.
    let admin = serde_json::to_string(&boss_policy_client::User {
        id: "emp-fixture-admin".into(),
        role: "platform-admin".into(),
        access_tier: boss_policy_client::AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: None,
    })
    .unwrap();
    let mut req = post(None, body(&running()));
    req.headers_mut()
        .insert("x-boss-user", admin.parse().unwrap());
    let (status, answer) = send(app(&db), req).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    // A value no slot holds authenticates no one either.
    let (status, _) = send(app(&db), post(Some("not-the-credential"), body(&running()))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn a_credential_attests_only_its_own_adapter_even_where_a_grant_reaches_further() {
    let db = TestDb::new().await;
    // A registry row granting this observer BOTH adapters: the store's
    // judgement alone would accept the other adapter's root.
    grant(&db, &observer(), &[ADAPTER, OTHER_ADAPTER]).await;
    let attested = attestation(OTHER_ADAPTER, Lifecycle::Running, 41);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn an_attestation_naming_another_observer_is_refused() {
    let db = granted_db().await;
    let mut attested = running();
    attested.observer = crate::observer_credential::actor_of(OTHER_ADAPTER);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn an_ungranted_observer_is_refused_and_nothing_is_retained() {
    let db = TestDb::new().await;
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&running()))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn an_unknown_or_stale_lifecycle_is_unproved_and_nothing_is_retained() {
    let db = granted_db().await;
    let unknown = attestation(ADAPTER, Lifecycle::Unknown, 42);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&unknown))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    let mut stale = running();
    stale.observation.observed_at = Utc::now() - Duration::hours(1);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&stale))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

/// The age the intake judges by is the one declared for every reader of an
/// observation, not a value whoever mounts the route hands it. A minute
/// either side of it, so a loaded gate drive cannot move the answer.
#[tokio::test]
async fn an_observation_is_taken_up_to_the_declared_age_and_refused_past_it() {
    let db = granted_db().await;
    let declared = crate::root_invocation::observer::lifecycle_max_age();
    let mut late = attestation(ADAPTER, Lifecycle::Running, 43);
    late.observation.observed_at = Utc::now() - declared - Duration::minutes(1);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&late))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(counts(&db).await, (0, 0, 0));
    let mut in_time = attestation(ADAPTER, Lifecycle::Running, 44);
    in_time.observation.observed_at = Utc::now() - declared + Duration::minutes(1);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&in_time))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn a_body_that_is_not_exactly_an_attestation_is_refused() {
    let db = granted_db().await;
    let mut extra = body(&running());
    extra["filed_by"] = Value::String("agent-fixture-root".into());
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), extra)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn a_refiled_attestation_reads_back_as_already_attested_and_a_changed_one_is_refused() {
    let db = granted_db().await;
    let attested = running();
    let (status, _) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::CREATED);
    // The same attestation again — a filer reconciling an unknown commit.
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "already-attested");
    // A different observation under the same evidence id is no reconcile.
    let mut changed = attested.clone();
    changed.observation.state = Lifecycle::Stopped;
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&changed))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(counts(&db).await, (1, 1, 1));
    // Once a newer observation has replaced its row, the first still
    // reconciles, and nothing is written for it.
    let newer = attestation(ADAPTER, Lifecycle::Running, 41);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&newer))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&attested))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "already-attested");
    assert_eq!(counts(&db).await, (1, 1, 2));
}

// ---------------------------------------------------------------------------
// THE ROUTE AS PRODUCTION MOUNTS IT: the observer and launcher credential
// doors, then the machine gate in `enforce` with an estate token slot and
// the observer's gate door (`boss_jobs_api.rs`), synthetic credentials only.

fn launcher_slots() -> PathBuf {
    let dir = boss_testing::scratch_dir("root-attestation-intake-launcher");
    boss_testing::write_file(&dir.join(format!("{ADAPTER}.current")), LAUNCHER_CREDENTIAL);
    dir
}

fn composed(db: &TestDb) -> Router {
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    let (observers, launchers) = (slots(), launcher_slots());
    let gate = MachineGate::new(
        "jobs",
        &["/api/jobs/health"],
        Reading::new(Mode::Enforce, Slots::new(Some(ESTATE.into()), None, None)),
    )
    .with_doors(vec![
        crate::launcher_credential::gate_door(launchers.clone()),
        crate::observer_credential::gate_door(observers.clone()),
    ]);
    let routes = router(AttestationIntakeState {
        pool: db.pool.clone(),
    });
    let app = crate::observer_credential::mount(routes, observers);
    gated(
        crate::launcher_credential::mount(app, launchers),
        Arc::new(gate),
    )
}

fn filed_with(headers: &[(&str, &str)]) -> Request<Body> {
    let mut req = post(None, body(&running()));
    for (name, value) in headers {
        req.headers_mut().append(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    req
}

#[tokio::test]
async fn behind_the_enforcing_gate_the_observer_credential_alone_files_an_attestation() {
    let db = granted_db().await;
    let observer_header = crate::observer_credential::HEADER;
    let launcher_header = crate::launcher_credential::HEADER;
    let estate_header = boss_core::machine_token::HEADER;
    for (headers, refusal) in [
        (vec![], StatusCode::UNAUTHORIZED),
        (
            vec![(launcher_header, LAUNCHER_CREDENTIAL)],
            StatusCode::UNAUTHORIZED,
        ),
        // The estate token reaches the handler, and every agent door holds
        // it, so it files nothing there.
        (vec![(estate_header, ESTATE)], StatusCode::FORBIDDEN),
    ] {
        let (status, answer) = send(composed(&db), filed_with(&headers)).await;
        assert_eq!(status, refusal, "{headers:?}: {answer}");
        assert_eq!(counts(&db).await, (0, 0, 0));
    }
    let alone = filed_with(&[(observer_header, CREDENTIAL)]);
    let (status, answer) = send(composed(&db), alone).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(answer["observer"], observer().to_string());
    assert_eq!(counts(&db).await, (1, 1, 1));
}

/// The launch route's own rule, from its other side (design b1a57de0: option
/// B, one program that starts a seat and reports its end, was declined). It
/// judges a caller that PRESENTS both credentials; one that holds both and
/// presents the observer's alone cannot be told apart here.
#[tokio::test]
async fn a_caller_that_is_also_a_launcher_attests_nothing() {
    let db = granted_db().await;
    let both = filed_with(&[
        (crate::observer_credential::HEADER, CREDENTIAL),
        (crate::launcher_credential::HEADER, LAUNCHER_CREDENTIAL),
    ]);
    let (status, answer) = send(composed(&db), both).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(counts(&db).await, (0, 0, 0));
}

/// No test runs the binary, so its one mount is held as text: the route is
/// merged exactly once, in code rather than a comment, and before the
/// observer credential door wraps the routes. Merged after it, the route
/// would never see an authenticated observer and would refuse every filing.
#[test]
fn the_jobs_api_mounts_the_intake_once_inside_the_observer_credential_door() {
    let binary = boss_testing::repo_root().join("crates/core/boss-jobs/src/bin/boss_jobs_api.rs");
    let source = std::fs::read_to_string(&binary).unwrap();
    let code = boss_testing::production_source::without_comments(&source);
    let mounts: Vec<usize> = code
        .match_indices("observer::intake::router(")
        .map(|(at, _)| at)
        .collect();
    let door = code
        .find("observer_credential::mount(")
        .expect("the binary mounts the observer credential door");
    assert_eq!(mounts.len(), 1, "the intake is mounted exactly once");
    assert!(
        mounts[0] < door,
        "the intake is merged inside the observer credential door"
    );
}

/// Design 3c174524 D4: the refusal names itself to a program, and an exact
/// refiling of what was kept before the stop still answers as it did.
#[tokio::test]
async fn a_running_filed_after_the_stop_is_answered_already_stopped() {
    let db = granted_db().await;
    let ran = running();
    let mut stopped = attestation(ADAPTER, Lifecycle::Stopped, 41);
    stopped.observation.observed_at = ran.observation.observed_at + Duration::milliseconds(1);
    for kept in [&ran, &stopped] {
        let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(kept))).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    let mut late = attestation(ADAPTER, Lifecycle::Running, 42);
    late.observation.observed_at = stopped.observation.observed_at + Duration::milliseconds(1);
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&late))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["outcome"], "refused");
    assert_eq!(answer["refusal"], "already-stopped");
    assert_eq!(answer["evidence"], Uuid::from_u128(42).to_string());
    assert_eq!(counts(&db).await, (1, 1, 2));
    for kept in [&ran, &stopped] {
        let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(kept))).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["outcome"], "already-attested");
    }
    // No other refusal says it: older news of the stop is only older news.
    let mut older = attestation(ADAPTER, Lifecycle::Stopped, 43);
    older.observation.observed_at = ran.observation.observed_at;
    let (status, answer) = send(app(&db), post(Some(CREDENTIAL), body(&older))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(answer.get("refusal").is_none(), "{answer}");
    assert_eq!(counts(&db).await, (1, 1, 2));
}
