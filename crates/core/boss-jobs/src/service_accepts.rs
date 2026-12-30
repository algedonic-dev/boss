//! A completion another service must accept before it is written (design
//! a62c9eac D2-D4, backlog 4aac7fa7).
//!
//! Some steps make another service act by completing: three of a tenant's
//! steps post to its books that way. That service hears of the completion
//! afterwards, so what it refuses was already recorded and could not be
//! edited. On 2026-12-16 a step named a locked month, completed, and posted
//! nothing. A step whose protocol names one of these contracts is put to the
//! service first, as the very event its completion would send.
//!
//! Core names no service. Which contract asks which address is this
//! deployment's own declaration ([`ENV`]), and a protocol names the contract.
use crate::completion_contract::{CompletionContract, Unread};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use boss_core::job::{Job, Step};
use boss_policy_client::{AccessTier, User};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

/// `<contract>=<service><path>`, comma separated: the service by its
/// `boss-ports` name, the path as that service routes it.
pub const ENV: &str = "BOSS_COMPLETION_CHECKS";

/// The most of an answer that is read. A refusal is a sentence.
const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// Each declared contract and the address it asks. Refused whole on one
/// entry that cannot be read, naming it.
pub fn declared(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut checks = BTreeMap::new();
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let parts = entry.split_once('=').and_then(|(contract, target)| {
            let at = target.find('/')?;
            let (service, path) = target.split_at(at);
            let known = boss_ports::all().any(|port| port.name == service);
            (!contract.is_empty() && known && path.len() > 1).then_some((contract, service, path))
        });
        let Some((contract, service, path)) = parts else {
            return Err(format!(
                "{ENV} entry `{entry}` is not <contract>=<service><path> with a service of the port table"
            ));
        };
        let url = format!("{}{path}", boss_ports::url(service));
        if checks.insert(contract.to_owned(), url).is_some() {
            return Err(format!("{ENV} names `{contract}` twice"));
        }
    }
    Ok(checks)
}

/// What the service answers: what the event would leave, and why it would
/// not. Both lists are always there, so a body without them is no answer.
#[derive(Deserialize)]
struct Answer {
    facts: Vec<serde_json::Value>,
    refused: Vec<String>,
}

pub struct ServiceAccepts {
    url: String,
    http: boss_core::machine_token::Client,
}

impl ServiceAccepts {
    pub fn new(url: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10));
        Ok(Self::with_client(
            url,
            boss_core::machine_token::Client::build(http)?,
        ))
    }
    pub fn with_client(url: String, http: boss_core::machine_token::Client) -> Self {
        Self { url, http }
    }

    /// The question reads and writes nothing, so it is signed as this
    /// service with the reading role alone. Who completes the step is on the
    /// event, and need hold no grant on the other service's records.
    fn reader() -> User {
        User {
            role: boss_core::roles::AUDIT_READONLY_ROLE.into(),
            access_tier: AccessTier::Auditor,
            ..User::service("jobs")
        }
    }

    async fn ask(&self, event: &boss_core::event::Event) -> Result<Answer, String> {
        let signed = serde_json::to_string(&Self::reader()).map_err(|e| e.to_string())?;
        let mut response = self
            .http
            .request(reqwest::Method::POST, &self.url)
            .header("x-boss-user", signed)
            .json(event)
            .send()
            .await
            .map_err(|e| format!("{} did not answer: {e}", self.url))?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("{} stopped answering: {e}", self.url))?
        {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(format!(
                    "{} answered more than {MAX_ANSWER_BYTES} bytes",
                    self.url
                ));
            }
            body.extend_from_slice(&chunk);
        }
        let said = || {
            String::from_utf8_lossy(&body)
                .chars()
                .take(300)
                .collect::<String>()
        };
        if status != reqwest::StatusCode::OK {
            return Err(format!("{} answered {status}: {}", self.url, said()));
        }
        serde_json::from_slice(&body)
            .map_err(|e| format!("{} gave no judgement ({e}): {}", self.url, said()))
    }
}

#[async_trait]
impl CompletionContract for ServiceAccepts {
    async fn validate(&self, job: &Job, step: &Step, actor: &User) -> Result<()> {
        let actor = actor
            .ambient_actor()
            .context("a completion another service judges must name who completes it")?;
        let stamp =
            boss_core::publisher::EventStamp::new("jobs", actor).with_partition(job.partition);
        // The doors date a completion after its contract is judged.
        let mut step = step.clone();
        step.completed_on
            .get_or_insert_with(|| stamp.timestamp.date_naive());
        let event = crate::events::step_completion_markers(&stamp, Some(job), &step, None)
            .into_iter()
            .find(|event| event.kind.starts_with("step.done."))
            .context("this step has no kind, so its completion tells no other service")?;
        let answer = self.ask(&event).await.map_err(Unread::Service)?;
        ensure!(answer.refused.is_empty(), "{}", answer.refused.join("; "));
        // A protocol names the contract because completing the step must
        // leave something there.
        ensure!(
            !answer.facts.is_empty(),
            "completing this step would record nothing, and its protocol says that it must"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_declaration_names_a_contract_a_known_service_and_a_path() {
        let read = declared("books-v1=ledger/api/ledger/ask, other-v1=content/api/x,").unwrap();
        assert_eq!(
            read,
            BTreeMap::from([
                (
                    "books-v1".to_owned(),
                    format!("{}/api/ledger/ask", boss_ports::url("ledger"))
                ),
                (
                    "other-v1".to_owned(),
                    format!("{}/api/x", boss_ports::url("content"))
                ),
            ])
        );
        assert_eq!(declared("").unwrap(), BTreeMap::new());
        for wrong in [
            "books-v1",
            "=ledger/api",
            "books-v1=ledger",
            "books-v1=ledger/",
            "books-v1=no-such-service/api",
            "books-v1=http://10.0.0.1/api",
            "a=ledger/x,a=content/y",
        ] {
            assert!(declared(wrong).is_err(), "{wrong}");
        }
    }
}
