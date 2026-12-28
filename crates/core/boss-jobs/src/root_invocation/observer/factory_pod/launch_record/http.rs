//! The observer's HTTP reads of the launch records: the cycle's
//! [`RecordedFactoryLaunches`] and its program's [`UnfinishedFactoryLaunches`]
//! over the jobs API's launch route, presenting the observer's own
//! credential (designs b1a57de0, 38d4db5b Q1 and 3c174524 D1; backlog
//! 7bfa8db1).
//!
//! WHY. The loop (`super::super::cycle::watch`) looks an invocation's launch
//! up before it reads a pod, and is to run in a pod of its own with no
//! database. Only the PostgreSQL store implemented that lookup. The route
//! answers it since car 04de9c7f (`GET` [`LAUNCHES_PATH`]); this is the side
//! that asks, and nothing else.
//!
//! WHO IT IS. The observer's credential and no other identity, on the client
//! the filing door is built on (`super::super::filing::presenting`): never
//! the estate machine token, which the seats it reports on hold too, and no
//! fallback to it when the credential is refused.
//!
//! WHAT IT ANSWERS. Four things the route can say about the invocation asked
//! for, each only on its own status and only when the answer names that
//! invocation:
//! - `Some(record)`: `200 recorded`, and the record is that invocation's too.
//! - `None`: `404 not-recorded`. Nothing else is "not launched", a 404 from
//!   something in front of the route included.
//! - [`LaunchRefusal::Malformed`]: `500 malformed`, what is stored is no
//!   launch record and asking again will not change it.
//! - [`LaunchRefusal::Unavailable`]: `503 unavailable`, the store is down.
//!
//! Everything else is [`LaunchRefusal::Unread`], naming its cause: a refusal
//! in the route's own words, no answer in time, a redirect, an answer about
//! another invocation, a body over [`MAX_ANSWER_BYTES`], and any answer that
//! is not the route's, whose body is never quoted. The cycle turns every one
//! of these errors into `NoEvidence`, reads no pod and files nothing.
//!
//! THE LIST (design 3c174524 D1 and D2, 2026-12-16). `?list=unfinished`
//! answers a page, and a page that says it was `cut` goes on `after` its last
//! invocation. A launch missing from the list ends a watch, so what this
//! module answers is every page or an error, never the pages it got: one
//! that was refused, unanswered or is not the route's leaves nothing. A page
//! counts only for the factory-loop adapter and the place asked for, and a
//! list that could not go on (cut with nothing listed, or naming a launch
//! twice) is refused rather than asked for without end.
//!
//! NO VALUE LEAVES THIS MODULE. The credential is a sensitive header value;
//! it is in no error or Debug output.
//!
//! WHAT IT DOES NOT DO, as of 2026-12-16. Only the observer's program
//! (`super::super::cycle::program`) builds it, and the observer pod builds
//! that only once a credential is minted to hand it; none has been.
//! It does not judge the record: the cycle does (`judge_launch`).

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::HeaderValue;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::api_server::{capped, causes};
use super::super::cycle::RecordedFactoryLaunches;
use super::super::cycle::program::UnfinishedFactoryLaunches;
use super::super::filing::{DoorUnbuilt, presenting};
use super::super::launch::FACTORY_LOOP_ADAPTER;
use super::{LAUNCHES_PATH, LaunchRecord, LaunchRefusal};

/// The most of one answer's body this reader takes. A bound, not a tunable:
/// `root_factory_pod_launches` refuses a record over 4096 bytes by its own
/// CHECK, and the route adds two short fields around it, so four times that
/// is past any answer the route can give. A page of the list is at most a
/// hundred invocations (`postgres::MOST_UNFINISHED_LISTED`), a quarter of it.
pub const MAX_ANSWER_BYTES: usize = 16 * 1024;

pub struct HttpLaunchRecords {
    url: String,
    credential: HeaderValue,
    http: reqwest::Client,
}

impl std::fmt::Debug for HttpLaunchRecords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpLaunchRecords")
            .field("url", &self.url)
            .field("credential", &"<withheld>")
            .finish()
    }
}

impl HttpLaunchRecords {
    /// A lookup at the jobs API at `jobs_api` (its base URL), presenting
    /// `credential`. `timeout` bounds each lookup, its body included, and is
    /// the caller's, as the filing door's is.
    pub fn new(jobs_api: &str, credential: &str, timeout: Duration) -> Result<Self, DoorUnbuilt> {
        let (credential, http) = presenting(credential, timeout)?;
        Ok(Self {
            url: format!("{}{LAUNCHES_PATH}", jobs_api.trim_end_matches('/')),
            credential,
            http,
        })
    }

    /// The route's status and body for one `url`, whatever they say.
    async fn ask(&self, url: &str) -> Result<(StatusCode, Vec<u8>), LaunchRefusal> {
        let unread = |why: String| LaunchRefusal::Unread(format!("GET {url}: {why}"));
        // reqwest's error names the URL and the cause, never a header.
        let resp = self
            .http
            .get(url)
            .header(crate::observer_credential::HEADER, self.credential.clone())
            .send()
            .await
            .map_err(|e| unread(format!("the jobs API did not answer ({})", causes(&e))))?;
        let status = resp.status();
        let body = capped(resp, MAX_ANSWER_BYTES)
            .await
            .map_err(|why| unread(format!("answered {status}, and {why}")))?;
        Ok((status, body))
    }
}

#[async_trait]
impl RecordedFactoryLaunches for HttpLaunchRecords {
    async fn launch(&self, invocation: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal> {
        let url = format!("{}?invocation={invocation}", self.url);
        let (status, body) = self.ask(&url).await?;
        judge(&url, status, &body, invocation)
    }
}

#[async_trait]
impl UnfinishedFactoryLaunches for HttpLaunchRecords {
    /// See the module's THE LIST.
    async fn unfinished(&self, paged: &(dyn Fn() + Sync)) -> Result<Vec<Uuid>, LaunchRefusal> {
        let mut listed = Vec::new();
        let mut seen = HashSet::new();
        let mut after = None;
        loop {
            let mut url = format!("{}?list=unfinished", self.url);
            if let Some(after) = after {
                url.push_str(&format!("&after={after}"));
            }
            let (status, body) = self.ask(&url).await?;
            let page = judge_page(&url, status, &body, after)?;
            let endless = |why: &str| {
                LaunchRefusal::Unread(format!("GET {url}: answered {status} with a list {why}"))
            };
            if !page.unfinished.iter().all(|id| seen.insert(*id)) {
                return Err(endless("that names a launch twice"));
            }
            listed.extend(page.unfinished);
            if !page.cut {
                return Ok(listed);
            }
            let last = listed.last().copied();
            if last == after {
                return Err(endless("cut before its first launch"));
            }
            after = last;
            paged();
        }
    }
}

/// One page of the list, as the route spells it.
#[derive(Deserialize)]
struct Page {
    unfinished: Vec<Uuid>,
    cut: bool,
}

/// What the route's answer says the unfinished launches `after` are.
fn judge_page(
    url: &str,
    status: StatusCode,
    body: &[u8],
    after: Option<Uuid>,
) -> Result<Page, LaunchRefusal> {
    let answer: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if let Some(refused) = refusal(url, status, &answer) {
        return Err(refused);
    }
    let asked = answer["adapter"].as_str() == Some(FACTORY_LOOP_ADAPTER)
        && answer.get("after") == Some(&json!(after));
    match (status, answer["outcome"].as_str()) {
        (StatusCode::OK, Some("listed")) if asked => serde_json::from_value(answer).ok(),
        (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")) => {
            return Err(LaunchRefusal::Unavailable);
        }
        _ => None,
    }
    .ok_or_else(|| {
        LaunchRefusal::Unread(format!(
            "GET {url}: answered {status}, which is not the launch route's list of \
             {FACTORY_LOOP_ADAPTER} launches from the place asked for"
        ))
    })
}

/// The route's refusal of a read, in its own words, if `answer` is one.
fn refusal(url: &str, status: StatusCode, answer: &Value) -> Option<LaunchRefusal> {
    let refused = answer["outcome"].as_str() == Some("refused")
        && (status.is_client_error() || status.is_server_error());
    let why = answer["why"].as_str().unwrap_or("no reason given");
    refused.then(|| {
        LaunchRefusal::Unread(format!(
            "GET {url}: answered {status}, refusing the read: {why}"
        ))
    })
}

/// What the route's answer says about `invocation`. See the module's WHAT IT
/// ANSWERS.
fn judge(
    url: &str,
    status: StatusCode,
    body: &[u8],
    invocation: Uuid,
) -> Result<Option<LaunchRecord>, LaunchRefusal> {
    let unread = |why: String| {
        Err(LaunchRefusal::Unread(format!(
            "GET {url}: answered {status}{why}"
        )))
    };
    let answer: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let field = |name: &str| answer[name].as_str();
    let outcome = field("outcome");
    if let Some(refused) = refusal(url, status, &answer) {
        return Err(refused);
    }
    let about_it = field("invocation") == Some(invocation.to_string().as_str());
    match (status, outcome) {
        (StatusCode::OK, Some("recorded")) if about_it => {
            match serde_json::from_value::<LaunchRecord>(answer["launch"].clone()) {
                Ok(record) if record.binding.invocation == invocation => Ok(Some(record)),
                _ => unread(" with a launch that cannot be read as this invocation's".into()),
            }
        }
        (StatusCode::NOT_FOUND, Some("not-recorded")) if about_it => Ok(None),
        (StatusCode::INTERNAL_SERVER_ERROR, Some("malformed")) if about_it => {
            Err(LaunchRefusal::Malformed)
        }
        (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")) if about_it => {
            Err(LaunchRefusal::Unavailable)
        }
        _ => unread(", which is not the launch route's answer about this invocation".into()),
    }
}

#[cfg(test)]
mod tests;
