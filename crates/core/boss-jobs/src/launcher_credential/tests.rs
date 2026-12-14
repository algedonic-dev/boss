use super::*;
use crate::field_writer::CredentialedCaller;
use crate::observer_credential::AuthenticatedObserver;
use crate::root_invocation::observer::factory_pod::launch::FACTORY_LOOP_ADAPTER;
use tower::ServiceExt;

fn slots(files: &[(&str, &str)]) -> PathBuf {
    let dir = boss_testing::scratch_dir("launcher-credential-unit");
    for (name, value) in files {
        boss_testing::write_file(&dir.join(name), value);
    }
    dir
}

/// What a route behind the door saw: the launcher, whether any other
/// authenticated caller was inserted, whether the header survived, and the
/// x-boss-user it was handed.
async fn seen(
    launcher: Option<axum::Extension<AuthenticatedLauncher>>,
    caller: Option<axum::Extension<CredentialedCaller>>,
    observer: Option<axum::Extension<AuthenticatedObserver>>,
    headers: axum::http::HeaderMap,
) -> Json<Value> {
    Json(json!({
        "launcher": launcher.map(|axum::Extension(l)| json!({
            "principal": l.principal,
            "actor": l.actor.to_string(),
            "adapter": l.adapter,
            "slot": l.slot,
        })),
        "credentialed_caller": caller.is_some(),
        "observer": observer.is_some(),
        "header_reached_handler": headers.contains_key(HEADER),
        "x_boss_user": headers.get("x-boss-user").and_then(|v| v.to_str().ok()),
    }))
}

async fn get_json(dir: PathBuf, path: &str, headers: &[(&str, &str)]) -> Value {
    let app = mount(Router::new().route("/seen", get(seen)), dir);
    let mut request = axum::http::Request::builder().uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let raw = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    serde_json::from_slice(&raw).unwrap()
}

/// The door's actor is the one filer `judge_launch` admits, and it parses
/// back to itself; it is never the observer's.
#[test]
fn a_factory_loop_launcher_is_launcher_colon_adapter_acting_as_an_automation() {
    assert_eq!(principal_of(FACTORY_LOOP_ADAPTER), "launcher:factory-loop");
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let dir = slots(&[("factory-loop.current", value)]);
    let launcher = authenticate(&dir, value).unwrap();
    assert_eq!(launcher.actor, launcher_of(FACTORY_LOOP_ADAPTER));
    assert_eq!(
        launcher.actor.to_string(),
        "automation:launcher:factory-loop"
    );
    assert_eq!(
        "automation:launcher:factory-loop"
            .parse::<ActorId>()
            .unwrap(),
        launcher.actor
    );
    assert!(!launcher.actor.is_human() && !launcher.actor.is_agent());
    assert_ne!(
        launcher.actor,
        crate::observer_credential::actor_of(FACTORY_LOOP_ADAPTER)
    );
}

#[test]
fn a_value_authenticates_the_one_adapter_whose_slot_holds_it() {
    let dir = slots(&[
        (
            "factory-loop.current",
            "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01",
        ),
        (
            "app-conversation.next",
            "lchBBBBbbbbBBBBbbbbBBBBbbbbBBBBbbbb02",
        ),
    ]);
    assert_eq!(
        authenticate(&dir, "lchBBBBbbbbBBBBbbbbBBBBbbbbBBBBbbbb02"),
        Some(AuthenticatedLauncher {
            principal: "launcher:app-conversation".into(),
            actor: launcher_of("app-conversation"),
            adapter: "app-conversation".into(),
            slot: "next",
        })
    );
    assert_eq!(
        authenticate(&dir, "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01").map(|l| l.adapter),
        Some("factory-loop".into())
    );
    assert_eq!(
        authenticate(&dir, "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa0X"),
        None
    );
    assert_eq!(authenticate(&dir, ""), None);
}

/// A value two adapters hold is a broker fault, read as no credential,
/// never as whichever adapter a listing reached first.
#[test]
fn a_value_two_adapters_hold_authenticates_neither() {
    let shared = "lchSHAREDsharedSHAREDsharedSHAREDsh03";
    let dir = slots(&[
        ("factory-loop.current", shared),
        ("app-conversation.previous", shared),
    ]);
    assert_eq!(authenticate(&dir, shared), None);
}

#[test]
fn no_directory_is_no_launcher() {
    let dir = boss_testing::scratch_dir("launcher-credential-none").join("absent");
    assert_eq!(
        authenticate(&dir, "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01"),
        None
    );
}

/// The door inserts the launcher, takes the header off, and inserts
/// nothing a declared writer or the attestation intake would believe;
/// x-boss-user passes untouched, so a caller's typed id is never the
/// launcher's.
#[tokio::test]
async fn the_door_inserts_the_launcher_and_nothing_else() {
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let dir = slots(&[("factory-loop.current", value)]);
    let user = r#"{"id":"agent-claude","name":"x","roles":[],"scopes":[]}"#;
    let got = get_json(dir, "/seen", &[(HEADER, value), ("x-boss-user", user)]).await;
    assert_eq!(got["launcher"]["principal"], "launcher:factory-loop");
    assert_eq!(got["launcher"]["actor"], "automation:launcher:factory-loop");
    assert_eq!(got["launcher"]["adapter"], "factory-loop");
    assert_eq!(got["launcher"]["slot"], "current");
    assert_eq!(got["credentialed_caller"], false);
    assert_eq!(got["observer"], false);
    assert_eq!(got["header_reached_handler"], false);
    assert_eq!(got["x_boss_user"], user);
}

/// No value, an unknown value and two headers each pass with no launcher,
/// and the header never reaches the handler.
#[tokio::test]
async fn the_door_never_refuses_and_never_passes_the_value_on() {
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let dir = slots(&[("factory-loop.current", value)]);
    for headers in [
        vec![],
        vec![(HEADER, "lchUNKNOWNunknownUNKNOWNunknownUNKN04")],
        vec![(HEADER, value), (HEADER, value)],
    ] {
        let got = get_json(dir.clone(), "/seen", &headers).await;
        assert_eq!(got["launcher"], Value::Null, "{headers:?}");
        assert_eq!(got["header_reached_handler"], false, "{headers:?}");
        assert_eq!(got["credentialed_caller"], false, "{headers:?}");
    }
}

/// An observer's credential presented under the observer's header is not a
/// launcher's, and a launcher's value under the observer's header is
/// nobody's to this door: the two doors read separate headers and
/// separate Secrets.
#[tokio::test]
async fn the_observer_header_authenticates_no_launcher() {
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let dir = slots(&[("factory-loop.current", value)]);
    let got = get_json(dir, "/seen", &[(crate::observer_credential::HEADER, value)]).await;
    assert_eq!(got["launcher"], Value::Null);
}

/// The broker's verify-by-effect read: what the door made of the header,
/// never the value.
#[tokio::test]
async fn whoami_names_the_launcher_and_never_the_value() {
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let dir = slots(&[("factory-loop.previous", value)]);
    let got = get_json(dir.clone(), WHOAMI_PATH, &[(HEADER, value)]).await;
    assert_eq!(
        got,
        json!({
            "resolved": true,
            "principal": "launcher:factory-loop",
            "actor_id": "automation:launcher:factory-loop",
            "adapter": "factory-loop",
            "slot": "previous",
        })
    );
    assert!(!got.to_string().contains(value));
    let none = get_json(dir, WHOAMI_PATH, &[]).await;
    assert_eq!(none, json!({ "resolved": false, "header": HEADER }));
}

/// The machine gate's launcher door (review f8d0b4f7 F1) is for the launch
/// filing and the whoami read, and for no other method or route, the
/// observer's and the runner's whoami reads included.
#[test]
fn the_gate_door_opens_the_launch_filing_and_the_whoami_read_only() {
    let door = gate_door(slots(&[]));
    assert_eq!(door.name(), "launcher-credential");
    assert!(door.opens(&Method::POST, LAUNCHES_PATH));
    assert!(door.opens(&Method::GET, WHOAMI_PATH));
    for (method, path) in [
        (Method::GET, LAUNCHES_PATH),
        (Method::PUT, LAUNCHES_PATH),
        (Method::DELETE, LAUNCHES_PATH),
        (Method::POST, WHOAMI_PATH),
        (Method::POST, "/api/jobs/root-launches/"),
        (Method::POST, "/api/jobs/root-launches/x"),
        (Method::POST, "/api/jobs/root-attestations"),
        (Method::GET, crate::observer_credential::WHOAMI_PATH),
        (Method::GET, crate::runner_credential::WHOAMI_PATH),
        (Method::POST, "/api/jobs"),
        (Method::GET, "/api/jobs/health"),
    ] {
        assert!(!door.opens(&method, path), "{method} {path}");
    }
}

/// The gate door authenticates exactly one presented value one adapter's
/// slot holds, read from the same directory the resolving door reads.
#[tokio::test]
async fn the_gate_door_authenticates_one_held_value_presented_alone() {
    let value = "lchAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
    let shared = "lchSHAREDsharedSHAREDsharedSHAREDsh03";
    let door = gate_door(slots(&[
        ("factory-loop.next", value),
        ("factory-loop.current", shared),
        ("app-conversation.current", shared),
    ]));
    let headers = |pairs: &[(&str, &str)]| {
        let mut h = HeaderMap::new();
        for (name, v) in pairs {
            h.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    };
    assert!(door.authenticates(&headers(&[(HEADER, value)])).await);
    for (what, pairs) in [
        ("nothing", vec![]),
        (
            "an unknown value",
            vec![(HEADER, "lchUNKNOWNunknownUNKNOWNunknownUNKN04")],
        ),
        ("two values", vec![(HEADER, value), (HEADER, value)]),
        ("an ambiguous value", vec![(HEADER, shared)]),
        (
            "the value under the observer's header",
            vec![(crate::observer_credential::HEADER, value)],
        ),
        (
            "the value under the estate token's header",
            vec![(boss_core::machine_token::HEADER, value)],
        ),
    ] {
        assert!(!door.authenticates(&headers(&pairs)).await, "{what}");
    }
    let absent = gate_door(boss_testing::scratch_dir("launcher-credential-gate").join("absent"));
    assert!(!absent.authenticates(&headers(&[(HEADER, value)])).await);
}

/// boss-jobs-api hands the gate the launcher door over the same slot
/// directory its launcher door resolves from. No test runs a binary, so the
/// composition is held as text here and as behaviour in the launch route's
/// composed-router tests.
#[test]
fn the_jobs_binary_gives_its_machine_gate_the_launcher_door() {
    let binary = include_str!("../bin/boss_jobs_api.rs");
    let door = "boss_jobs::launcher_credential::gate_door(launcher_slots.clone())";
    let mounted = "boss_jobs::launcher_credential::mount(app, launcher_slots)";
    let gate = "boss_core::machine_gate::mount_with_request_latency(";
    let (Some(d), Some(m), Some(g)) = (binary.find(door), binary.find(mounted), binary.find(gate))
    else {
        panic!("the binary must build the launcher door, mount the launcher door and the gate");
    };
    assert!(d < m && m < g, "door, then its mount, then the gate");
    let call = &binary[g..];
    let call = &call[..call.find(");").expect("the gate call ends")];
    assert!(
        call.contains("vec![launcher_gate_door,"),
        "the gate is handed the launcher door: {call}"
    );
    assert!(binary.contains(&format!("let launcher_gate_door = {door};")));
}

/// `launcher:*` stays out of the declared-writer list: a launcher files
/// launch records and nothing else (module doc; runner:ops's precedent).
#[test]
fn no_launcher_principal_is_a_declarable_writer() {
    for p in crate::field_writer::RESOLVABLE_PRINCIPALS {
        assert!(
            !p.starts_with(LAUNCHER_PRINCIPAL_PREFIX),
            "`{p}` is declarable as a writer"
        );
    }
}
