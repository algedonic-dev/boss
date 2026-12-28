//! `boss hold --car-stop` and `boss release --car-stop`: what each sends to
//! the car stop door, and what each says of its answer (backlog 0c35b081,
//! review f2a36c58 F2: the CLI half had no test).
use super::*;
use clap::Parser;
use std::sync::{Arc, Mutex};

const CAR: &str = "c6bd173e-3dc9-426f-8fff-866a3b2a6117";
const STOP: &str = "aaaaaaaa-0000-4000-8000-000000000007";

type Sent = Arc<Mutex<Vec<(String, Value)>>>;

/// The jobs API as these verbs see it: one car, and a stop door that
/// answers `status` and `answer`. Every write that reached it is kept.
async fn api(metadata: Value, status: u16, answer: Value) -> (String, Sent) {
    use axum::{extract::Request, response::IntoResponse};
    let sent: Sent = Default::default();
    let kept = sent.clone();
    let car = json!({"id": CAR, "kind": "ship-a-change", "status": "open",
                     "title": "a car", "metadata": metadata, "steps": []});
    let app = axum::Router::new().fallback(move |req: Request| {
        let (kept, car, answer) = (kept.clone(), car.clone(), answer.clone());
        async move {
            let path = req.uri().path().to_string();
            if req.method() == "GET" {
                let body = if path == "/api/jobs" {
                    json!({"data": [car], "total": 1})
                } else {
                    car
                };
                return axum::Json(body).into_response();
            }
            let path = format!("{} {path}", req.method());
            let body = axum::body::to_bytes(req.into_body(), 1 << 16)
                .await
                .unwrap();
            let body = serde_json::from_slice(&body).unwrap();
            kept.lock().unwrap().push((path, body));
            let status = axum::http::StatusCode::from_u16(status).unwrap();
            match answer {
                Value::String(text) => (status, text).into_response(),
                other => (status, axum::Json(other)).into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, sent)
}

fn wire(base: &str) -> Wire {
    let caller = identity::Caller {
        id: "emp-42".into(),
        source: identity::Source::Env,
    };
    Wire::at(base.to_string(), Some(caller)).unwrap()
}

fn stopped() -> Value {
    json!({"branch": "fix/held",
           "operator_stop": {"id": STOP, "by": "emp-42", "reason": "wait"}})
}

#[tokio::test]
async fn placing_and_lifting_each_send_the_one_body_the_door_takes() {
    let receipt = json!({"car": CAR, "event_id": "e-1", "stop": null});
    for (metadata, reason, placing, body) in [
        (
            json!({"branch": "fix/held"}),
            "wait for the operator",
            true,
            json!({"action": "place", "reason": "wait for the operator"}),
        ),
        (
            stopped(),
            "verified",
            false,
            json!({"action": "lift", "stop": STOP, "reason": "verified"}),
        ),
    ] {
        let (base, sent) = api(metadata, 200, receipt.clone()).await;
        write_car_stop(&wire(&base), "fix/held", reason, placing)
            .await
            .unwrap();
        let door = format!("POST /api/jobs/{CAR}/operator-stop");
        assert_eq!(*sent.lock().unwrap(), [(door, body)]);
    }
}

/// A car with no stop has nothing to name, so nothing is sent.
#[tokio::test]
async fn a_lift_with_no_stop_to_name_sends_nothing() {
    let (base, sent) = api(json!({"branch": "fix/held"}), 200, json!({})).await;
    let why = write_car_stop(&wire(&base), "fix/held", "verified", false).await;
    let why = why.expect_err("nothing to lift").to_string();
    assert!(why.contains("no readable operator stop"), "{why}");
    assert!(sent.lock().unwrap().is_empty());
}

/// The door's 409 after a write says the stop is on record. The operator
/// must be told that, never only that it failed.
#[tokio::test]
async fn a_stop_recorded_without_a_confirmed_effect_is_reported_as_recorded() {
    let said = "operator stop change recorded in event e-9, but its effect could not be confirmed: \
                train 7 already collected this car";
    let (base, sent) = api(json!({"branch": "fix/held"}), 409, json!(said)).await;
    let why = write_car_stop(&wire(&base), "fix/held", "wait", true).await;
    let why = format!("{:#}", why.expect_err("not confirmed"));
    assert!(why.contains("recorded in event e-9"), "{why}");
    assert!(why.contains("train 7 already collected"), "{why}");
    assert_eq!(sent.lock().unwrap().len(), 1, "asked once, never again");
}

/// An answer naming no event proves no write.
#[tokio::test]
async fn an_answer_with_no_event_is_not_a_success() {
    let (base, _) = api(json!({"branch": "fix/held"}), 200, json!({"car": CAR})).await;
    let why = write_car_stop(&wire(&base), "fix/held", "wait", true).await;
    let why = why.expect_err("no event").to_string();
    assert!(why.contains("no event identity"), "{why}");
}

#[test]
fn a_placed_stop_says_a_train_being_assembled_may_carry_the_car() {
    let placed = car_stop_line(CAR, true, "e-1");
    assert!(
        placed.contains("operator stop placed, event e-1"),
        "{placed}"
    );
    assert!(placed.contains("that whole train then waits"), "{placed}");
    let lifted = car_stop_line(CAR, false, "e-2");
    assert_eq!(
        lifted,
        format!("car {CAR}: operator stop lifted, event e-2")
    );
}

/// The flag stands alone: it takes no reservation, no review and no
/// diagnosis, and a stop is never placed without its reason.
#[test]
fn the_flag_combines_with_nothing_it_would_ignore() {
    let parses = |args: &[&str]| {
        crate::Cli::try_parse_from([&["boss"][..], args, &["--car-stop"][..]].concat()).is_ok()
    };
    assert!(parses(&["hold", "fix/held", "--reason", "wait"]));
    assert!(parses(&["release", "fix/held", "--reason", "verified"]));
    assert!(parses(&["release", "fix/held", "--reason-file", "look.md"]));
    assert!(crate::Cli::try_parse_from(["boss", "release", "fix/held"]).is_ok());
    assert!(
        crate::Cli::try_parse_from(["boss", "release", "fix/held", "--reason", "extra"]).is_err()
    );
    for refused in [
        &["hold", "fix/held"][..],
        &[
            "hold",
            "fix/held",
            "--reason",
            "wait",
            "--releaser",
            "emp-42",
        ],
        &["release", "fix/held"],
        &[
            "release", "fix/held", "--reason", "verified", "--review", CAR,
        ],
        &[
            "release",
            "fix/held",
            "--reason",
            "verified",
            "--diagnosis-file",
            "look.md",
        ],
    ] {
        assert!(!parses(refused), "{refused:?}");
    }
}
