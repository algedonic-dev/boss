//! The launcher credential door: the jobs API knows a factory seat's
//! launcher by a credential it PRESENTS, never by the id it types (design
//! b1a57de0, Q1 answered by David 2026-12-13 14:54Z: option A; backlog
//! 7bfa8db1, step 1 of its next_action).
//!
//! WHY. The observer judges a factory pod against the launch its launcher
//! recorded (`crate::root_invocation::observer::factory_pod::launch_record`),
//! so that record must not be writable by the seat it describes. Every agent
//! door holds the estate machine token, the seat's own door included, and
//! the observer's credential is the observer's: option A gave the launcher
//! an identity of its own, `automation:launcher:<adapter>`, minted by the
//! broker the same way as the observer's and held in the boss namespace,
//! out of a seat's reach (b1a57de0 decision 5). One program starts seats,
//! another reports their end.
//!
//! WHAT IT RESOLVES. A request carrying [`HEADER`] has the value compared,
//! in constant time, against every slot in the mounted slot directory
//! ([`DIR_ENV`], default [`DEFAULT_DIR`]): one file per adapter and slot,
//! `<adapter>.<slot>`, resolved by the runner door's own resolution
//! ([`crate::runner_credential::resolve`]), exactly as the observer door
//! does, so the slot shape, the entry cap and the ambiguity rule stay one
//! definition. A value exactly one adapter's slots hold inserts an
//! [`AuthenticatedLauncher`]: principal `launcher:<adapter>`, actor
//! [`launcher_of`] — the only filer `judge_launch` admits.
//!
//! WHAT IT DOES NOT DO. It inserts no [`crate::field_writer::CredentialedCaller`],
//! no [`crate::observer_credential::AuthenticatedObserver`], and rewrites no
//! `x-boss-user`: a launcher credential satisfies no declared writer,
//! attests nothing and confers no role, scope or grant. Three routes read
//! the `AuthenticatedLauncher` it inserts: the launch route
//! (`launch_record::route`), this module's own whoami read and, since
//! 2026-12-15, the attestation intake, which refuses a caller presenting it
//! beside an observer's. As of 2026-12-15 the broker's handler for it
//! (`credential.rotate.launcher`) and the jobs API's mount of the Secret
//! are in the tree, and nothing is minted: the Secret is empty or absent,
//! and the mount is `optional`. The launcher pod and its Role are later
//! cars of b1a57de0, and the first mint is an act on David's passkey.
//! `launcher:*` is NOT in
//! [`crate::field_writer::RESOLVABLE_PRINCIPALS`] (pinned below).
//!
//! THROUGH THE MACHINE GATE (review f8d0b4f7 F1, 2026-12-14). The jobs
//! API's machine gate wraps this door and, in `enforce`, refused a request
//! with no estate token before this door could resolve it, so a launcher
//! presenting only its own credential never reached the route. The same
//! slot directory is therefore also a door of that gate ([`gate_door`]):
//! the gate admits a launcher's credential presented alone on [`opens`]'
//! two operations, the launch filing and the whoami read, and every other
//! route keeps the estate token's policy. The launcher holds no estate
//! token, which every seat's door holds.
//!
//! IT NEVER REFUSES (DR rule 62dac114). No header, a value no slot holds, an
//! unreadable directory, an ambiguous value or two headers: each passes the
//! request on with no launcher. The header is REMOVED before the request
//! goes on, so no handler, log or proxy downstream ever holds the value.
//! With no Secret the directory is empty or absent, and every request reads as
//! it did before this door existed.
//!
//! NO VALUE LEAVES THIS MODULE: not in a log line, an error, the whoami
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

use crate::root_invocation::observer::factory_pod::launch_record::{
    LAUNCHER_PRINCIPAL_PREFIX, LAUNCHES_PATH, launcher_of,
};
use crate::runner_credential::Resolution;

/// The header a launcher presents its credential in. An `x-boss-` name on
/// purpose: the gateway strips every inbound `x-boss-*` header at the edge,
/// so a browser can never carry one to this door.
pub const HEADER: &str = "x-boss-launcher-credential";

/// The slot directory: the mount of the broker's launcher Secret, once one
/// exists.
pub const DIR_ENV: &str = "BOSS_LAUNCHER_CREDENTIAL_DIR";
pub const DEFAULT_DIR: &str = "/etc/boss/launcher-credential";

/// What the door made of the presented header: the broker's
/// verify-by-effect read. Under `/api/jobs/` so every door that routes the
/// jobs API by path already reaches it.
pub const WHOAMI_PATH: &str = "/api/jobs/launcher-credential";

/// A launcher the door authenticated. Only this door inserts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedLauncher {
    /// `launcher:<adapter>`.
    pub principal: String,
    /// `automation:launcher:<adapter>`: the filer `judge_launch` admits.
    pub actor: ActorId,
    /// The harness adapter whose slot held the value.
    pub adapter: String,
    /// The slot that held it (`current`, `next` or `previous`).
    pub slot: &'static str,
}

/// The principal of `adapter`'s launcher credential.
pub fn principal_of(adapter: &str) -> String {
    format!("{LAUNCHER_PRINCIPAL_PREFIX}{adapter}")
}

/// The slot directory, from the environment or its default.
pub fn dir() -> PathBuf {
    std::env::var_os(DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DIR))
}

/// The launcher `presented` authenticates under `dir`, if exactly one
/// adapter's slots hold it. Blocking: the door runs it on the blocking pool.
pub fn authenticate(dir: &Path, presented: &str) -> Option<AuthenticatedLauncher> {
    match crate::runner_credential::resolve(dir, presented) {
        Resolution::Resolved {
            host: adapter,
            slot,
        } => Some(AuthenticatedLauncher {
            principal: principal_of(&adapter),
            actor: launcher_of(&adapter),
            adapter,
            slot,
        }),
        Resolution::Unmatched => None,
        Resolution::Ambiguous { hosts: adapters } => {
            tracing::error!(
                ?adapters,
                "a launcher credential is held by more than one adapter's slots; it authenticates none of them"
            );
            None
        }
    }
}

/// The door, as a middleware: take the header off the request, resolve it,
/// and on a match insert the [`AuthenticatedLauncher`]. Never refuses.
pub async fn resolve_launcher_credential(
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
                "a request presented more than one launcher credential; it passes with none"
            );
            return next.run(req).await;
        }
    };
    let path = req.uri().path().to_string();
    let launcher = tokio::task::spawn_blocking(move || authenticate(&dir, &presented))
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "the launcher credential resolution did not finish; the request passes with no launcher");
            None
        });
    match launcher {
        Some(launcher) => {
            req.extensions_mut().insert(launcher);
        }
        None => {
            tracing::warn!(%path, "a launcher credential no single adapter's slot holds was presented; the request passes with no launcher");
        }
    }
    next.run(req).await
}

/// `GET` [`WHOAMI_PATH`]: what the door made of the header presented: the
/// principal, actor, adapter and slot, or `resolved: false`. Never the
/// value, nor anything derived from it.
async fn whoami(launcher: Option<axum::Extension<AuthenticatedLauncher>>) -> Json<Value> {
    Json(match launcher {
        Some(axum::Extension(l)) => json!({
            "resolved": true,
            "principal": l.principal,
            "actor_id": l.actor.to_string(),
            "adapter": l.adapter,
            "slot": l.slot,
        }),
        None => json!({ "resolved": false, "header": HEADER }),
    })
}

/// The operations a launcher's credential is FOR: filing a launch, and the
/// whoami read that verifies the credential by its effect. The machine
/// gate's launcher door opens these and nothing else.
pub fn opens(method: &Method, path: &str) -> bool {
    (*method == Method::POST && path == LAUNCHES_PATH)
        || (*method == Method::GET && path == WHOAMI_PATH)
}

/// The launcher credential as a door of the jobs API's machine gate
/// (review f8d0b4f7 F1 on car b1986b15): see [`gate_door`].
struct GateDoor {
    dir: Arc<PathBuf>,
}

/// The machine gate's launcher door over the slot directory `dir`, the
/// same one [`mount`] resolves from.
///
/// WHY. The gate wraps every route of the jobs API and, in `enforce`,
/// refuses a request without the estate token before this module's door
/// runs. A launcher holds no estate token, and must not: every agent door
/// holds it, the seat's own included, so requiring it would hand the
/// launcher everything the token opens (b1a57de0 Q1, policy L1). This door
/// lets the gate admit a request that presents no estate token value, on
/// [`opens`]' two operations only, when exactly one launcher credential
/// value is presented and exactly one adapter's slot holds it. It confers
/// nothing: [`mount`]'s door still resolves the launcher behind the gate,
/// and the route still judges it. The observer's credential opens nothing
/// here.
pub fn gate_door(dir: PathBuf) -> Arc<dyn CredentialDoor> {
    Arc::new(GateDoor { dir: Arc::new(dir) })
}

impl CredentialDoor for GateDoor {
    fn name(&self) -> &str {
        "launcher-credential"
    }

    fn opens(&self, method: &Method, path: &str) -> bool {
        opens(method, path)
    }

    fn authenticates<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let mut values = headers.get_all(HEADER).iter();
        let presented = match (values.next(), values.next()) {
            (Some(one), None) => one.to_str().ok().map(str::to_string),
            _ => None,
        };
        let dir = Arc::clone(&self.dir);
        Box::pin(async move {
            let Some(presented) = presented else {
                return false;
            };
            tokio::task::spawn_blocking(move || authenticate(&dir, &presented).is_some())
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = %e, "the machine gate's launcher door did not finish resolving; the request is judged as an estate caller");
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
            resolve_launcher_credential,
        ))
}

#[cfg(test)]
mod tests;
