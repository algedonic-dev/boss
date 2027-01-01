//! 87f1c86a: a parked car whose commits landed inside ANOTHER car
//! closes through its own terminal — `landed-twin` — carrying the proof,
//! with its hold released; a car replaced by another closes through
//! `abandoned`, naming its successor.
//!
//! What happened (2026-09-24): four parked cars were twins of work that
//! had landed in train #634 inside other cars, or had been replaced by a
//! rebuild. No terminal said so and no verb could close them, so they
//! were held by hand and the dock read HELD 4 until someone closed them
//! by hand. `boss car retire` is the verb; this pins the half of it the
//! PROTOCOL owns, against the real router and the real platform bundle:
//! the exact writes `boss_jobs::car_retire::retire_writes` returns, in
//! the order the CLI performs them, close the car with the outcome, the
//! evidence on the step, and the hold gone.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::car_retire::{RetireWrite, Retirement, Retirer, retire_writes};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{
    Action, Decision, FakePolicyClient, PolicyClient, PolicyClientError, Predicate, Resource,
    Scope, User,
};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

struct AdminRoster;

#[async_trait]
impl RosterLookup for AdminRoster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(match role {
            "platform-admin" => vec!["emp-bootstrap-admin".to_string()],
            _ => Vec::new(),
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-bootstrap-admin")
    }
    async fn native_person_exists(&self, id: &str) -> Result<bool, String> {
        Ok(id.starts_with("emp-"))
    }
}

fn admin_header() -> String {
    header("emp-bootstrap-admin")
}

fn header(who: &str) -> String {
    json!({
        "id": who,
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

type Act = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

/// The policy, with one act run the next time a job write asks to pass:
/// after a close judged its car, before its marker is written. It answers
/// whether that write may go on.
struct Between {
    policy: FakePolicyClient,
    act: std::sync::Mutex<Option<Act>>,
}

impl Between {
    fn at_the_marker(&self, act: impl Future<Output = bool> + Send + 'static) {
        *self.act.lock().unwrap() = Some(Box::pin(act));
    }
}

#[async_trait]
impl PolicyClient for Between {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<Decision, PolicyClientError> {
        if action == Action::Update && resource == Resource::job() {
            let act = self.act.lock().unwrap().take();
            if let Some(act) = act
                && !act.await
            {
                return Ok(Decision::Deny {
                    reason: "cut short".into(),
                });
            }
        }
        self.policy.check(user, action, resource).await
    }

    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<Predicate, PolicyClientError> {
        self.policy.scope_predicate(user, resource).await
    }
}

fn app() -> axum::Router {
    app_and_jobs().0
}

fn app_and_jobs() -> (axum::Router, Arc<InMemoryJobs>, Arc<Between>) {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    // The real platform bundle: a fixture copy would pass while the
    // shipped ship-a-change had no such terminal.
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let jobs = Arc::new(InMemoryJobs::new());
    let between = Arc::new(Between {
        act: Default::default(),
        policy: FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    });
    let policy: Arc<dyn PolicyClient> = between.clone();
    // The dock the yard draws its held cars from.
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    let mut dock = boss_jobs::StationSpec::draft(
        "loading-dock",
        "Loading dock",
        boss_jobs::StationKind::Group,
        boss_jobs::station_queue::StationPredicate {
            kind: Some("ship-a-change".into()),
            status: Some(boss_core::job::JobStatus::Open),
            metadata_present: vec!["branch".into()],
            step: Some(boss_jobs::station_queue::StepMatch {
                slug: Some("review".into()),
                status_in: vec![
                    boss_core::job::StepStatus::Ready,
                    boss_core::job::StepStatus::Active,
                ],
                metadata_unmarked: vec!["hold".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    dock.status = boss_jobs::registry::WorkflowStatus::Active;
    stations.seed(dock).unwrap();
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        stations: Some(stations),
        agents: Some(Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-codex", ["codex@algedonic.dev"]),
        )),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs, between)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    send_as(app, "emp-bootstrap-admin", method, uri, body).await
}

async fn send_as(
    app: &axum::Router,
    who: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", header(who))
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.clone().oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, json)
}

/// [`send`] carrying the keys a write judged, in the merge door's
/// `x-boss-expect-metadata` header — the way `boss car fold` sends it.
async fn send_expecting(
    app: &axum::Router,
    uri: &str,
    body: Value,
    expect: &serde_json::Map<String, Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("PATCH")
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", admin_header())
        .header(
            boss_jobs::step_metadata_write::EXPECT_HEADER,
            boss_jobs::step_metadata_write::expectation_header(expect),
        )
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, json)
}

async fn get_job(app: &axum::Router, id: &str) -> Value {
    let (status, job) = send(app, "GET", &format!("/api/jobs/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "read failed: {job}");
    job
}

fn slug<'a>(job: &'a Value, slug: &str) -> &'a Value {
    job["steps"]
        .as_array()
        .and_then(|s| s.iter().find(|x| x["spec_slug"] == slug))
        .unwrap_or_else(|| panic!("no step {slug:?} in {job:#}"))
}

/// A car at the dock, HELD: scope, build and gate completed the way the
/// surfaces complete them, review open with a hold on it.
async fn held_car(app: &axum::Router, branch: &str) -> String {
    let (status, job) = send(
        app,
        "POST",
        "/api/jobs",
        Some(json!({
            "kind": "ship-a-change",
            "subject": { "subject_kind": "custom", "id": branch },
            "title": "A car whose commits rode inside another",
            "owner_id": "emp-bootstrap-admin",
            "priority": "standard",
            "status": "open",
            "metadata": { "branch": branch },
            "tags": ["test"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    let id = job["id"].as_str().expect("job id").to_string();
    for _ in 0..6 {
        let current = get_job(app, &id).await;
        let actionable: Vec<Value> = current["steps"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s["spec_slug"] != "review")
            .filter(|s| s["status"] == "ready" || s["status"] == "active")
            .collect();
        if actionable.is_empty() {
            break;
        }
        for s in actionable {
            // The required fields go through the step merge door, then
            // the status alone through the PUT: the PUT refuses any body
            // carrying metadata since e39a9d2a, so a completion is two
            // writes, as every surface now makes it.
            let step_path = format!("/api/jobs/{id}/steps/{}", s["id"].as_str().unwrap());
            let mut required = serde_json::Map::new();
            for f in s["fields"].as_array().into_iter().flatten() {
                if f["required"].as_bool() == Some(true) {
                    let name = f["name"].as_str().unwrap_or_default();
                    required.insert(name.to_string(), json!("x"));
                }
            }
            if !required.is_empty() {
                let (status, body) = send(
                    app,
                    "PATCH",
                    &format!("{step_path}/metadata"),
                    Some(Value::Object(required)),
                )
                .await;
                assert!(
                    status.is_success(),
                    "writing {}'s fields: {status} {body}",
                    s["title"]
                );
            }
            let (status, body) = send(
                app,
                "PUT",
                &step_path,
                Some(json!({ "status": "completed" })),
            )
            .await;
            assert!(
                status.is_success(),
                "completing {}: {status} {body}",
                s["title"]
            );
        }
    }
    let parked = get_job(app, &id).await;
    let review = slug(&parked, "review")["id"].as_str().unwrap().to_string();
    assert_eq!(slug(&parked, "review")["status"], "ready", "{parked:#}");
    let (status, body) = send(
        app,
        "PATCH",
        &format!("/api/jobs/{id}/steps/{review}/metadata"),
        Some(json!({ "hold": "Duplicate: its commits ride inside a newer green car" })),
    )
    .await;
    assert!(status.is_success(), "hold: {status} {body}");
    id
}

/// The plan `retire_writes` returns, performed as `by` in the plan's own
/// order ([`boss_jobs::car_retire::RetireWrites::in_order`]) — the walk
/// `boss car retire` and `jobs.retire_folded_cars` both make of it. Until
/// 2026-12-12 this was a third hand-written copy of that order, and it
/// sent the hold's lift unjudged, which neither of them does (backlog
/// 6e6ab9ac (c)).
async fn retire(app: &axum::Router, id: &str, r: &Retirement, by: Retirer) -> Value {
    let car = get_job(app, id).await;
    let w = retire_writes(&car, r).expect("the held car is retirable");
    assert!(w.held_review.is_some(), "the car is held");
    for write in w.in_order(&car, by) {
        let (status, body) = match &write {
            RetireWrite::Evidence(outcome) => {
                let evidence = Some(outcome.metadata.clone());
                send(app, "PATCH", &outcome.merge_path(id), evidence).await
            }
            RetireWrite::Unfold(judged) | RetireWrite::LiftHold(judged) => {
                let path = format!("/api/jobs/{id}/steps/{}/metadata", judged.review_step);
                send_expecting(app, &path, judged.body.clone(), &judged.expect).await
            }
            RetireWrite::Marker(marker) => {
                let path = format!("/api/jobs/{id}/metadata");
                send(app, "PATCH", &path, Some((*marker).clone())).await
            }
            RetireWrite::Complete(outcome) => {
                let marked = get_job(app, id).await;
                assert!(!w.completed(&marked), "{marked:#}");
                assert_eq!(
                    slug(&marked, r.outcome_slug())["status"],
                    "ready",
                    "the marker readies the terminal: {marked:#}"
                );
                let completed = Some(outcome.status_body.clone());
                send(app, "PUT", &outcome.status_path(id), completed).await
            }
        };
        assert!(status.is_success(), "{write:?}: {status} {body}");
    }
    let after = get_job(app, id).await;
    assert!(w.completed(&after), "{after:#}");
    after
}

#[tokio::test]
async fn a_landed_twin_closes_through_its_own_terminal_with_the_proof() {
    let app = app();
    let id = held_car(&app, "feat/a-region-owns-its-page-2-rerail").await;
    let closed = retire(
        &app,
        &id,
        &Retirement::CarriedBy {
            by: "feat/it-shop-floor-actors-and-a-plant-strip-2-rerail".into(),
            evidence: "697951cd carried as 2213c8f7".into(),
        },
        Retirer::Person,
    )
    .await;

    assert_eq!(closed["status"], "closed", "{closed:#}");
    assert_eq!(closed["metadata"]["outcome"], "landed-twin");
    let twin = slug(&closed, "landed-twin");
    assert_eq!(twin["status"], "completed");
    assert_eq!(
        twin["metadata"]["carried_by"],
        "feat/it-shop-floor-actors-and-a-plant-strip-2-rerail"
    );
    assert_eq!(twin["metadata"]["evidence"], "697951cd carried as 2213c8f7");
    assert_eq!(
        twin["metadata"]["outcome_kind"], "completed",
        "the work landed — a twin is not an abort"
    );
    for not_taken in ["merged", "abandoned", "settled", "review", "proven"] {
        assert_eq!(slug(&closed, not_taken)["status"], "skipped", "{not_taken}");
    }
    assert!(
        slug(&closed, "review")["metadata"].get("hold").is_none(),
        "the hold came off before the close froze the review step: {closed:#}"
    );
}

/// The terminal cannot be reached without the proof: its two fields are
/// REQUIRED at done, so completing it bare is refused.
#[tokio::test]
async fn a_landed_twin_without_its_proof_is_refused() {
    let app = app();
    let id = held_car(&app, "feat/delete-the-used-device-shop-engine-2").await;
    let (status, body) = send(
        &app,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        Some(json!({ "landed_twin": "true" })),
    )
    .await;
    assert!(status.is_success(), "marker: {status} {body}");
    let car = get_job(&app, &id).await;
    let twin = slug(&car, "landed-twin");
    assert_eq!(twin["status"], "ready");
    let (status, body) = send(
        &app,
        "PUT",
        &format!("/api/jobs/{id}/steps/{}", twin["id"].as_str().unwrap()),
        Some(json!({ "status": "completed" })),
    )
    .await;
    assert!(
        status.is_client_error(),
        "a twin terminal with no carrier and no proof must be refused: {status} {body}"
    );
    assert_eq!(get_job(&app, &id).await["status"], "open");
}

/// 6e6ab9ac, design 2f75d67d Q1: a FOLDED car's hold is lifted by no
/// one through the step merge door — the door every bare release, strike
/// release and hand PATCH reaches, a person's included — and the refusal
/// names the carrier. Two roads take it off, both recorded: the
/// retirement its carrier's landing owes it (which writes the unfold
/// before it lifts the hold, so the same door lets it through), and an
/// explicit undo, after which the car is still held and releases as any
/// held car does.
#[tokio::test]
async fn a_folded_cars_hold_comes_off_only_through_its_retirement_or_an_undo() {
    use boss_jobs::car_fold::{FOLD_EVIDENCE, FOLDED_INTO, UNFOLDED, unfold_body};
    let carrier = "a4d3f84e-0000-4000-8000-000000000000";
    let app = app();
    let fold = |id: String| {
        let app = app.clone();
        async move {
            let car = get_job(&app, &id).await;
            let review = slug(&car, "review")["id"].as_str().unwrap().to_string();
            let (status, body) = send(
                &app,
                "PATCH",
                &format!("/api/jobs/{id}/steps/{review}/metadata"),
                Some(json!({ FOLDED_INTO: carrier, FOLD_EVIDENCE: "1 commit(s) carried" })),
            )
            .await;
            assert!(status.is_success(), "fold: {status} {body}");
            id
        }
    };
    let release = |id: String| {
        let app = app.clone();
        async move {
            let car = get_job(&app, &id).await;
            let review = slug(&car, "review")["id"].as_str().unwrap().to_string();
            send(
                &app,
                "PATCH",
                &format!("/api/jobs/{id}/steps/{review}/metadata"),
                Some(json!({ "hold": null })),
            )
            .await
        }
    };

    let id = fold(held_car(&app, "fix/the-gate-builds-the-web-app-once").await).await;
    let (status, body) = release(id.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains("folded into car a4d3f84e"),
        "the refusal names the carrier: {body}"
    );
    let car = get_job(&app, &id).await;
    assert!(
        slug(&car, "review")["metadata"]["hold"].is_string(),
        "nothing was written: {car:#}"
    );

    // The undo: recorded, and the car stays held until released.
    let unfold = unfold_body(&car, "emp-bootstrap-admin", "t", "no longer paired").unwrap();
    let review = slug(&car, "review")["id"].as_str().unwrap().to_string();
    let (status, body) = send(
        &app,
        "PATCH",
        &format!("/api/jobs/{id}/steps/{review}/metadata"),
        Some(unfold),
    )
    .await;
    assert!(status.is_success(), "undo: {status} {body}");
    let car = get_job(&app, &id).await;
    let review_md = &slug(&car, "review")["metadata"];
    assert!(review_md.get(FOLDED_INTO).is_none(), "{car:#}");
    assert_eq!(review_md[UNFOLDED]["from"], carrier);
    assert!(slug(&car, "review")["metadata"]["hold"].is_string());
    let (status, body) = release(id.clone()).await;
    assert!(
        status.is_success(),
        "an undone fold releases: {status} {body}"
    );

    // The retirement: it unfolds before it lifts, and closes the car —
    // a person's and the machine's alike.
    for by in [Retirer::Person, Retirer::Machine] {
        let branch = format!("fix/bun-cache-on-the-seed-volume-twin-{by:?}");
        let id = fold(held_car(&app, &branch).await).await;
        let closed = retire(
            &app,
            &id,
            &Retirement::CarriedBy {
                by: carrier.into(),
                evidence: "1 commit(s) carried by car a4d3f84e".into(),
            },
            by,
        )
        .await;
        assert_eq!(closed["status"], "closed", "{by:?}: {closed:#}");
        assert_eq!(closed["metadata"]["outcome"], "landed-twin");
        let review_md = &slug(&closed, "review")["metadata"];
        assert!(review_md.get(FOLDED_INTO).is_none(), "{by:?}: {closed:#}");
        assert_eq!(review_md[UNFOLDED]["from"], carrier);
        assert!(review_md.get("hold").is_none(), "{by:?}: {closed:#}");
    }
}

/// A carrier head the fold proves on, in full (review 8d84d014 F1).
const CARRIER_HEAD: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

fn proof_at(carrier_head: &str) -> boss_jobs::car_fold::FoldProof {
    boss_jobs::car_fold::FoldProof {
        evidence: "1 commit(s) carried".into(),
        source_head: "5005ce005005ce005005ce005005ce005005ce00".into(),
        carrier_head: carrier_head.into(),
    }
}

/// `id` given a green receipt landing `head`, the way a re-gate's
/// `regate_receipt` lands on a car at the dock.
async fn landing(app: &axum::Router, id: String, head: &str) -> String {
    let (status, body) = send(
        app,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        Some(json!({ "regate_receipt": { "head": head } })),
    )
    .await;
    assert!(status.is_success(), "receipt: {status} {body}");
    id
}

/// REVIEW 8d84d014 F2, at the real merge door: a retirement planned on
/// fold A, sent after A was undone and fold B committed, is REFUSED whole
/// — B's marker, proof, claim and heads stand, and the hold stays on.
/// The first cut's unjudged unfold cleared B with A's evidence.
#[tokio::test]
async fn a_retirement_planned_on_an_old_fold_cannot_erase_a_newer_one() {
    use boss_jobs::car_fold::{FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS, FOLDED_INTO};
    let app = app();
    let id = held_car(&app, "fix/fold-retire-race").await;
    let car = get_job(&app, &id).await;
    let review = slug(&car, "review")["id"].as_str().unwrap().to_string();
    let path = format!("/api/jobs/{id}/steps/{review}/metadata");
    let mark = |into: &str, claim: &str, head: &str| {
        json!({ FOLDED_INTO: into, FOLD_EVIDENCE: format!("carried by {into}"),
                FOLD_CLAIM: claim, FOLD_HEADS: {"source": "s", "carrier": head} })
    };
    let a = "a0000000-0000-4000-8000-000000000000";
    let b = "b0000000-0000-4000-8000-000000000000";
    let (status, body) = send(&app, "PATCH", &path, Some(mark(a, "t1", "h1"))).await;
    assert!(status.is_success(), "fold A: {status} {body}");
    let as_read = get_job(&app, &id).await;
    let w = retire_writes(
        &as_read,
        &Retirement::CarriedBy {
            by: a.into(),
            evidence: "1 commit(s) carried by car a0000000".into(),
        },
    )
    .expect("the folded car is retirable");
    let unfold = w
        .unfold
        .clone()
        .expect("the retirement ends the fold it read");

    // A is undone and B committed before the retirement's write.
    let (status, body) = send(&app, "PATCH", &path, Some(mark(b, "t2", "h2"))).await;
    assert!(status.is_success(), "fold B: {status} {body}");

    let (status, body) = send_expecting(&app, &path, unfold.body.clone(), &unfold.expect).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let after = get_job(&app, &id).await;
    let review_md = &slug(&after, "review")["metadata"];
    assert_eq!(review_md[FOLDED_INTO], json!(b), "{after:#}");
    assert_eq!(review_md[FOLD_CLAIM], json!("t2"));
    assert_eq!(review_md[FOLD_HEADS]["carrier"], json!("h2"));
    assert!(
        review_md["hold"].is_string(),
        "the hold stays on: {after:#}"
    );
}

/// THE RACE (review e1dfd7f8 P1, Codex 2026-11-14). `boss car fold`
/// reads both cars, then runs a git proof that can take minutes, then
/// writes. The first cut planned on that first read: a car that read
/// HELD got no hold write, only the marker, so a legitimate release
/// landing during the proof (legitimate: no fold existed yet) left a car
/// the verb then acknowledged as folded standing UNHELD, free to board on
/// its own — the 10-16 slip the fold exists to stop.
///
/// Now the fold is ONE judged write on the review step, beside the hold.
/// Driven at the real writes, through the real router: the release lands
/// after the read and the planned write is refused whole, nothing
/// written; planned again on a fresh read it carries a hold of its own
/// and lands folded AND held. The other order is fenced too: a release
/// judged on the step before the fold landed is refused at its write.
#[tokio::test]
async fn a_release_during_the_fold_proof_cannot_leave_the_fold_unheld() {
    use boss_jobs::car_fold::{CARRIES, FOLDED_INTO, claim_writes, fold_writes};
    let app = app();
    let id = held_car(&app, "fix/fold-race-source").await;
    let carrier = landing(
        &app,
        held_car(&app, "fix/fold-race-carrier").await,
        CARRIER_HEAD,
    )
    .await;
    let proof = proof_at(CARRIER_HEAD);
    // The fold's first write: the car claimed on its carrier, judged on
    // the carrier being unfolded (review c975bf9e P2).
    let claim = claim_writes(
        &get_job(&app, &id).await,
        &get_job(&app, &carrier).await,
        "t1",
        &proof,
    )
    .unwrap();
    let carrier_path = format!("/api/jobs/{carrier}/steps/{}/metadata", claim.review_step);
    let (status, body) =
        send_expecting(&app, &carrier_path, claim.body.clone(), &claim.expect).await;
    assert!(status.is_success(), "the claim: {status} {body}");
    assert_eq!(
        slug(&get_job(&app, &carrier).await, "review")["metadata"][CARRIES][&id],
        json!({"branch": "fix/fold-race-source", "claims": ["t1"], "head": CARRIER_HEAD})
    );
    let snapshot = get_job(&app, &id).await;
    let carrier_snapshot = get_job(&app, &carrier).await;
    let writes = fold_writes(&snapshot, &carrier_snapshot, &proof, "t1").unwrap();
    assert!(
        writes.body.get("hold").is_none(),
        "a held car keeps its own hold: {writes:?}"
    );
    let path = format!("/api/jobs/{id}/steps/{}/metadata", writes.review_step);

    // The proof is running; a release lands.
    let (status, body) = send(&app, "PATCH", &path, Some(json!({ "hold": null }))).await;
    assert!(
        status.is_success(),
        "the release before any fold: {status} {body}"
    );

    // The fold's write, planned on the first read: refused, nothing written.
    let (status, body) = send_expecting(&app, &path, writes.body.clone(), &writes.expect).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let after = get_job(&app, &id).await;
    let review_md = &slug(&after, "review")["metadata"];
    assert!(
        review_md.get(FOLDED_INTO).is_none(),
        "no fold was recorded on a hold that moved: {after:#}"
    );

    // Planned again on a fresh read: it holds the car in the same write.
    let fresh = fold_writes(&after, &get_job(&app, &carrier).await, &proof, "t1").unwrap();
    let (status, body) = send_expecting(&app, &path, fresh.body.clone(), &fresh.expect).await;
    assert!(
        status.is_success(),
        "the fold on a fresh read: {status} {body}"
    );
    let folded = get_job(&app, &id).await;
    let review_md = &slug(&folded, "review")["metadata"];
    assert_eq!(review_md[FOLDED_INTO], json!(carrier));
    assert!(
        review_md["hold"]
            .as_str()
            .is_some_and(|h| h.contains(&carrier[..8])),
        "the fold is recorded and its car is HELD, naming the carrier: {folded:#}"
    );

    // A release judged before the fold (the hold on, no fold), landing
    // after it: refused. Over one router the door's own read already sees
    // the fold; the judgement the release carries is refused on
    // `folded_into` as well, which is what fences a release whose read
    // came first (`car_release`'s unit pin holds that key in its
    // judgement).
    let before_the_fold = boss_jobs::car_release::release_write_expectation(&after);
    let mut stale = before_the_fold.clone();
    stale.insert("hold".into(), review_md["hold"].clone());
    let (status, body) = send_expecting(&app, &path, json!({ "hold": null }), &stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let still = get_job(&app, &id).await;
    assert!(
        slug(&still, "review")["metadata"]["hold"].is_string(),
        "a folded car's hold stays on: {still:#}"
    );
}

#[tokio::test]
async fn a_superseded_car_closes_through_abandoned_naming_its_successor() {
    let app = app();
    let id = held_car(&app, "feat/it-phone-strip-map").await;
    let closed = retire(
        &app,
        &id,
        &Retirement::SupersededBy {
            by: "d4439bcf-5e48-4010-856b-4a94ffa54ccc".into(),
            evidence: "feat/it-phone-strip-map-2 names the same item".into(),
        },
        Retirer::Person,
    )
    .await;
    assert_eq!(closed["status"], "closed", "{closed:#}");
    assert_eq!(closed["metadata"]["outcome"], "abandoned");
    assert_eq!(
        closed["metadata"]["superseded_by"],
        "d4439bcf-5e48-4010-856b-4a94ffa54ccc"
    );
    assert_eq!(
        slug(&closed, "abandoned")["metadata"]["superseded_by"],
        "d4439bcf-5e48-4010-856b-4a94ffa54ccc"
    );
    assert!(slug(&closed, "review")["metadata"].get("hold").is_none());
}

/// 058719b6: a held car whose approach a review rejected, and a recorded
/// decision withdrew, closes through `abandoned` with no successor — the
/// review and the decision on the terminal and the job. Car 4efa1607 stood
/// held at the dock on 2026-12-13 with no door that could close it.
#[tokio::test]
async fn a_rejected_car_closes_through_abandoned_naming_its_review_and_decision() {
    let app = app();
    let id = held_car(&app, "fix/the-gate-refuses-a-commit-signed-as-another-seat").await;
    // A review hold is bound to the head it waits on, and a rejection to
    // the head its review judged (review 4cfc2534 F2).
    let head = "d3e3a5e61e26117152ebf60837ac2c9c90e797fd";
    let review_step = slug(&get_job(&app, &id).await, "review")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, body) = send(
        &app,
        "PATCH",
        &format!("/api/jobs/{id}/steps/{review_step}/metadata"),
        Some(json!({ "hold_sha": head })),
    )
    .await;
    assert!(status.is_success(), "hold_sha: {status} {body}");
    let closed = retire(
        &app,
        &id,
        &Retirement::Rejected {
            review: "1e70e4e6-a2da-40e5-9c37-daeffb395833".into(),
            decision: "26da759c-f8e7-4518-bd75-7aee5a20b2f5".into(),
            decided_by: "emp-david".into(),
            head: head.into(),
            reason: "withdrawn; the root fix is the pod's git config".into(),
            evidence: "review 1e70e4e6 judged it `changes`; withdrawn".into(),
        },
        Retirer::Person,
    )
    .await;
    assert_eq!(closed["status"], "closed", "{closed:#}");
    assert_eq!(closed["metadata"]["outcome"], "abandoned");
    assert_eq!(
        closed["metadata"]["rejected_by_review"],
        "1e70e4e6-a2da-40e5-9c37-daeffb395833"
    );
    let terminal = &slug(&closed, "abandoned")["metadata"];
    assert_eq!(
        terminal["abandon_decision"],
        "26da759c-f8e7-4518-bd75-7aee5a20b2f5"
    );
    assert_eq!(terminal["abandon_decided_by"], "emp-david");
    assert_eq!(terminal["rejected_at_head"], head);
    assert_eq!(closed["metadata"]["abandon_decided_by"], "emp-david");
    assert_eq!(
        closed["metadata"]["abandon_reason"],
        "withdrawn; the root fix is the pod's git config"
    );
    assert_eq!(
        terminal["evidence"],
        "review 1e70e4e6 judged it `changes`; withdrawn"
    );
    assert!(terminal.get("superseded_by").is_none(), "{terminal:#}");
    assert!(slug(&closed, "review")["metadata"].get("hold").is_none());
}

// ---------------------------------------------------------------------
// THE CLOSE A RESERVED CAR'S PERSON MAKES (backlog 36845335).
//
// Car 4ca585bc's work landed inside car 7e0a5c09 on 2026-12-16, and its
// release was reserved for emp-david. The dispatcher leaves such a car
// alone, the retire verb was refused at its third write, and his desk
// asked for a RELEASE that would have boarded an empty diff.

const DAVID: &str = "emp-david";

/// A held car folded into a carrier that landed, reserved for emp-david
/// and stopped, as the real doors and the train leave them.
struct Reserved {
    app: axum::Router,
    jobs: Arc<InMemoryJobs>,
    between: Arc<Between>,
    car: String,
    carrier: String,
    train: boss_core::job::JobId,
}

impl Reserved {
    async fn folded() -> Self {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        use boss_jobs::JobsRepository;
        use boss_jobs::car_fold::{FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS, FOLDED_INTO};
        let (app, jobs, between) = app_and_jobs();
        let packet = |kind: &str, metadata: Value| Job {
            status: JobStatus::Closed,
            metadata,
            ..Job::new(
                kind,
                Subject::new("custom", "s"),
                "landed",
                "emp-bootstrap-admin",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
            )
        };
        let train = packet("pr-train", json!({"outcome": "arrived"}));
        let carrier = packet(
            "ship-a-change",
            json!({"branch": "fix/the-carrier", "train": train.id.to_string(),
                   "merged": "true", "outcome": "merged", "boarded_head": CARRIER_HEAD}),
        );
        jobs.create_job(&train).await.unwrap();
        jobs.create_job(&carrier).await.unwrap();
        let car = held_car(&app, "fix/rode-inside-another").await;
        let this = Self {
            app,
            jobs,
            between,
            car,
            carrier: carrier.id.to_string(),
            train: train.id,
        };
        this.review_patch(json!({
            FOLDED_INTO: this.carrier, FOLD_EVIDENCE: "1 commit(s) carried",
            FOLD_CLAIM: "t1", FOLD_HEADS: {"source": "5005ce00", "carrier": CARRIER_HEAD},
            (boss_jobs::car::OPERATOR_STOP): true, (boss_jobs::car::RELEASER): DAVID,
        }))
        .await;
        this
    }

    async fn review_patch(&self, body: Value) {
        let (status, answer) = send_as(
            &self.app,
            DAVID,
            "PATCH",
            &self.review_uri().await,
            Some(body),
        )
        .await;
        assert!(status.is_success(), "{status} {answer}");
    }

    async fn review_uri(&self) -> String {
        let car = get_job(&self.app, &self.car).await;
        let review = slug(&car, "review")["id"].as_str().unwrap();
        format!("/api/jobs/{}/steps/{review}/metadata", self.car)
    }

    async fn close(&self, who: &str, carrier: &str) -> (StatusCode, Value) {
        let uri = format!("/api/jobs/{}/retire-twin", self.car);
        send_as(
            &self.app,
            who,
            "POST",
            &uri,
            Some(json!({"carrier": carrier})),
        )
        .await
    }

    /// The car's packet as it stands, for "nothing was written".
    async fn read(&self) -> Value {
        get_job(&self.app, &self.car).await
    }

    async fn row(&self, who: &str) -> Value {
        let (status, yard) = send_as(&self.app, who, "GET", "/api/yard/status", None).await;
        assert_eq!(status, StatusCode::OK, "{yard}");
        yard["held_cars"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == json!(self.car)))
            .unwrap_or_else(|| panic!("the held car is on the yard: {yard:#}"))
            .clone()
    }

    async fn assert_closes(&self) {
        let (status, answer) = self.close(DAVID, &self.carrier).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["outcome"], "landed-twin");
        let closed = self.read().await;
        assert_eq!(closed["status"], "closed", "{closed:#}");
        assert_eq!(closed["metadata"]["outcome"], "landed-twin");
        let twin = slug(&closed, "landed-twin");
        assert_eq!(twin["status"], "completed");
        assert_eq!(twin["metadata"]["carried_by"], "fix/the-carrier");
        let review = &slug(&closed, "review")["metadata"];
        // Ending the car is not a release: what held it stays as its record.
        assert!(review["hold"].is_string(), "{review}");
        assert_eq!(review["operator_stop"], json!(true));
        assert_eq!(review["releaser"], DAVID);
        assert!(review.get("release").is_none(), "{review}");
        let (_, yard) = send_as(&self.app, DAVID, "GET", "/api/yard/status", None).await;
        let held = yard["held_cars"].as_array().expect("held_cars");
        assert!(held.iter().all(|r| r["id"] != json!(self.car)), "{held:#?}");
    }
}

#[tokio::test]
async fn the_person_a_car_is_reserved_for_closes_it_as_landed() {
    Reserved::folded().await.assert_closes().await;
}

/// REVIEW bd73f191 F1: a hold, reservation, stop or fold recorded after the
/// close was judged and before its marker. Each lands first and refuses the
/// close whole: the car stays open, reading exactly what was just recorded,
/// with no marker on it. Read again, it closes.
#[tokio::test]
async fn a_hold_recorded_while_a_car_is_being_closed_keeps_it_open() {
    for (key, value) in [
        ("hold", json!("a second review is owed")),
        ("releaser", json!("emp-bootstrap-admin")),
        ("operator_stop", Value::Null),
        ("fold_claim", json!("t2")),
        ("release", json!({"by": "someone"})),
    ] {
        let r = Reserved::folded().await;
        let mut now = r.read().await;
        r.between.at_the_marker({
            let (jobs, value) = (r.jobs.clone(), value.clone());
            let (car, review) = (r.car.clone(), slug(&now, "review")["id"].clone());
            async move {
                use boss_jobs::JobsRepository;
                let car = boss_core::job::JobId::from_uuid(car.parse().unwrap());
                let mut steps = jobs.list_steps(&car).await.unwrap();
                let step = steps.iter_mut().find(|s| json!(s.id) == review).unwrap();
                match value.is_null() {
                    true => drop(step.metadata.as_object_mut().unwrap().remove(key)),
                    false => step.metadata[key] = value,
                }
                jobs.update_step(step).await.unwrap();
                true
            }
        });
        let (status, answer) = r.close(DAVID, &r.carrier).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {answer}");
        assert!(
            answer.to_string().contains("is not closed"),
            "{key}: {answer}"
        );
        let after = r.read().await;
        assert_eq!(after["status"], "open", "{key}: {after:#}");
        assert_eq!(after["metadata"], now["metadata"], "{key}: no marker");
        let steps = now["steps"].as_array_mut().unwrap();
        let review = steps.iter_mut().find(|s| s["spec_slug"] == "review");
        let expected = &mut review.unwrap()["metadata"];
        match value.is_null() {
            true => drop(expected.as_object_mut().unwrap().remove(key)),
            false => expected[key] = value,
        }
        assert_eq!(&slug(&after, "review")["metadata"], &*expected, "{key}");
    }
}

/// The car's own keys are judged with it: one that boarded a train, or got
/// a new head, after the close was judged is left as it stands.
#[tokio::test]
async fn a_car_that_moved_while_it_was_being_closed_stays_open() {
    for (key, value) in [
        ("train", json!("b0b0b0b0-0000-4000-8000-000000000000")),
        ("regate_receipt", json!({"head": CARRIER_HEAD})),
    ] {
        let r = Reserved::folded().await;
        let mut now = r.read().await["metadata"].clone();
        r.between.at_the_marker({
            let (jobs, car, value) = (r.jobs.clone(), r.car.clone(), value.clone());
            async move {
                use boss_jobs::JobsRepository;
                let car = boss_core::job::JobId::from_uuid(car.parse().unwrap());
                let mut job = jobs.get_job(&car).await.unwrap().unwrap();
                job.metadata[key] = value;
                jobs.update_job(&job).await.unwrap();
                true
            }
        });
        let (status, answer) = r.close(DAVID, &r.carrier).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {answer}");
        now[key] = value;
        let after = r.read().await;
        assert_eq!(after["status"], "open", "{key}: {after:#}");
        assert_eq!(after["metadata"], now, "{key}: no marker");
    }
}

/// The other half of F1: a close cut short before its marker (here the
/// marker's own door refuses) leaves the car open, held, folded, stopped
/// and reserved, with only the evidence on its terminal. Asked again, the
/// same door closes it.
#[tokio::test]
async fn a_close_cut_short_before_its_marker_leaves_the_car_held() {
    let r = Reserved::folded().await;
    let before = r.read().await;
    r.between.at_the_marker(async { false });
    let (status, answer) = r.close(DAVID, &r.carrier).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let said = answer.to_string();
    for part in [
        "is not closed",
        "evidence on its terminal was written",
        "cut short",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let after = r.read().await;
    assert_eq!(after["status"], "open", "{after:#}");
    assert_eq!(after["metadata"], before["metadata"], "no marker");
    assert_eq!(
        slug(&after, "review")["metadata"],
        slug(&before, "review")["metadata"]
    );
    r.assert_closes().await;
}

impl Reserved {
    /// Prose of `bytes` on the car's packet and on its review step, as the
    /// ordinary writes of a long-lived car leave it.
    async fn grown(&self, packet: usize, review: usize) -> Result<(), boss_jobs::JobsError> {
        use boss_jobs::JobsRepository;
        let car = boss_core::job::JobId::from_uuid(self.car.parse().unwrap());
        let mut job = self.jobs.get_job(&car).await?.unwrap();
        job.metadata["regate_receipt"] = json!({"head": "5005ce00", "log": "r".repeat(packet)});
        self.jobs.update_job(&job).await?;
        let mut steps = self.jobs.list_steps(&car).await?;
        let step = steps
            .iter_mut()
            .find(|s| s.spec_slug.as_deref() == Some("review"));
        let step = step.unwrap();
        step.metadata["findings"] = json!("f".repeat(review));
        self.jobs.update_step(step).await
    }
}

/// REVIEW 22136d3f F2: a packet and a review step that each fit their own
/// event close, however large they are together. The marker's receipt holds
/// the packet once and of the review step only its digest.
#[tokio::test]
async fn a_large_car_with_a_large_review_closes_on_a_bounded_receipt() {
    use boss_jobs::JobsRepository;
    let r = Reserved::folded().await;
    r.grown(600_000, 400_000).await.unwrap();
    r.assert_closes().await;
    let car = boss_core::job::JobId::from_uuid(r.car.parse().unwrap());
    let receipts = r.jobs.conditional_job_metadata_receipts(&car).await;
    let receipts = receipts.unwrap();
    assert_eq!(receipts.len(), 1);
    let command = serde_json::to_vec(&receipts[0].command).unwrap().len();
    assert!(command < 4_096, "the command alone is {command} bytes");
}

/// The other half of F2: a car whose packet has no room for the marker is
/// refused before the evidence, so the refusal's "nothing was written" is
/// true of the whole close.
#[tokio::test]
async fn a_car_with_no_room_for_the_marker_is_refused_before_any_write() {
    let r = Reserved::folded().await;
    let budget = boss_jobs::packet_budget::BUDGET;
    let body = serde_json::to_vec(&r.read().await).unwrap().len();
    // The largest packet its own budget admits, to within 64 bytes.
    let mut packet = budget;
    while r.grown(packet, 0).await.is_err() {
        packet -= 64;
        assert!(packet + 2 * body > budget, "no size is admitted");
    }
    let before = r.read().await;
    let (status, answer) = r.close(DAVID, &r.carrier).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");
    assert!(
        answer.to_string().contains("Nothing was written"),
        "{answer}"
    );
    assert_eq!(r.read().await, before);
}

/// The record the refused retirement of 2026-12-16 left on 4ca585bc: the
/// evidence on the terminal and the fold ended, the hold, the stop and the
/// reservation still standing.
#[tokio::test]
async fn a_car_whose_retirement_was_refused_part_way_is_closed_by_the_same_door() {
    let r = Reserved::folded().await;
    let car = r.read().await;
    let carrier = get_job(&r.app, &r.carrier).await;
    let retirement = boss_jobs::car_fold::landed_carriage(&car, &carrier).unwrap();
    let writes = retire_writes(&car, &retirement).unwrap();
    let mut sent = 0;
    for write in writes.in_order(&car, Retirer::Person) {
        match write {
            RetireWrite::Evidence(o) => {
                let uri = o.merge_path(&r.car);
                let (status, body) = send(&r.app, "PATCH", &uri, Some(o.metadata.clone())).await;
                assert!(status.is_success(), "{status} {body}");
            }
            RetireWrite::Unfold(w) => {
                let uri = r.review_uri().await;
                let (status, body) = send_expecting(&r.app, &uri, w.body, &w.expect).await;
                assert!(status.is_success(), "{status} {body}");
            }
            _ => break,
        }
        sent += 1;
    }
    assert_eq!(
        sent, 2,
        "the evidence and the unfold landed, the lift did not"
    );
    let stuck = r.read().await;
    let review = &slug(&stuck, "review")["metadata"];
    assert!(review.get("folded_into").is_none(), "{review}");
    assert!(review["hold"].is_string(), "{review}");
    assert_eq!(r.row(DAVID).await["landed_in"]["carrier"], json!(r.carrier));
    r.assert_closes().await;
}

/// Every refusal comes before the first write and changes nothing.
#[tokio::test]
async fn a_close_the_door_refuses_changes_nothing() {
    use boss_jobs::JobsRepository;
    let r = Reserved::folded().await;
    let before = r.read().await;
    let other = "b0b0b0b0-0000-4000-8000-000000000000";
    for (who, carrier, words) in [
        ("agent-codex", r.carrier.as_str(), "reserved"),
        ("emp-bootstrap-admin", r.carrier.as_str(), "reserved"),
        (DAVID, other, "not in the car this request names"),
    ] {
        let (status, answer) = r.close(who, carrier).await;
        assert_eq!(status, StatusCode::CONFLICT, "{who}: {answer}");
        assert!(answer.to_string().contains(words), "{who}: {answer}");
        assert_eq!(r.read().await, before, "{who}");
    }

    // A plain release would board an empty change.
    let uri = format!("/api/jobs/{}/release", r.car);
    let ask = json!({"review": other, "hold": {"reason": "x", "sha": null}});
    let (status, answer) = send_as(&r.app, DAVID, "POST", &uri, Some(ask)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(
        answer.to_string().contains("already landed inside car"),
        "{answer}"
    );
    assert_eq!(r.read().await, before);

    // A recorded withdrawal owns the car's ending: the hold's lift would be
    // refused after the fold was ended, so the close is refused first.
    let mut car = r
        .jobs
        .get_job(&boss_core::job::JobId::from_uuid(r.car.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    let as_found = car.metadata.clone();
    car.metadata[boss_jobs::car_retire::REJECTED_BY_REVIEW] = json!(other);
    car.metadata[boss_jobs::car_retire::ABANDON_DECISION] = json!(other);
    r.jobs.update_job(&car).await.unwrap();
    let withdrawn = r.read().await;
    let (status, answer) = r.close(DAVID, &r.carrier).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(answer.to_string().contains("withdrawal"), "{answer}");
    assert_eq!(r.read().await, withdrawn);
    car.metadata = as_found;
    r.jobs.update_job(&car).await.unwrap();

    // A train that has not arrived can still lose what it carried.
    let mut train = r.jobs.get_job(&r.train).await.unwrap().unwrap();
    train.metadata = json!({});
    r.jobs.update_job(&train).await.unwrap();
    let (status, answer) = r.close(DAVID, &r.carrier).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(answer.to_string().contains("has not arrived"), "{answer}");
    assert_eq!(r.read().await, before);
    assert_eq!(r.row(DAVID).await["landed_in"], Value::Null);
}

/// It waits on that person where they look: a line on the human-required
/// view and a row in their assignments, each naming the close; and the
/// yard's row carries it with who may press it.
#[tokio::test]
async fn a_reserved_landed_car_is_on_its_persons_desk_as_a_close() {
    let r = Reserved::folded().await;
    let c8 = &r.carrier[..8];
    let row = r.row(DAVID).await;
    assert_eq!(row["landed_in"], json!({"carrier": r.carrier}));
    assert_eq!(row["release"]["releasable"], false);
    assert!(
        row["release"]["refusal"]
            .as_str()
            .unwrap()
            .contains("close it instead"),
        "{row:#}"
    );
    let refusal = r.row("agent-codex").await["landed_in"]["refusal"].clone();
    assert!(refusal.as_str().unwrap().contains("reserved"), "{refusal}");

    let view = "/api/jobs?status=open&human_required_view=true&limit=50";
    let (_, view) = send_as(&r.app, "agent-codex", "GET", view, None).await;
    let lines = &view["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|j| j["id"] == json!(r.car)))
        .unwrap_or_else(|| panic!("{view:#}"))["steps"];
    assert_eq!(lines.as_array().map(Vec::len), Some(1), "{lines:#}");
    assert_eq!(lines[0]["act"], "retire-twin");
    assert_eq!(lines[0]["reserved_for"], DAVID);
    assert_eq!(
        lines[0]["title"],
        json!(format!(
            "Close it: its work landed in car {c8}, reserved for {DAVID}"
        ))
    );

    let uri = format!("/api/jobs/assignments?assignee_id={DAVID}");
    let (_, queue) = send_as(&r.app, DAVID, "GET", &uri, None).await;
    let mine = &queue["data"][0];
    assert_eq!(mine["job_id"], json!(r.car), "{queue:#}");
    assert_eq!(mine["owned_wait"]["landed_in"], json!(r.carrier));
    assert!(
        mine["owned_wait"]["on"]
            .as_str()
            .unwrap()
            .contains("Do not release it"),
        "{mine:#}"
    );
    r.assert_closes().await;
    let (_, queue) = send_as(&r.app, DAVID, "GET", &uri, None).await;
    assert_eq!(queue["data"], json!([]), "closed, it leaves");
}
