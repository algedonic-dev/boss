//! `boss check <branch> --ask`: the seat's half of a check request (item
//! 7bfa8db1 point 1b; design a58f8eab Q1, option A, emp-david 2026-12-17).
//! The seat writes what it wants checked on its own run, and the conductor,
//! which already may, creates the Job. The rules both halves share are
//! [`boss_jobs::check_request`]'s; the answering half is
//! train/check_line.rs. Nothing here reads or writes the cluster, so a seat
//! needs no key to it.
//!
//! WHO ASKS IS JUDGED BEFORE ANYTHING IS WRITTEN. The conductor answers only
//! the actor working the run ([`check_request::may_ask`]). The same rule is
//! put to the caller here, its login resolved through the agents registry as
//! the server resolves it, so a caller that would be refused is told at once
//! and leaves no request on a run that is not its own. What the server
//! signed is then read off its receipt.
//!
//! ONE REQUEST A RUN, AND ONE ID EACH. While a request is owed its answer a
//! different one is refused, because it would lose the first. The same one
//! is waited for, so a wait that was cut short is taken up by the same
//! command. A write whose answer was not heard is looked for by its id and
//! never sent again. A head that passed or failed is not asked about twice
//! on one run: its result is on record, and is what the command answers.
//!
//! THE ANSWER IS THE SERVER'S RECORD, NOT THE RUN'S COPY OF IT. Whoever may
//! update the run may write any result over the copy. So what became of the
//! request is read off the receipts of the conductor's own writes, as the
//! check line itself does (review 3a36bbc6 F2). A copy with no receipt
//! behind it is no result. A receipt says whom a write was signed as, and no
//! credential of the conductor's own stands behind that yet, so this is a
//! builder's evidence and never a gate's.
//!
//! IT ENDS IN ONE OF THREE WAYS. A pass is the request's own Job, at the
//! head that was asked for, of the check that was asked for, passed with
//! exit 0. A red is the same, failed. A result that names no check is of
//! the tests, which is all an older lane ran, so it is never a pre-flight.
//! Everything else exits 75 with its reason, a wait that ran out included:
//! what the check would have said is then unknown.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use boss_core::job::{Job, JobStatus, Step};
use boss_jobs::check_request::{
    self, Check, CheckOutcome, GOOD_FOR, KEY, RESULT_KEY, Request, SCHEMA,
};
use boss_jobs::conditional_metadata::{Command, Receipt};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;

use crate::check::{NotJudged, not_judged};
use crate::identity::CONDUCTOR;

/// How often and how long this waits, apart so a test can wait less.
#[derive(Clone, Copy)]
struct Pace {
    /// Between two reads of the run: the conductor looks at requests this
    /// often, so a shorter wait would only read the same row again.
    every: Duration,
    /// The longest one call may take. Past it, it was not heard.
    call: Duration,
    /// How long the record may stay unread before the wait is given up. A
    /// converge rolls the jobs API in less.
    unread: Duration,
    /// The longest whole wait.
    longest: Duration,
}

const PACE: Pace = Pace {
    every: Duration::from_secs(30),
    call: Duration::from_secs(60),
    unread: Duration::from_secs(600),
    // A request is refused at [`GOOD_FOR`], and a Job made just before that
    // is ended by its own deadline ([`JOB_DEADLINE`]); then the time its
    // result takes to be collected.
    longest: Duration::from_secs(GOOD_FOR.num_seconds() as u64 + JOB_DEADLINE + 600),
};

/// The template's `activeDeadlineSeconds`; a test holds the two together.
const JOB_DEADLINE: u64 = 7200;

/// What the server's record says became of the request on a run.
#[derive(Debug, Clone, PartialEq)]
enum Said {
    /// Its answer or its result is owed; the Job, once it has one.
    Owed(Option<String>),
    /// What its Job said, as the conductor wrote it.
    Result(Value),
    /// It has no result and will have none, and why.
    Nothing(String),
}

/// What to do about asking for a check on a run.
#[derive(Debug, PartialEq, Eq)]
enum Stand {
    File(Request),
    /// This very check stands on it already: file nothing, and wait for it.
    Follow(Request),
}

/// PURE: how a result ends this verb. A pass and a red are each this
/// request's own Job, of the check and at the head it asked for; anything
/// else is not judged.
fn judged(result: &Value, request: &Request) -> Result<()> {
    let own = result["job"] == request.job_name()
        && result["head"] == request.head
        && Check::of(result) == Some(request.check);
    let check = request.check.name();
    match (result["status"].as_str(), result["exit"].as_i64()) {
        (Some("passed"), Some(0)) if own => Ok(()),
        (Some("failed"), Some(exit)) if own && exit != 0 => bail!(
            "the check ({check}) failed (exit {exit}); the result above names the head it ran, {}",
            request.head
        ),
        _ => Err(not_judged(format!(
            "the result of Job {} is {} (exit {}) for head {} and of {}, and Job {} was asked for \
             the {check} of {}: {}",
            result["job"],
            result["status"],
            result["exit"],
            result["head"],
            match result.get("check") {
                Some(named) => named.to_string(),
                None => "the tests (it names no check)".into(),
            },
            request.job_name(),
            request.head,
            result["reason"]
                .as_str()
                .unwrap_or("the result above says no more")
        ))),
    }
}

/// PURE: what `actor` may do about `check` of `branch` at `head` on `run`,
/// whose own request, if it carries one, the record says `said` of. The
/// tests and the pre-flight of one head are two checks.
fn stand(
    (run, steps): (&Job, &[Step]),
    actor: &str,
    (branch, head, check): (&str, &str, Check),
    said: &Said,
    id: Uuid,
) -> Result<Stand> {
    check_request::may_ask(run, steps, actor).map_err(|why| anyhow!("{why}; nothing was asked"))?;
    let stored = run.metadata.get(KEY).filter(|stored| !stored.is_null());
    if let Some(stored) = stored {
        let standing = Request::read(stored).ok();
        let same = standing
            .clone()
            .filter(|it| (&*it.branch, &*it.head, it.check) == (branch, head, check));
        let over = match (said, &same) {
            (Said::Owed(_), _) => false,
            (Said::Result(result), Some(same)) => {
                judged(result, same).is_err_and(|error| error.is::<NotJudged>())
            }
            (Said::Result(_) | Said::Nothing(_), _) => true,
        };
        match same {
            Some(same) if !over => return Ok(Stand::Follow(same)),
            _ if over => {}
            _ => bail!(
                "run {} already waits for its check ({}) of {} at {}; ask again when that one is \
                 over",
                run.id,
                standing.map_or("unread", |it| it.check.name()),
                stored["branch"],
                stored["head"]
            ),
        }
    }
    Ok(Stand::File(Request {
        schema: SCHEMA,
        id,
        asked_by: actor.into(),
        run: *run.id.inner().as_uuid(),
        branch: branch.into(),
        head: head.into(),
        check,
    }))
}

/// PURE: the registered actor `caller` signs as, off the whole agents
/// registry, which is how the server names the signer of a write.
fn registered(caller: &str, registry: &Value) -> Result<String> {
    let rows = registry["data"]
        .as_array()
        .context("the agents registry answered no rows")?;
    if registry["total"].as_u64() != Some(rows.len() as u64) {
        bail!(
            "the agents registry holds {} agents and {} were read",
            registry["total"],
            rows.len()
        );
    }
    crate::dispatch::resolve_agent(rows, caller)
        .with_context(|| format!("the agents registry names no single row for {caller}"))
}

/// One caller, asking on one run.
struct Seat<'a, A> {
    /// One call to the jobs API as this caller: the status and body it
    /// answered, or why no answer was heard.
    api: &'a A,
    actor: &'a str,
    run: Uuid,
    pace: Pace,
}

impl<A> Seat<'_, A>
where
    A: AsyncFn(Method, String, Option<Value>) -> Result<(StatusCode, Vec<u8>)>,
{
    /// `Ok` is what the server answered, a refusal's text included. `Err` is
    /// no answer: a write may have landed.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value)> {
        let what = format!("{method} {path}");
        let call = (self.api)(method, path.to_string(), body);
        let (status, body) = tokio::time::timeout(self.pace.call, call)
            .await
            .map_err(|_| anyhow!("{what} had no answer in {:?}", self.pace.call))??;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body).trim().to_string();
            return Ok((status, Value::String(text)));
        }
        let body = serde_json::from_slice(&body)
            .with_context(|| format!("{what} -> {status}, with a body that is not JSON"))?;
        Ok((status, body))
    }

    async fn get(&self, path: &str) -> Result<Value> {
        match self.call(Method::GET, path, None).await? {
            (status, body) if status.is_success() => Ok(body),
            (status, why) => bail!("GET {path} -> {status}: {why}"),
        }
    }

    async fn read_run(&self) -> Result<(Job, Vec<Step>)> {
        let row = self.get(&format!("/api/jobs/{}", self.run)).await?;
        let steps = serde_json::from_value(row["steps"].clone())
            .with_context(|| format!("run {} was read without its steps", self.run))?;
        let run: Job = serde_json::from_value(row).context("the run is no packet")?;
        if *run.id.inner().as_uuid() != self.run {
            bail!("run {} was asked for and {} was read", self.run, run.id);
        }
        Ok((run, steps))
    }

    /// The server's receipt of the command `id` that `actor` sent on the
    /// run. `None` is the door's 404, on a run it has just answered.
    async fn receipt(&self, actor: &str, id: Uuid) -> Result<Option<Receipt>> {
        let mut url = reqwest::Url::parse("http://path/")?;
        url.set_path(&format!("/api/jobs/{}/metadata/conditional/{id}", self.run));
        url.query_pairs_mut().append_pair("actor", actor);
        let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
        match self.call(Method::GET, &path, None).await? {
            (StatusCode::NOT_FOUND, _) => Ok(None),
            (status, body) if status.is_success() => Ok(Some(serde_json::from_value(body)?)),
            (status, why) => bail!("GET {path} -> {status}: {why}"),
        }
    }

    /// What became of the request on `run`, off the receipts of the
    /// conductor's writes. The run is read first: an answer and its receipt
    /// land in one write, so a final answer on the run with no receipt read
    /// after it is nobody's on record.
    async fn said(&self, run: &Job) -> Result<Said> {
        let Some(stored) = run.metadata.get(KEY).filter(|stored| !stored.is_null()) else {
            return Ok(Said::Nothing("the run carries no request".into()));
        };
        for id in [
            check_request::ended_id(stored),
            check_request::answer_id(stored),
        ] {
            let Some(receipt) = self.receipt(CONDUCTOR, id).await? else {
                continue;
            };
            let kept = check_request::kept(run, &receipt, id)
                .context("the receipt read for this request's answer is of another write")?;
            return Ok(match kept.outcome {
                CheckOutcome::Created { job } => Said::Owed(Some(job)),
                CheckOutcome::Refused { why } => Said::Nothing(format!("refused: {why}")),
                CheckOutcome::Overtaken { why } => Said::Nothing(format!("overtaken: {why}")),
                CheckOutcome::Unknown { why, .. } => Said::Nothing(why),
                CheckOutcome::Ended { job } => match receipt.command.patch.get(RESULT_KEY) {
                    Some(result) if !result.is_null() => Said::Result(result.clone()),
                    _ => Said::Nothing(format!("Job {job} ended and no result is on its record")),
                },
            });
        }
        Ok(match check_request::given(&run.metadata) {
            None => Said::Owed(None),
            Some(shown) => match shown.outcome {
                CheckOutcome::Created { .. } => Said::Owed(None),
                _ => Said::Nothing(
                    "the run shows an answer to this request that the server has no record of, so \
                     it is not the conductor's"
                        .into(),
                ),
            },
        })
    }

    /// Is `receipt` the server's, of exactly this command from this seat?
    fn filed(&self, command: &Command, receipt: &Receipt) -> Result<()> {
        if receipt.actor != self.actor {
            bail!(
                "the server signed the request as {}, and {} asked, so it will be refused",
                receipt.actor,
                self.actor
            );
        }
        if receipt.command != *command || *receipt.job_id.inner().as_uuid() != self.run {
            bail!("the server's receipt is of another write, so this check was not asked for");
        }
        Ok(())
    }

    /// File `request` on `run`, once. A refusal wrote nothing. An answer
    /// that was not heard is looked for by the request's id, for as long as
    /// the record may be unread, and the write is not sent again.
    async fn file(&self, request: &Request, run: &Job) -> Result<()> {
        let command = check_request::file(request, &run.metadata).map_err(anyhow::Error::msg)?;
        let path = format!("/api/jobs/{}/metadata/conditional", self.run);
        let sent = self
            .call(Method::POST, &path, Some(serde_json::to_value(&command)?))
            .await;
        let unheard = match sent {
            Ok((status, body)) if status.is_success() => match serde_json::from_value(body) {
                Ok(receipt) => return self.filed(&command, &receipt),
                Err(error) => format!("its receipt was not read: {error}"),
            },
            // The server judged it and wrote nothing. A 408 is no judgement.
            Ok((status, why))
                if status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT =>
            {
                bail!("the request was refused and not filed: {status}: {why}")
            }
            Ok((status, why)) => format!("{status}: {why}"),
            Err(error) => format!("{error:#}"),
        };
        eprintln!(
            "boss check: whether request {} was filed was not heard ({unheard}); looking for it \
             by that id",
            request.id
        );
        let began = Instant::now();
        loop {
            let found = self.receipt(self.actor, request.id).await;
            if let Ok(Some(receipt)) = &found {
                return self.filed(&command, receipt);
            }
            if began.elapsed() >= self.pace.unread {
                let last = match found {
                    Err(error) => format!("{error:#}"),
                    Ok(_) => "the server holds no receipt of it".into(),
                };
                bail!(
                    "whether request {} was filed is unknown ({unheard}; then {last}). It was \
                     sent once. The same command finds it if it is there",
                    request.id
                );
            }
            tokio::time::sleep(self.pace.every).await;
        }
    }

    /// What the record says of `request` now.
    async fn look(&self, request: &Request) -> Result<Said> {
        let (run, _) = self.read_run().await?;
        let standing = run.metadata.get(KEY).map(Request::read);
        if standing != Some(Ok(request.clone())) {
            return Ok(Said::Nothing(
                "another request, or none, stands on the run now, so this one has no answer".into(),
            ));
        }
        Ok(match self.said(&run).await? {
            Said::Owed(_) if run.status != JobStatus::Open => Said::Nothing(format!(
                "run {} is no longer open, and a request is answered only on an open run",
                run.id
            )),
            said => said,
        })
    }

    /// Wait for the result of `request`. An error is why there is none.
    async fn wait(&self, request: &Request) -> Result<Value> {
        let began = Instant::now();
        let mut heard = began;
        let mut standing = false;
        loop {
            match self.look(request).await {
                Ok(Said::Result(result)) => return Ok(result),
                Ok(Said::Nothing(why)) => bail!(why),
                Ok(Said::Owed(job)) => {
                    heard = Instant::now();
                    if let Some(job) = job.filter(|_| !standing) {
                        standing = true;
                        eprintln!("boss check: Job {job} was created; its result is owed");
                    }
                }
                Err(error) if heard.elapsed() < self.pace.unread => {
                    eprintln!("boss check: {error:#}; still waiting");
                }
                Err(error) => bail!(
                    "the run was not read for {:?}, so what the check said is unknown; its \
                     request {} still stands: {error:#}",
                    heard.elapsed(),
                    request.id
                ),
            }
            if began.elapsed() >= self.pace.longest {
                bail!(
                    "no result in {:?}, so what the check would say is unknown; its request {} \
                     still stands",
                    self.pace.longest,
                    request.id
                );
            }
            tokio::time::sleep(self.pace.every).await;
        }
    }

    /// Ask for `check` of `branch` at `head` under `id`, or find it asked for
    /// already, and wait for what came of it.
    async fn ask(
        &self,
        (branch, head, check): (&str, &str, Check),
        id: Uuid,
    ) -> Result<(Request, Value)> {
        let (run, steps) = self.read_run().await?;
        let said = self.said(&run).await?;
        let request = match stand((&run, &steps), self.actor, (branch, head, check), &said, id)? {
            Stand::Follow(request) => {
                eprintln!(
                    "boss check: the {} of {branch} at {head} is asked for already, as request {}",
                    check.name(),
                    request.id
                );
                request
            }
            Stand::File(request) => {
                self.file(&request, &run).await?;
                eprintln!(
                    "boss check: asked for the {} of {branch} at {head} on run {}, as request \
                     {id}; waiting for its result (if this stops first, the same command takes the \
                     wait up)",
                    check.name(),
                    self.run
                );
                request
            }
        };
        let result = self.wait(&request).await?;
        Ok((request, result))
    }
}

/// Everything up to the result. Any error is a check that judged nothing.
async fn asked(branch: &str, check: Check) -> Result<(Request, Value)> {
    let run = crate::check::caller_run(std::env::var("BOSS_AGENT_RUN").ok())?
        .context("a check is asked for on a run: set BOSS_AGENT_RUN to its full id")?
        .parse()?;
    let caller = crate::identity::sign(&Method::POST, &format!("/api/jobs/{run}"))?;
    let seen = crate::receipt::look_up_branch(".", "origin", branch);
    if let Some(why) = seen.said {
        bail!("the head of {branch} was not read: {why}");
    }
    let head = seen
        .head
        .with_context(|| format!("{branch} is not on the forge; push it, then ask"))?;
    let base = crate::sor_client::jobs_base()?;
    let http = crate::sor_client::machine_client()?;
    let api = async |method: Method, path: String, body: Option<Value>| {
        let signature = crate::identity::Signature::As(caller.clone());
        crate::sor_client::api_response_at_signed_with(
            &http,
            &base,
            method,
            &path,
            body,
            signature,
            &[],
        )
        .await
    };
    let seat = Seat {
        api: &api,
        actor: &caller,
        run,
        pace: PACE,
    };
    let actor = registered(&caller, &seat.get("/api/agents").await?)?;
    let seat = Seat {
        actor: &actor,
        ..seat
    };
    seat.ask((branch, &head, check), Uuid::new_v4()).await
}

/// `boss check <branch> --ask`. Exit 1 is a red and nothing else is.
pub(crate) async fn run(branch: &str, check: Check) -> Result<()> {
    let (request, result) = asked(branch, check)
        .await
        .map_err(|error| not_judged(format!("{error:#}")))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    judged(&result, &request)?;
    eprintln!(
        "boss check: the {} passed at {}; that is no gate",
        request.check.name(),
        request.head
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
