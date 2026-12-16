//! The observer's HTTP filing door: the cycle's [`AttestationDoor`] over the
//! jobs API's attestation intake, presenting the observer's own credential
//! (designs 89530c55 and 38d4db5b Q1; backlog 7bfa8db1, next_action step 1).
//!
//! WHY. The read-and-file cycle ([`super::cycle::FactoryPodObserver`], car
//! fce7287e) files through a port, and only test doubles implemented it, so
//! nothing it read could reach the intake (`super::super::intake`, car
//! 966af3b8). This is the production side of that port, and nothing else.
//!
//! WHO IT IS. One request per filing, `POST` [`ATTESTATIONS_PATH`], carrying
//! the attestation as its whole body and the credential in
//! [`crate::observer_credential::HEADER`], and no other identity. It is built
//! on a plain client, never `boss_core::http_client::base`: that client
//! stamps the estate machine token, which every agent door holds, the
//! executor's own among them, and an observer must be isolated from every
//! root it attests (89530c55). No `x-boss-user` is sent either; the intake
//! reads none. Proxies and redirects are off, as for every credential-bearing
//! client in the tree, so the value goes to the address the caller named and
//! nowhere else.
//!
//! WHAT IT ANSWERS, read from the intake's own words (`intake::attest`):
//! - [`Filing::Retained`] only for a success status whose `outcome` is
//!   `attested` or `already-attested` AND whose `observer`, `adapter` and
//!   `evidence` are this attestation's. An answer about another filing says
//!   nothing about this one.
//! - [`Filing::Refused`] for an `outcome` of `refused` on an error status:
//!   the intake judged it and retained nothing. Its `why` is quoted.
//! - [`Filing::AlreadyStopped`] for the one refusal that names itself
//!   [`ALREADY_STOPPED`] (design 3c174524 D4), and only when this attestation
//!   says Running and the answer names its `evidence`. No other refusal says
//!   anything about the root, and prose is never read for it.
//! - [`Filing::Unknown`] for everything else: the intake's own `unknown`, no
//!   answer in time, a redirect, a body over [`MAX_ANSWER_BYTES`], and any
//!   answer that is not the intake's (a gate or a proxy in front of it),
//!   whose body is never quoted. On Unknown the cycle files the same
//!   attestation again, under its own evidence id, until the intake answers
//!   that it is retained, or a change of state or the heartbeat replaces it (`super::cycle`, WHEN AN ANSWER
//!   IS LOST). So an answer this door cannot read costs no extra fact, and
//!   is never a false Retained.
//!
//! WHO FILES THROUGH IT. The cycle, repeated by the observer's loop
//! (`super::cycle::watch`), one for each launch its program watches
//! (`super::cycle::program`, 2026-12-16), which nothing starts yet.
//!
//! NO VALUE LEAVES THIS MODULE. The credential is a sensitive header value;
//! it is in no error, log line, Debug output or [`Filing`] text.
//!
//! WHAT IT DOES NOT DO, as of 2026-12-16. The observer pod builds it, and
//! the pod reader beside it (`super::api_server`), only once a credential
//! is minted to hand it, and none has been. The jobs API mounts the intake
//! (2026-12-15), and its machine gate admits this door's request, the
//! credential presented alone on `POST` [`ATTESTATIONS_PATH`]
//! (`crate::observer_credential::gate_door`, 2026-12-14; it had refused it
//! in enforce, recorded on 7bfa8db1 at 2026-12-14T07:00Z).

use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::HeaderValue;
use serde_json::Value;

use super::super::{Attestation, Lifecycle};
use super::api_server::{capped, causes};
use super::cycle::{AttestationDoor, Filing};

/// The intake's path. One definition: the intake re-exports it, and spells
/// its route as the literal the request-latency inventory reads.
pub const ATTESTATIONS_PATH: &str = "/api/jobs/root-attestations";

/// The `refusal` the intake answers a Running filed after its root's stop
/// was kept. Defined beside the door that reads it, as the path is, because
/// the intake is built only with PostgreSQL; the intake re-exports it.
pub const ALREADY_STOPPED: &str = "already-stopped";

/// The most of one answer's body this door takes. A bound, not a tunable:
/// the intake answers a few short fields and one sentence, and the longest
/// of them an adapter's name, so this is many times any answer it can give.
pub const MAX_ANSWER_BYTES: usize = 16 * 1024;

/// Why a door was not built. Never carries the credential.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DoorUnbuilt {
    #[error("no observer credential was given")]
    NoCredential,
    #[error("the observer credential cannot be presented as a header value")]
    CredentialNotAHeader,
    #[error("a request needs a deadline: the timeout must be positive")]
    NoDeadline,
    #[error("the HTTP client could not be built: {0}")]
    Client(String),
}

/// The observer's credential as a header, and the client every request of
/// its carries it on, for this door and the launch lookup
/// (`super::launch_record::http`). See the module's WHO IT IS.
pub(super) fn presenting(
    credential: &str,
    timeout: Duration,
) -> Result<(HeaderValue, reqwest::Client), DoorUnbuilt> {
    if credential.is_empty() {
        return Err(DoorUnbuilt::NoCredential);
    }
    let mut credential =
        HeaderValue::from_str(credential).map_err(|_| DoorUnbuilt::CredentialNotAHeader)?;
    credential.set_sensitive(true);
    if timeout.is_zero() {
        return Err(DoorUnbuilt::NoDeadline);
    }
    let http = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| DoorUnbuilt::Client(e.to_string()))?;
    Ok((credential, http))
}

pub struct HttpAttestationDoor {
    url: String,
    credential: HeaderValue,
    http: reqwest::Client,
}

impl std::fmt::Debug for HttpAttestationDoor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpAttestationDoor")
            .field("url", &self.url)
            .field("credential", &"<withheld>")
            .finish()
    }
}

impl HttpAttestationDoor {
    /// A door to the jobs API at `jobs_api` (its base URL), presenting
    /// `credential`. `timeout` bounds each filing, and is the caller's: the
    /// loop that builds this door owns the deadline beside the cycle's
    /// heartbeat, so this module declares no number of its own.
    pub fn new(jobs_api: &str, credential: &str, timeout: Duration) -> Result<Self, DoorUnbuilt> {
        let (credential, http) = presenting(credential, timeout)?;
        Ok(Self {
            url: format!("{}{ATTESTATIONS_PATH}", jobs_api.trim_end_matches('/')),
            credential,
            http,
        })
    }
}

#[async_trait]
impl AttestationDoor for HttpAttestationDoor {
    async fn file(&self, attested: &Attestation) -> Filing {
        let sent = self
            .http
            .post(&self.url)
            .header(crate::observer_credential::HEADER, self.credential.clone())
            .json(attested)
            .send()
            .await;
        let resp = match sent {
            Ok(resp) => resp,
            // reqwest's error names the URL and the cause, never a header.
            Err(e) => {
                return Filing::Unknown(format!(
                    "POST {}: the intake did not answer ({})",
                    self.url,
                    causes(&e)
                ));
            }
        };
        let status = resp.status();
        let answer: Option<Value> = match capped(resp, MAX_ANSWER_BYTES).await {
            Ok(body) => serde_json::from_slice(&body).ok(),
            Err(why) => {
                return Filing::Unknown(format!(
                    "POST {}: answered {status}, and {why}; whether the attestation was \
                     retained is unknown",
                    self.url
                ));
            }
        };
        judge(&self.url, status, answer.as_ref(), attested)
    }
}

/// What the intake's answer says about `attested`. See the module's WHAT IT
/// ANSWERS.
fn judge(
    url: &str,
    status: reqwest::StatusCode,
    answer: Option<&Value>,
    attested: &Attestation,
) -> Filing {
    let foreign = || {
        Filing::Unknown(format!(
            "POST {url}: answered {status}, which is not the intake's answer; whether the \
             attestation was retained is unknown"
        ))
    };
    let Some(answer) = answer else {
        return foreign();
    };
    let field = |name: &str| answer.get(name).and_then(Value::as_str);
    let why = || field("why").unwrap_or("no reason given").to_owned();
    let names_this =
        || field("evidence") == Some(attested.observation.evidence.to_string().as_str());
    let another = || {
        Filing::Unknown(format!(
            "POST {url}: answered {status} about another attestation than evidence {}; whether \
             this one was retained is unknown",
            attested.observation.evidence
        ))
    };
    match field("outcome") {
        Some("attested" | "already-attested") if status.is_success() => {
            let this = field("observer") == Some(attested.observer.to_string().as_str())
                && field("adapter") == Some(attested.observation.binding.adapter.as_str())
                && names_this();
            if this { Filing::Retained } else { another() }
        }
        Some("refused") if status.is_client_error() || status.is_server_error() => {
            let why = format!("{status}: {}", why());
            if field("refusal") != Some(ALREADY_STOPPED) {
                Filing::Refused(why)
            } else if names_this() && attested.observation.state == Lifecycle::Running {
                Filing::AlreadyStopped(why)
            } else {
                another()
            }
        }
        Some("unknown") if !status.is_success() => Filing::Unknown(format!("{status}: {}", why())),
        _ => foreign(),
    }
}

#[cfg(test)]
mod tests;
