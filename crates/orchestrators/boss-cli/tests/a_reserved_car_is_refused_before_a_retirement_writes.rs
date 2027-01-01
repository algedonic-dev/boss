//! `boss car retire` judges who may lift a car's hold before its first
//! write, and in the dry run too (backlog 36845335).
//!
//! On 2026-12-16 the dry run on car 4ca585bc passed. The act then wrote
//! its evidence, ended the car's fold, and was refused at its third write:
//! the release was reserved for emp-david. The car was left held, no
//! longer saying it rode a carrier that had landed.

use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::Method;
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::Command};

const CAR: &str = "4ca585bc-0000-4000-8000-000000000001";
const NEXT: &str = "7e0a5c09-0000-4000-8000-000000000002";

fn car(id: &str, branch: &str, review: Value) -> Value {
    json!({
        "id": id, "kind": "ship-a-change", "status": "open", "title": "a car",
        "workflow_version": 1,
        "metadata": {"branch": branch, "backlog_item": "36845335-0000-4000-8000-000000000003"},
        "steps": [
            {"id": "s-review", "spec_slug": "review", "title": "Open for review",
             "status": "active", "metadata": review},
            {"id": "s-abandoned", "spec_slug": "abandoned", "title": "Abandoned",
             "status": "pending", "metadata": {}},
        ],
    })
}

/// Runs the verb as `actor` on a car whose review step is `review`:
/// (succeeded, everything it printed, every write it sent).
async fn retire(review: Value, actor: &str, dry_run: bool) -> (bool, String, Vec<String>) {
    let cars = [
        car(CAR, "fix/held", review),
        car(NEXT, "fix/next", json!({})),
    ];
    let list = json!({"data": cars, "total": 2});
    let one = cars[0].clone();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::clone(&sent);
    let app = Router::new()
        .route("/api/jobs", get(async move || Json(list)))
        .route(
            "/api/agents",
            get(async || {
                Json(json!({"total": 1, "data": [
                    {"id": "agent-codex", "aliases": ["codex@algedonic.dev"]}]}))
            }),
        )
        .fallback(async move |req: Request| {
            if req.method() == Method::GET {
                return Json(one).into_response();
            }
            let line = format!("{} {}", req.method(), req.uri().path());
            writes.lock().unwrap().push(line);
            axum::http::StatusCode::NO_CONTENT.into_response()
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let scratch = boss_testing::scratch_dir("car-retire-reserved");
    let token_dir = scratch.join("fixture-token");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("current"), "synthetic-car-retire-fixture").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_boss"));
    command
        .current_dir(&scratch)
        .env_clear()
        .env("HOME", &scratch)
        .env("BOSS_JOBS_URL", base)
        .env("BOSS_ACTOR", actor)
        .env("BOSS_MACHINE_TOKEN_DIR", token_dir)
        .env("BOSS_MACHINE_TOKEN_HOSTS", "127.0.0.1")
        .env("BOSS_SOR_ENV", scratch.join("absent-sor.env"))
        .args(["car", "retire", CAR, "--superseded-by", NEXT]);
    if dry_run {
        command.arg("--dry-run");
    }
    let output = command.output().await.unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let sent = sent.lock().unwrap().clone();
    (output.status.success(), said, sent)
}

#[tokio::test]
async fn a_reserved_car_is_refused_before_the_first_write_and_in_the_dry_run() {
    let reserved = json!({"hold": "waits for David", "releaser": "emp-david"});
    for dry_run in [true, false] {
        let (ok, said, sent) = retire(reserved.clone(), "agent-codex", dry_run).await;
        assert!(!ok, "dry_run={dry_run}: {said}");
        assert!(
            said.contains("REFUSED before its first write") && said.contains("emp-david"),
            "dry_run={dry_run}: {said}"
        );
        assert!(sent.is_empty(), "dry_run={dry_run}: {sent:?}");
    }
}

/// The person it is reserved for passes, and so does anyone on a car
/// reserved for no one. Without these the test above could pass on a verb
/// that refuses everything.
#[tokio::test]
async fn the_reserved_person_and_an_unreserved_car_pass_the_same_judgement() {
    for (review, actor) in [
        (
            json!({"hold": "waits for David", "releaser": "emp-david"}),
            "emp-david",
        ),
        (json!({"hold": "a duplicate"}), "agent-codex"),
    ] {
        let (ok, said, sent) = retire(review.clone(), actor, true).await;
        assert!(ok, "{actor}: {said}");
        assert!(said.contains("DRY"), "{actor}: {said}");
        assert!(sent.is_empty(), "{actor}: {sent:?}");
        let (_, said, sent) = retire(review, actor, false).await;
        assert!(!sent.is_empty(), "{actor} reaches its writes: {said}");
    }
}
