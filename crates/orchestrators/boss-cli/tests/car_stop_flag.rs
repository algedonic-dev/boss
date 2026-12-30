use std::sync::{Arc, Mutex};

use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::Command};

#[tokio::test]
async fn hold_car_stop_flag_sends_place_to_the_car_stop_door() {
    const CAR: &str = "c6bd173e-3dc9-426f-8fff-866a3b2a6117";
    const REASON: &str = "wait for the operator";
    // An existing stop lets the wrong action reach the stub too, so the
    // request assertion distinguishes place from lift.
    let car = json!({
        "id": CAR, "kind": "ship-a-change", "status": "open", "title": "a car",
        "metadata": {
            "branch": "fix/held",
            "operator_stop": {"id": "aaaaaaaa-0000-4000-8000-000000000007", "by": "emp-42", "reason": "first"}
        },
        "steps": []
    });
    let list = json!({"data": [car.clone()], "total": 1});
    let sent = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::clone(&sent);
    let app = Router::new()
        .route("/api/jobs", get(async move || Json(list)))
        .route(&format!("/api/jobs/{CAR}"), get(async move || Json(car)))
        .route(
            &format!("/api/jobs/{CAR}/operator-stop"),
            axum::routing::post(async move |Json(body): Json<Value>| {
                requests.lock().unwrap().push(body);
                Json(json!({"car": CAR, "event_id": "e-1"}))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let scratch = boss_testing::scratch_dir("car-stop-flag");
    let token_dir = scratch.join("fixture-token");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("current"), "synthetic-car-stop-fixture").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_boss"))
        .current_dir(&scratch)
        .env_clear()
        .env("HOME", &scratch)
        .env("BOSS_JOBS_URL", base)
        .env("BOSS_ACTOR", "emp-42")
        .env("BOSS_MACHINE_TOKEN_DIR", token_dir)
        .env("BOSS_MACHINE_TOKEN_HOSTS", "127.0.0.1")
        .env("BOSS_SOR_ENV", scratch.join("absent-sor.env"))
        .args(["hold", CAR, "--car-stop", "--reason", REASON])
        .output()
        .await
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        *sent.lock().unwrap(),
        [json!({"action": "place", "reason": REASON})]
    );
}
