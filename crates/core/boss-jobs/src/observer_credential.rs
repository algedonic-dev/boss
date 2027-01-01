//! The observer credential door: the jobs API knows a lifecycle observer by
//! a credential it PRESENTS, never by the id it types (design 38d4db5b Q1,
//! answered as proposed by David 2026-12-08 14:47Z; design 89530c55;
//! backlog 7bfa8db1 step 1).
//!
//! WHY. Design 89530c55 decided that a root executor's lifecycle is attested
//! by a BOSS-managed observer whose identity is isolated from the executor,
//! and that the jobs API authenticates that observer per adapter. The jobs
//! API could not: it resolved one credentialed principal, `runner:ops`
//! ([`crate::runner_credential`]), and otherwise only the estate machine
//! token, which every agent door holds — the executor's own door among them
//! (measured at origin/main d936adfb by builder run 5714d72b). 38d4db5b Q1
//! chose a broker-minted slot credential of a new kind, `observer:<adapter>`,
//! resolved as a principal beside `runner:ops`, minted and rotated into one
//! Secret mounted only by the observer pod.
//!
//! WHAT IT RESOLVES. A request carrying [`HEADER`] has the value compared,
//! in constant time, against every slot in the mounted slot directory
//! ([`DIR_ENV`], default [`DEFAULT_DIR`]): one file per adapter and slot,
//! `<adapter>.<slot>`, with the machine token's three slots — the runner
//! door's own resolution ([`crate::runner_credential::resolve`]), so the
//! slot shape, the entry cap and the ambiguity rule are one definition. A
//! value exactly one adapter's slots hold inserts an
//! [`AuthenticatedObserver`]: principal `observer:<adapter>`, actor
//! `automation:observer:<adapter>` — the id a grant row of
//! `root_lifecycle_observer_grants` names, and the `filed_by` the
//! attestation intake hands [`crate::root_invocation::observer::accept_attestation`].
//!
//! WHAT IT DOES NOT DO. It inserts no [`crate::field_writer::CredentialedCaller`]
//! and rewrites no `x-boss-user`: an observer credential satisfies no
//! declared writer, binds no selection ingress and confers no role, scope or
//! grant. Three routes read the `AuthenticatedObserver` it inserts: the
//! attestation intake (`crate::root_invocation::observer::intake`, mounted
//! 2026-12-15), this module's own whoami read, and the launch route, which
//! answers it the launch of one invocation and refuses a filing that
//! presents it beside a launcher's. The observer pod that presents one,
//! `boss-factory-observer`, mounts the same Secret and presents its
//! adapter's `current` slot (2026-12-16). `observer:*` is NOT in
//! [`crate::field_writer::RESOLVABLE_PRINCIPALS`] (pinned below) and enters
//! it, if a protocol ever declares it, only once a credential is delivered,
//! as `runner:ops` did.
//!
//! IT NEVER REFUSES (DR rule 62dac114). No header, a value no slot holds, an
//! unreadable directory, an ambiguous value or two headers — each passes the
//! request on with no observer. The header is REMOVED before the request
//! goes on, so no handler, log or proxy downstream ever holds the value.
//! With no Secret mounted there is no directory, and every request reads as
//! it did before this door existed.
//!
//! NO VALUE LEAVES THIS MODULE. Not in a log line, an error, the whoami
//! answer or a hash of one; a slot is named by its file name only.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use boss_core::actor::ActorId;
use boss_core::machine_gate::CredentialDoor;
use serde_json::{Value, json};

use crate::root_invocation::observer::factory_pod::filing::ATTESTATIONS_PATH;
use crate::root_invocation::observer::factory_pod::launch_record::LAUNCHES_PATH;
use crate::runner_credential::Resolution;

/// The header an observer presents its credential in. An `x-boss-` name on
/// purpose: the gateway strips every inbound `x-boss-*` header at the edge,
/// so a browser can never carry one to this door.
pub const HEADER: &str = "x-boss-observer-credential";

/// The slot directory — the mount of the broker's observer Secret.
pub const DIR_ENV: &str = "BOSS_OBSERVER_CREDENTIAL_DIR";
pub const DEFAULT_DIR: &str = "/etc/boss/observer-credential";

/// `observer:<adapter>` is the principal; `automation:observer:<adapter>`
/// the actor it acts as (38d4db5b Q1).
pub const PRINCIPAL_PREFIX: &str = "observer:";

/// What the door made of the presented header — the broker's
/// verify-by-effect read. Under `/api/jobs/` so every door that routes the
/// jobs API by path already reaches it.
pub const WHOAMI_PATH: &str = "/api/jobs/observer-credential";

/// An observer the door authenticated. Only this door inserts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedObserver {
    /// `observer:<adapter>`.
    pub principal: String,
    /// `automation:observer:<adapter>`: the observer a grant names.
    pub actor: ActorId,
    /// The registered harness adapter whose slot held the value.
    pub adapter: String,
    /// The slot that held it (`current`, `next` or `previous`).
    pub slot: &'static str,
}

/// The principal of `adapter`'s observer credential.
pub fn principal_of(adapter: &str) -> String {
    format!("{PRINCIPAL_PREFIX}{adapter}")
}

/// The actor `adapter`'s observer acts as.
pub fn actor_of(adapter: &str) -> ActorId {
    ActorId::automation(principal_of(adapter))
}

/// The slot directory, from the environment or its default.
pub fn dir() -> PathBuf {
    std::env::var_os(DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DIR))
}

/// The observer `presented` authenticates under `dir`, if exactly one
/// adapter's slots hold it. Blocking — the door runs it on the blocking pool.
pub fn authenticate(dir: &Path, presented: &str) -> Option<AuthenticatedObserver> {
    // The runner door's resolution names the slot's owner `host`; here the
    // owner is the adapter, spelt by the same rule (lowercase, digits, inner
    // hyphens), which is how 7bfa8db1's adapters are named.
    match crate::runner_credential::resolve(dir, presented) {
        Resolution::Resolved {
            host: adapter,
            slot,
        } => Some(AuthenticatedObserver {
            principal: principal_of(&adapter),
            actor: actor_of(&adapter),
            adapter,
            slot,
        }),
        Resolution::Unmatched => None,
        Resolution::Ambiguous { hosts: adapters } => {
            tracing::error!(
                ?adapters,
                "an observer credential is held by more than one adapter's slots; it authenticates none of them"
            );
            None
        }
    }
}

/// The door, as a middleware: take the header off the request, resolve it,
/// and on a match insert the [`AuthenticatedObserver`]. Never refuses.
pub async fn resolve_observer_credential(
    State(dir): State<Arc<PathBuf>>,
    mut req: Request,
    next: Next,
) -> Response {
    let presented: Vec<String> = req
        .headers()
        .get_all(HEADER)
        .iter()
        .map(|v| v.to_str().map(str::to_string).unwrap_or_default())
        .collect();
    req.headers_mut().remove(HEADER);
    let presented = match presented.as_slice() {
        [] => return next.run(req).await,
        [one] => one.clone(),
        many => {
            tracing::warn!(
                count = many.len(),
                "a request presented more than one observer credential; it passes with none"
            );
            return next.run(req).await;
        }
    };
    let path = req.uri().path().to_string();
    let observer = tokio::task::spawn_blocking(move || authenticate(&dir, &presented))
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "the observer credential resolution did not finish; the request passes with no observer");
            None
        });
    match observer {
        Some(observer) => {
            req.extensions_mut().insert(observer);
        }
        None => {
            tracing::warn!(%path, "an observer credential no single adapter's slot holds was presented; the request passes with no observer");
        }
    }
    next.run(req).await
}

/// `GET` [`WHOAMI_PATH`]: what the door made of the header presented — the
/// principal, actor, adapter and slot, or `resolved: false`. Never the
/// value, nor anything derived from it.
async fn whoami(observer: Option<axum::Extension<AuthenticatedObserver>>) -> Json<Value> {
    Json(match observer {
        Some(axum::Extension(o)) => json!({
            "resolved": true,
            "principal": o.principal,
            "actor_id": o.actor.to_string(),
            "adapter": o.adapter,
            "slot": o.slot,
        }),
        None => json!({ "resolved": false, "header": HEADER }),
    })
}

struct ObserverGateDoor {
    dir: PathBuf,
}

/// Admit the observer credential alone through the jobs machine gate on
/// the observer's three operations: the broker's identity read (car
/// 9963339e), the attestation intake, `POST` [`ATTESTATIONS_PATH`], and the
/// read of its adapter's recorded launches, `GET` [`LAUNCHES_PATH`].
///
/// WHY THE INTAKE (backlog 7bfa8db1, evidence 2026-12-14T07:00Z). The
/// observer's filing door posts there presenting this credential and no
/// estate token, because every agent door holds that token, the executor's
/// own among them, and an observer must be isolated from every root it
/// attests (design 89530c55). In `enforce` the gate refused it before this
/// module's door could resolve it. The same [`CredentialDoor`] the launcher
/// passes on its launch route (review f8d0b4f7 F1, car b1986b15) admits it.
///
/// WHY THE LAUNCH READ (2026-12-15). The observer looks up the launch its
/// launcher recorded before it reads a pod (design b1a57de0), from a pod
/// that holds neither the estate token nor the database. The invocation is
/// in the query, so what is opened here stays one exact path. The list of
/// launches still to be watched (design 3c174524 D1) is a query on that same
/// path, so it opened nothing more here.
///
/// It confers nothing: [`mount`]'s door still resolves the observer behind
/// the gate, the intake still refuses any request without an
/// [`AuthenticatedObserver`] and judges grant, isolation and freshness in
/// its store, and the launch read refuses one without it too.
pub fn gate_door(dir: PathBuf) -> Arc<dyn CredentialDoor> {
    Arc::new(ObserverGateDoor { dir })
}

/// The operations the observer credential is FOR at the machine gate:
/// exact method and exact path, never a prefix.
pub fn opens(method: &Method, path: &str) -> bool {
    (*method == Method::GET && path == WHOAMI_PATH)
        || (*method == Method::POST && path == ATTESTATIONS_PATH)
        || (*method == Method::GET && path == LAUNCHES_PATH)
}

impl CredentialDoor for ObserverGateDoor {
    fn name(&self) -> &str {
        "observer-credential"
    }

    fn opens(&self, method: &Method, path: &str) -> bool {
        opens(method, path)
    }

    fn authenticates<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let mut values = headers.get_all(HEADER).iter();
            let (Some(value), None) = (values.next(), values.next()) else {
                return false;
            };
            let Ok(value) = value.to_str() else {
                return false;
            };
            let value = value.to_owned();
            let dir = self.dir.clone();
            tokio::task::spawn_blocking(move || authenticate(&dir, &value).is_some())
                .await
                .unwrap_or_else(|error| {
                    tracing::error!(%error, "machine gate observer credential resolution did not finish");
                    false
                })
        })
    }
}

/// Mount the door over `app`: the whoami route, and the resolving layer
/// around every route `app` holds.
pub fn mount(app: Router, dir: PathBuf) -> Router {
    app.route(WHOAMI_PATH, get(whoami))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(dir),
            resolve_observer_credential,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field_writer::CredentialedCaller;
    use tower::ServiceExt;

    fn slots(files: &[(&str, &str)]) -> PathBuf {
        let dir = boss_testing::scratch_dir("observer-credential-unit");
        for (name, value) in files {
            boss_testing::write_file(&dir.join(name), value);
        }
        dir
    }

    /// What a route behind the door saw: the observer, whether any
    /// credentialed caller was inserted, whether the header survived, and
    /// the x-boss-user it was handed.
    async fn seen(
        observer: Option<axum::Extension<AuthenticatedObserver>>,
        caller: Option<axum::Extension<CredentialedCaller>>,
        headers: axum::http::HeaderMap,
    ) -> Json<Value> {
        Json(json!({
            "observer": observer.map(|axum::Extension(o)| json!({
                "principal": o.principal,
                "actor": o.actor.to_string(),
                "adapter": o.adapter,
                "slot": o.slot,
            })),
            "credentialed_caller": caller.is_some(),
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

    /// The actor is the text a grant row holds: it must parse back to
    /// itself, or `PgObserverGrants` refuses the row as inexact.
    #[test]
    fn an_adapter_s_observer_is_observer_colon_adapter_acting_as_an_automation() {
        assert_eq!(principal_of("factory-loop"), "observer:factory-loop");
        let actor = actor_of("factory-loop");
        assert_eq!(actor.to_string(), "automation:observer:factory-loop");
        assert_eq!(
            "automation:observer:factory-loop"
                .parse::<ActorId>()
                .unwrap(),
            actor
        );
        assert!(!actor.is_human() && !actor.is_agent());
    }

    #[test]
    fn a_value_authenticates_the_one_adapter_whose_slot_holds_it() {
        let dir = slots(&[
            (
                "factory-loop.current",
                "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01",
            ),
            (
                "app-conversation.next",
                "obsBBBBbbbbBBBBbbbbBBBBbbbbBBBBbbbb02",
            ),
        ]);
        assert_eq!(
            authenticate(&dir, "obsBBBBbbbbBBBBbbbbBBBBbbbbBBBBbbbb02"),
            Some(AuthenticatedObserver {
                principal: "observer:app-conversation".into(),
                actor: actor_of("app-conversation"),
                adapter: "app-conversation".into(),
                slot: "next",
            })
        );
        assert_eq!(
            authenticate(&dir, "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01").map(|o| o.adapter),
            Some("factory-loop".into())
        );
        assert_eq!(
            authenticate(&dir, "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa0X"),
            None
        );
        assert_eq!(authenticate(&dir, ""), None);
    }

    /// A value two adapters hold is a broker fault, read as no credential —
    /// never as whichever adapter a listing reached first.
    #[test]
    fn a_value_two_adapters_hold_authenticates_neither() {
        let shared = "obsSHAREDsharedSHAREDsharedSHAREDsh03";
        let dir = slots(&[
            ("factory-loop.current", shared),
            ("app-conversation.previous", shared),
        ]);
        assert_eq!(authenticate(&dir, shared), None);
    }

    #[test]
    fn no_directory_is_no_observer() {
        let dir = boss_testing::scratch_dir("observer-credential-none").join("absent");
        assert_eq!(
            authenticate(&dir, "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01"),
            None
        );
    }

    /// The door inserts the observer, takes the header off, and inserts
    /// nothing a declared writer or a selection would believe; x-boss-user
    /// passes untouched, so a caller's typed id is never the observer's.
    #[tokio::test]
    async fn the_door_inserts_the_observer_and_nothing_else() {
        let value = "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
        let dir = slots(&[("factory-loop.current", value)]);
        let user = r#"{"id":"agent-claude","name":"x","roles":[],"scopes":[]}"#;
        let got = get_json(dir, "/seen", &[(HEADER, value), ("x-boss-user", user)]).await;
        assert_eq!(got["observer"]["principal"], "observer:factory-loop");
        assert_eq!(got["observer"]["actor"], "automation:observer:factory-loop");
        assert_eq!(got["observer"]["adapter"], "factory-loop");
        assert_eq!(got["observer"]["slot"], "current");
        assert_eq!(got["credentialed_caller"], false);
        assert_eq!(got["header_reached_handler"], false);
        assert_eq!(got["x_boss_user"], user);
    }

    /// No value, an unknown value and two headers each pass with no
    /// observer — and the header never reaches the handler.
    #[tokio::test]
    async fn the_door_never_refuses_and_never_passes_the_value_on() {
        let value = "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
        let dir = slots(&[("factory-loop.current", value)]);
        for headers in [
            vec![],
            vec![(HEADER, "obsUNKNOWNunknownUNKNOWNunknownUNKN04")],
            vec![(HEADER, value), (HEADER, value)],
        ] {
            let got = get_json(dir.clone(), "/seen", &headers).await;
            assert_eq!(got["observer"], Value::Null, "{headers:?}");
            assert_eq!(got["header_reached_handler"], false, "{headers:?}");
            assert_eq!(got["credentialed_caller"], false, "{headers:?}");
        }
    }

    /// The broker's verify-by-effect read: what the door made of the
    /// header, never the value.
    #[tokio::test]
    async fn whoami_names_the_observer_and_never_the_value() {
        let value = "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
        let dir = slots(&[("factory-loop.previous", value)]);
        let got = get_json(dir.clone(), WHOAMI_PATH, &[(HEADER, value)]).await;
        assert_eq!(
            got,
            json!({
                "resolved": true,
                "principal": "observer:factory-loop",
                "actor_id": "automation:observer:factory-loop",
                "adapter": "factory-loop",
                "slot": "previous",
            })
        );
        assert!(!got.to_string().contains(value));
        let none = get_json(dir, WHOAMI_PATH, &[]).await;
        assert_eq!(none, json!({ "resolved": false, "header": HEADER }));
    }

    // crate pin — it reads the jobs binary's source, so an edit there can
    // red it (backlog 9cda1e26)
    #[test]
    fn the_jobs_binary_admits_the_observers_identity_read_at_the_machine_gate() {
        let binary = include_str!("bin/boss_jobs_api.rs");
        let door = "boss_jobs::observer_credential::gate_door(observer_slots.clone())";
        let mounted = "boss_jobs::observer_credential::mount(app, observer_slots)";
        let gate = "boss_core::machine_gate::mount_with_request_latency(";
        let (Some(door_at), Some(mount_at), Some(gate_at)) =
            (binary.find(door), binary.find(mounted), binary.find(gate))
        else {
            panic!("the jobs machine gate needs the observer door over the resolver's slots");
        };
        assert!(door_at < mount_at && mount_at < gate_at);
        let call = &binary[gate_at..];
        let call = &call[..call.find(");").expect("the gate call ends")];
        assert!(call.contains("vec![launcher_gate_door, observer_gate_door]"));
    }

    #[tokio::test]
    async fn the_machine_gate_admits_the_observer_credential_for_its_declared_operations_only() {
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, StatusCode};
        use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};

        const ESTATE: &str = "fixture-estate-token-0123456789abcdef0123456789abcdef";
        const OBSERVER: &str = "obsAAAAaaaaAAAAaaaaAAAAaaaaAAAAaaaa01";
        const AMBIGUOUS: &str = "obsSHAREDsharedSHAREDsharedSHAREDsh03";
        const UNKNOWN: &str = "obsUNKNOWNunknownUNKNOWNunknownUNKN04";
        const PROTECTED: &str = "/fixture-protected";
        let launch_read = format!("{LAUNCHES_PATH}?invocation={}", uuid::Uuid::nil());
        let dir = slots(&[
            ("factory-loop.current", OBSERVER),
            ("factory-loop.next", AMBIGUOUS),
            ("app-conversation.current", AMBIGUOUS),
        ]);
        let gate = MachineGate::new(
            "jobs",
            &[],
            Reading::new(Mode::Enforce, Slots::new(Some(ESTATE.into()), None, None)),
        )
        .with_doors(vec![gate_door(dir.clone())]);
        // A stand-in at the intake's own path, answering on every method, so
        // a refusal below is the gate's and never a missing route's.
        let routes = Router::new()
            .route(PROTECTED, axum::routing::any(seen))
            .route(ATTESTATIONS_PATH, axum::routing::any(seen))
            .route(
                &format!("{ATTESTATIONS_PATH}/fixture"),
                axum::routing::any(seen),
            )
            .route(LAUNCHES_PATH, axum::routing::any(seen))
            .route(
                &format!("{LAUNCHES_PATH}/fixture"),
                axum::routing::any(seen),
            );
        let app = gated(mount(routes, dir), Arc::new(gate));

        // The attestation intake (7bfa8db1, evidence 2026-12-14T07:00Z): the
        // observer's credential, presented alone, passes the gate on POST
        // there, and the door behind the gate still resolves who it is and
        // takes the value off before the handler.
        let (status, body) = {
            let request = Request::post(ATTESTATIONS_PATH).header(HEADER, OBSERVER);
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            // A gate refusal is no JSON; the status says which it was.
            (
                status,
                serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
            )
        };
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["observer"]["actor"],
            "automation:observer:factory-loop"
        );
        assert_eq!(body["observer"]["slot"], "current");
        assert_eq!(body["header_reached_handler"], false);
        assert_eq!(body["credentialed_caller"], false);
        assert!(!body.to_string().contains(OBSERVER));

        let (status, body) = {
            let request = Request::get(WHOAMI_PATH).header(HEADER, OBSERVER);
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        };
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["actor_id"], "automation:observer:factory-loop");
        assert_eq!(body["slot"], "current");
        assert!(!body.to_string().contains(OBSERVER));

        // The launch read (2026-12-15), whose invocation rides in the query:
        // the path the gate compares stays exact.
        let response = app
            .clone()
            .oneshot(
                Request::get(&launch_read)
                    .header(HEADER, OBSERVER)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        for request in [
            Request::get(WHOAMI_PATH),
            Request::get(WHOAMI_PATH).header(HEADER, AMBIGUOUS),
            Request::get(WHOAMI_PATH)
                .header(HEADER, OBSERVER)
                .header(HEADER, OBSERVER),
            Request::get(PROTECTED).header(HEADER, OBSERVER),
            Request::post(WHOAMI_PATH).header(HEADER, OBSERVER),
            // The intake opens to the credential on POST alone, on its exact
            // path, for exactly one value one adapter holds, and never
            // beside an estate token value: any value, even a wrong one,
            // makes the caller an estate caller the slots judge.
            Request::post(ATTESTATIONS_PATH),
            Request::post(ATTESTATIONS_PATH).header(HEADER, AMBIGUOUS),
            Request::post(ATTESTATIONS_PATH).header(HEADER, UNKNOWN),
            Request::post(ATTESTATIONS_PATH)
                .header(HEADER, OBSERVER)
                .header(HEADER, OBSERVER),
            Request::post(ATTESTATIONS_PATH)
                .header(HEADER, OBSERVER)
                .header(boss_core::machine_token::HEADER, UNKNOWN),
            Request::get(ATTESTATIONS_PATH).header(HEADER, OBSERVER),
            Request::put(ATTESTATIONS_PATH).header(HEADER, OBSERVER),
            Request::post(format!("{ATTESTATIONS_PATH}/fixture")).header(HEADER, OBSERVER),
            Request::post(format!("{ATTESTATIONS_PATH}/")).header(HEADER, OBSERVER),
            // The launch route opens to it on GET alone: an observer never
            // files a launch, which is the launcher's.
            Request::get(&launch_read),
            Request::get(&launch_read).header(HEADER, UNKNOWN),
            Request::get(&launch_read)
                .header(HEADER, OBSERVER)
                .header(boss_core::machine_token::HEADER, UNKNOWN),
            Request::post(LAUNCHES_PATH).header(HEADER, OBSERVER),
            Request::put(LAUNCHES_PATH).header(HEADER, OBSERVER),
            Request::get(format!("{LAUNCHES_PATH}/")).header(HEADER, OBSERVER),
            Request::get(format!("{LAUNCHES_PATH}/fixture")).header(HEADER, OBSERVER),
        ] {
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        let request = Request::get(PROTECTED).header(boss_core::machine_token::HEADER, ESTATE);
        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// `observer:*` stays out of the declared-writer list until a protocol
    /// needs it AND a credential is delivered (module doc; runner:ops's
    /// precedent, row E of design b08725c2).
    #[test]
    fn no_observer_principal_is_a_declarable_writer_yet() {
        for p in crate::field_writer::RESOLVABLE_PRINCIPALS {
            assert!(
                !p.starts_with(PRINCIPAL_PREFIX),
                "`{p}` is declarable before any observer credential is delivered"
            );
        }
    }
}
