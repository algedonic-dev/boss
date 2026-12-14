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
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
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
}

fn admin_header() -> String {
    json!({
        "id": "emp-bootstrap-admin",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

fn app() -> axum::Router {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    // The real platform bundle: a fixture copy would pass while the
    // shipped ship-a-change had no such terminal.
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let jobs = Arc::new(InMemoryJobs::new());
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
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
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    router(state)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", admin_header())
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
