//! A CAR THAT NAMES THE PARENT OF A MARKED PIECE IS GATED HELD (backlog
//! 1f15b1c5), judged by the shipped `boss gate` itself: a real process in
//! a clone of its forge, against a jobs API that answers the listing's
//! own filter and pages. Car f5f82e5f was built for a marked piece, named
//! the unmarked parent and boarded unheld; its repair's first form let
//! the builder's own sentence decide (review db0d72ba F1).
use std::sync::{Arc, Mutex};

use axum::{Json, Router, http::StatusCode, http::Uri, response::IntoResponse};
use boss_jobs::delivery;
use serde_json::{Value, json};

const PARENT: &str = "2ae53ee2-0000-4000-8000-000000000001";
const PIECE: &str = "79a3f319-0000-4000-8000-000000000002";
const OTHER: &str = "11111111-0000-4000-8000-000000000003";
const BRANCH: &str = "feat/one-piece";
const LISTING: &str = "metadata_has=trust_boundary";
/// What `run` reads next once the marks no longer stop it.
const NEXT: &str = "kind=ship-a-change&status=open";

fn item(id: &str, source: &str, status: &str, marked: bool) -> Value {
    let mut metadata = json!({ "source": { "kind": "backlog-item", "id": source } });
    if marked {
        metadata["trust_boundary"] = json!({ "area": "mutating-verb", "reason": "it launches" });
    }
    json!({ "id": id, "kind": "backlog-item", "status": status, "title": "an item",
            "metadata": metadata })
}

/// The jobs API over `items`: one row a page, filtered as the query asks.
/// `short` leaves the last page of the listing empty while its total
/// still counts the row.
fn answer(uri: &Uri, items: &[Value], short: bool) -> Option<Value> {
    let query = uri.query().unwrap_or_default();
    let asks = |pair: &str| query.split('&').any(|p| p == pair);
    match uri.path() {
        p if p.starts_with("/api/delivery/policy/train-conductor") => Some(json!({
            "name": "train-conductor", "version": 7, "max_red_trains": 3, "stall_hours": 9,
            "consist_budget_secs": 30, "consist_output_budget": 400, "consist_files_named": 2,
            "skip_reason_file_budget": 50, "blip_cause_budget": 40, "ci_host_floor_gb": 120,
            "gate_queue_owner": "resident", "car_gate_age_bound_mins": 45,
            "held_review_bound": delivery::DEFAULT_HELD_REVIEW_BOUND,
            "gate_queue_floor": delivery::DEFAULT_GATE_QUEUE_FLOOR, "channels": null,
        })),
        "/api/jobs" if asks(LISTING) => {
            let rows: Vec<&Value> = items
                .iter()
                .filter(|i| i["metadata"].get("trust_boundary").is_some())
                .filter(|i| !asks("status=open") || i["status"] == "open")
                .collect();
            let offset: usize = query
                .split('&')
                .find_map(|p| p.strip_prefix("offset="))
                .and_then(|n| n.parse().ok())
                .expect("the listing is paged");
            let unread = short && offset + 1 == rows.len();
            let page: Vec<_> = rows
                .iter()
                .skip(offset)
                .take(1)
                .filter(|_| !unread)
                .collect();
            Some(json!({ "data": page, "total": rows.len() }))
        }
        // The gates hold: none stands.
        "/api/jobs" if !query.contains(NEXT) => Some(json!({ "data": [], "total": 0 })),
        path => {
            let id = path.strip_prefix("/api/jobs/")?;
            items.iter().find(|i| i["id"] == id).cloned()
        }
    }
}

fn git(at: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(at)
        .args(["-c", "user.name=Fixture", "-c", "user.email=f@example.test"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Runs `boss gate` for a car that is one piece of [`PARENT`]: what it
/// said, and every request it made as `METHOD path?query`.
async fn gate(items: Vec<Value>, short: bool, hold: Option<&str>) -> (String, Vec<String>) {
    let scratch = boss_testing::scratch_dir("a-marked-piece-holds");
    let (forge, tree) = (scratch.join("forge"), scratch.join("tree"));
    let url = format!("file://{}/repo.git", forge.display());
    std::fs::create_dir_all(forge.join("repo.git")).unwrap();
    std::fs::create_dir_all(tree.join("infra/estate")).unwrap();
    git(&forge.join("repo.git"), &["init", "-q", "--bare"]);
    std::fs::write(
        tree.join("infra/estate/estate.toml"),
        format!(
            "forge_url = \"file://{}\"\nforge_repository = \"repo.git\"\n",
            forge.display()
        ),
    )
    .unwrap();
    std::fs::write(tree.join("runner.yaml"), "kind: Job\n").unwrap();
    git(&tree, &["init", "-q"]);
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-qm", "one piece"]);
    git(&tree, &["remote", "add", "origin", &url]);
    let refspec = format!("HEAD:refs/heads/{BRANCH}");
    git(&tree, &["push", "-q", "origin", &refspec]);

    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let app = Router::new().fallback(async move |method: axum::http::Method, uri: Uri| {
        seen.lock().unwrap().push(format!("{method} {uri}"));
        match answer(&uri, &items, short) {
            Some(body) if method == "GET" => Json(body).into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let token_dir = scratch.join("fixture-token");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("current"), "synthetic-gate-fixture").unwrap();
    let mut boss = tokio::process::Command::new(env!("CARGO_BIN_EXE_boss"));
    boss.current_dir(&tree)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &scratch)
        .env("BOSS_JOBS_URL", base)
        .env("BOSS_ACTOR", "emp-42")
        .env("BOSS_MACHINE_TOKEN_DIR", token_dir)
        .env("BOSS_MACHINE_TOKEN_HOSTS", "127.0.0.1")
        .env("BOSS_SOR_ENV", scratch.join("absent-sor.env"))
        .args(["gate", BRANCH, "--manifest", "runner.yaml"])
        .args(["--park-partial-item", PARENT])
        // The builder's word, which decides nothing.
        .args(["--park-summary", "Builds none of the marked pieces."])
        .args(["--park-excludes", "x", "--park-test", "x"])
        .args(["--park-verified", "x", "--park-proof-event", "x"]);
    if let Some(why) = hold {
        boss.args(["--hold", why]);
    }
    let out = boss.output().await.unwrap();
    server.abort();
    assert!(!out.status.success(), "this fixture files no gate: {out:?}");
    let asked = asked.lock().unwrap().clone();
    assert!(
        asked.iter().all(|a| a.starts_with("GET ")),
        "nothing is filed: {asked:?}"
    );
    (String::from_utf8_lossy(&out.stderr).into_owned(), asked)
}

fn went_on(asked: &[String]) -> bool {
    asked.iter().any(|a| a.contains(NEXT))
}

/// The finish line: the piece is on the listing's second page, the car
/// says it builds something else, and the gate stops until it is held.
#[tokio::test]
async fn an_open_marked_piece_stops_an_unheld_car_and_passes_a_held_one() {
    let items = || {
        vec![
            item(PARENT, OTHER, "open", false),
            item(OTHER, OTHER, "open", true),
            item(PIECE, PARENT, "open", true),
        ]
    };
    let (said, asked) = gate(items(), false, None).await;
    for word in ["REFUSED", PIECE, "mutating-verb", "--hold '"] {
        assert!(said.contains(word), "{word} is missing from: {said}");
    }
    assert!(!went_on(&asked), "{asked:?}");

    let (said, asked) = gate(items(), false, Some("waits for its review")).await;
    assert!(!said.contains("REFUSED"), "{said}");
    assert!(went_on(&asked), "a held car goes on: {said}\n{asked:?}");
}

#[tokio::test]
async fn an_unmarked_or_closed_piece_asks_for_nothing() {
    for (status, marked) in [("open", false), ("closed", true)] {
        let items = vec![
            item(PARENT, OTHER, "open", false),
            item(OTHER, OTHER, "open", true),
            item(PIECE, PARENT, status, marked),
        ];
        let (said, asked) = gate(items, false, None).await;
        assert!(!said.contains("REFUSED"), "{status} {marked}: {said}");
        assert!(went_on(&asked), "{status} {marked}: {said}\n{asked:?}");
    }
}

/// A listing that stopped short is no answer, held car or not.
#[tokio::test]
async fn a_listing_not_read_whole_stops_the_gate() {
    let items = || {
        vec![
            item(PARENT, OTHER, "open", false),
            item(OTHER, OTHER, "open", true),
            item(PIECE, PARENT, "open", true),
        ]
    };
    for hold in [None, Some("waits for its review")] {
        let (said, asked) = gate(items(), true, hold).await;
        assert!(said.contains("answered 1 of 2 rows"), "{said}");
        assert!(!went_on(&asked), "{asked:?}");
    }
}
