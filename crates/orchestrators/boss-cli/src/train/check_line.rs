//! The check line: the conductor answers a seat's request for a check
//! (item 7bfa8db1 point 1a; design a58f8eab Q1, emp-david 2026-12-17,
//! option A). A seat in its own pod holds no cluster key, so it files a
//! request on its run; this reads it, and creates the one Job that answers
//! it with the power the conductor already has.
//!
//! WHAT IS DECIDED IS DECIDED ELSEWHERE. [`boss_jobs::check_request`] says
//! what a seat may ask and what each request gets. The Job is `boss
//! check`'s own, rendered by it from the manifest and scripts this binary
//! was built with ([`crate::check`]), which is main's. This file reads what
//! those two need, does what they say, and writes the answer down.
//!
//! THE TRAINS OWE IT NOTHING. It runs on a thread of its own in the
//! resident cadence process ([`start_check_line`]), and no verb calls it. It
//! takes no lock a verb takes. Each pass is under [`PASS_LIMIT`]: one that
//! fails, hangs or panics is a line in the journal and another pass later.
//! One run's request that cannot be read is said, and the next is answered.
//!
//! WITH NO REQUEST ON RECORD a pass is one read of the jobs API, picked
//! down to the three keys and cut at [`RUNS_READ`] rows. No cluster, forge or
//! git is asked until a run carries a request that is owed something.
//!
//! A PASS CUT ANYWHERE IS SAFE. A create is put on record before it is
//! sent ([`check_request::attempt`]), and one that is on record is never
//! sent again, by this process or the next (review d196f135 F1). The Job's
//! name is the request's, so what came of a create nobody answered for is
//! found by that name, and is said to be unknown when no Job is there once
//! it has had time to appear. Each answer is one conditional command the
//! server takes once.
//!
//! A RESULT IS COLLECTED, NOT WAITED FOR. An ended Job's result is read
//! after every request has had its answer, each read under
//! [`COLLECT_LIMIT`], and one that could not be read is left for the next
//! pass. The lane checks the branch's tip as it stands when the Job starts,
//! so a result for any other head than the one asked for is written as
//! nothing judged, naming both. So is one of another check than the one
//! asked for. The result is the listed Job's own: that
//! Job's UID and the request's run and branch are checked again on every
//! read made by its name, and its log is read off a pod that UID owns
//! (review aed2a70c F1). Anything else judges nothing. It is written under
//! a key of its own ([`check_request::RESULT_KEY`]), so however late it
//! lands it replaces no check the run made itself (review b675eeba F4).
//!
//! WHAT IS OWED IS READ OFF THE SERVER'S RECEIPTS (reviews 3a36bbc6 and
//! aed2a70c). The run's copy of an answer can be taken off it or written
//! over, so a request is collected when the receipt of its answer says its
//! Job was created, and is done when the receipt says it was refused or its
//! end was written. That is one or two small reads a pass for each open run
//! that carries a request, and nothing of the cluster. A create
//! the cluster refused outright made nothing, and is that refusal, written
//! once: it is held in this process until it is written ([`Refusals`]),
//! because the cluster is not asked for it twice. Any other failed create
//! is looked for by name.
//!
//! THE HOST IS READ BEFORE THE CREATE AND AGAIN BEFORE ITS ANSWER (review
//! 6921fe8e F3; what is read, and why twice, is [`check_host`]'s). A host
//! not ready before is a wait: nothing is on record or sent. After, the
//! answer that a Job stands is given only for one that is this request's,
//! on the host the lane has, with that host read while it stood ([`keep`]),
//! whether this pass made it, met it or found it. Any other of the
//! request's own is withdrawn, and the request ends there: its result says
//! that nothing was judged and why, never that it was refused, and the seat
//! asks again. A Job that is not the request's is never deleted. One that
//! was answered for is left to its end wherever the row goes next.
//!
//! A RUN THAT IS NOT ON THE PAGE IS NOT GONE (review f43e056c F2). One read
//! takes [`RUNS_READ`] runs, a denied one answers an empty list, and a row
//! can fail to read. So the page says what to work on and never what is
//! over: a held refusal is settled off its own run, read by its id
//! ([`settle`]).

use std::collections::{BTreeMap, BTreeSet};

use boss_core::job::{Job, JobId, JobStatus, Step};
use boss_jobs::check_request::{
    self, ANSWER_KEY, ATTEMPT_KEY, Asked, CheckOutcome, KEY, Request, SeenJob, Source, Verdict,
    WAIT_KEY,
};
use boss_jobs::conditional_metadata::{Command as Conditional, Receipt};
use futures::FutureExt;

use super::*;
use crate::git_auth::{self, ForgeAuth};
use crate::{check, check_host};

/// How often requests are read for.
const EVERY: Duration = Duration::from_secs(30);

/// How long one pass may take. Past it the pass is ended; whatever it had
/// done is found by the next.
const PASS_LIMIT: Duration = Duration::from_secs(240);

/// How long one ended Job's result may take to read.
const COLLECT_LIMIT: Duration = Duration::from_secs(25);

/// How long one git command over the clone may take.
const GIT_LIMIT: Duration = Duration::from_secs(60);

/// The most runs one read takes: twice the builders the hosts have room
/// for. More than this is said, and the rest are read as these close.
const RUNS_READ: usize = 20;

/// The most refusals held unwritten at once ([`Refusals`]). At it no other
/// create is sent, so none is ever dropped to make room.
const REFUSALS_HELD: usize = RUNS_READ;

/// The most of a failed git's own words that is kept, off their end, where
/// it says why. Short enough that a wait, cut at 600, holds all of it.
const GIT_SAID: usize = 300;

/// The longest reason written with a result that was not judged.
const WHY_MAX: usize = 600;

/// What answering a request needs, as a port so the pass is tested against
/// the real jobs router and a stand-in kubectl.
#[async_trait]
trait Doors: Send + Sync {
    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>>;
    /// The branch at the forge; `None` when the forge says it has none.
    async fn source(&self, branch: &str) -> Result<Option<Source>>;
    /// The lane's host as it stands now, read whole: `Err` is a host not
    /// shown to have a check's room ([`check_host::settled`]).
    async fn host(&self, lane: &check::Lane) -> Result<check_host::Settled>;
    fn cluster(&self) -> &Kubectl;
}

/// The conductor with a kubectl of its own.
struct Resident {
    conductor: Conductor,
    kubectl: Kubectl,
}

#[async_trait]
impl Doors for Resident {
    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>> {
        self.conductor.api(method, path, body).await
    }

    async fn source(&self, branch: &str) -> Result<Option<Source>> {
        let Some(head) = self.conductor.forge_head(branch).await? else {
            return Ok(None);
        };
        let main = self
            .conductor
            .forge_head("main")
            .await?
            .context("the forge names no main")?;
        let auth = git_auth::forge_auth();
        let clone = &self.conductor.cfg.clone;
        read_source(clone, "fork", auth.as_ref(), &main, branch, &head)
            .await
            .map(Some)
    }

    async fn host(&self, lane: &check::Lane) -> Result<check_host::Settled> {
        check_host::settled(&self.conductor.http, &self.kubectl, lane).await
    }

    fn cluster(&self) -> &Kubectl {
        &self.kubectl
    }
}

/// One bounded git command over the conductor's clone, NUL-separated words
/// out. Every verb works in that clone, so this writes objects and nothing
/// else: no ref, no FETCH_HEAD, no housekeeping.
///
/// It carries `auth` as every git of the conductor's does ([`git_auth`]),
/// for the forge's URL alone and following no redirect. A failure is written
/// on a run, so it is short and the credential is taken out of it.
async fn git(clone: &str, auth: Option<&ForgeAuth>, args: &[&str]) -> Result<Vec<String>> {
    let mut command = git_auth::command_with(auth);
    command
        .args(["--no-replace-objects", "-C", clone])
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    let mut command = command.into_async()?;
    command.kill_on_drop(true);
    let what = args.first().copied().unwrap_or_default();
    let out = tokio::time::timeout(GIT_LIMIT, command.output())
        .await
        .map_err(|_| anyhow!("git {what} did not end in {}s", GIT_LIMIT.as_secs()))??;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = auth.map_or(said.to_string(), |auth| auth.taken_out_of(&said));
        let said = said.trim();
        let cut = said.chars().count().saturating_sub(GIT_SAID);
        bail!("git {what}: {}", said.chars().skip(cut).collect::<String>());
    }
    Ok(String::from_utf8(out.stdout)
        .with_context(|| format!("git {what} answered what is not text"))?
        .split(['\0', '\n'])
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect())
}

/// `branch` at `head`, against where it left `main`, both shas as the forge
/// named them a moment ago. A branch that moved since is an error here and
/// is read again. Only the fetch asks the forge, so only it is given `auth`.
/// git says the same of a credential that is missing and of one the forge
/// did not take, so the error says which it was.
async fn read_source(
    clone: &str,
    remote: &str,
    auth: Option<&ForgeAuth>,
    main: &str,
    branch: &str,
    head: &str,
) -> Result<Source> {
    let wanted = [
        "refs/heads/main".to_string(),
        format!("refs/heads/{branch}"),
    ];
    let mut fetch = vec![
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--refmap=",
        remote,
    ];
    fetch.extend(wanted.iter().map(String::as_str));
    git(clone, auth, &fetch).await.context(match auth {
        Some(_) => "asked with the forge credential",
        None => "asked with no forge credential, for none is configured",
    })?;
    let base = git(clone, None, &["merge-base", main, head]).await?;
    let [base] = base.as_slice() else {
        bail!("{branch} and main have {} merge bases", base.len());
    };
    let names = ["diff", "--name-only", "--no-renames", "-z", base, head];
    let tree = ["ls-tree", "-r", "-z", "--name-only", head, "--", "crates"];
    Ok(Source {
        head: head.to_string(),
        changed: git(clone, None, &names).await?,
        manifests: git(clone, None, &tree)
            .await?
            .into_iter()
            .filter(|path| path.ends_with("/Cargo.toml"))
            .collect(),
    })
}

/// The one read every pass makes. Its steps are whole, because a slim one
/// is no [`Step`]; the metadata, which holds a run's brief, is not.
fn asking() -> String {
    format!(
        "/api/jobs?kind={}&status=open&metadata_has={KEY}&pick={KEY},{ANSWER_KEY},{ATTEMPT_KEY},{WAIT_KEY}&full=true&limit={RUNS_READ}",
        boss_jobs::agent_budget::RUN_KIND
    )
}

/// One listed run and its steps. The list answers the keys asked for under
/// `picked`, in place of the metadata they came from.
fn run_of(row: &Value) -> Result<(Job, Vec<Step>)> {
    let mut row = row.clone();
    let steps = row
        .get("steps")
        .cloned()
        .context("it was listed without steps")?;
    let fields = row.as_object_mut().context("it is not an object")?;
    if let Some(picked) = fields.remove("picked") {
        fields.insert("metadata".into(), picked);
    }
    Ok((serde_json::from_value(row)?, serde_json::from_value(steps)?))
}

/// Whether a run carries a request. What it is owed is [`standing`]'s to
/// say: a final answer shown on the run is not the server's word for it.
fn asks(run: &Job) -> bool {
    run.metadata
        .get(KEY)
        .is_some_and(|stored| !stored.is_null())
}

/// PURE: one check Job as `kubectl get -o json` shows it.
fn seen_job(job: &Value) -> Option<SeenJob> {
    let noted = |key| check::annotation(job, key).unwrap_or_default().to_string();
    Some(SeenJob {
        name: job.pointer("/metadata/name")?.as_str()?.to_string(),
        uid: job
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        live: crate::gate::job_live(job),
        run: noted(check::RUN_ANNOTATION),
        branch: noted(check::BRANCH_ANNOTATION),
    })
}

/// PURE: every check Job off the list, whole. A list the server cut, or one
/// that names a Job this cannot read, is not read: a Job left out of it
/// would be created again, or its lane taken for free.
fn seen_jobs(list: &Value) -> Result<Vec<SeenJob>, String> {
    if check::cut_short(list) {
        return Err("the list of them was cut short".into());
    }
    list.get("items")
        .and_then(Value::as_array)
        .ok_or("the list of them has no `items`")?
        .iter()
        .map(|job| seen_job(job).ok_or_else(|| "one of them has no name".to_string()))
        .collect()
}

async fn cluster_json(door: &dyn Doors, args: &[&str]) -> Result<Value> {
    let said = check::kubectl_out(door.cluster(), args).await?;
    serde_json::from_str(&said).context("kubectl answered no JSON")
}

/// The server's receipt of the command `id` that `actor` sent on `run`.
/// `None` is the door's 404, on a run the same door has just listed.
async fn receipt(
    door: &dyn Doors,
    run: &Job,
    actor: &str,
    id: uuid::Uuid,
) -> Result<Option<Receipt>> {
    let mut url = reqwest::Url::parse("http://path/")?;
    url.set_path(&format!("/api/jobs/{}/metadata/conditional/{id}", run.id));
    url.query_pairs_mut().append_pair("actor", actor);
    let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    match door.api(Method::GET, &path, None).await {
        Ok(Some(body)) => Ok(Some(serde_json::from_value(body)?)),
        Ok(None) => bail!("the receipt door answered nothing"),
        Err(error) if refusal_status(&error.to_string()) == Some(404) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Refusals the cluster gave, and withdrawals of a Job it made, that are not
/// known to be on the run yet, by the id of the answer each one is. One is
/// let go when it is written or when [`settle`] says so, and for nothing
/// else, and there are never more than [`REFUSALS_HELD`]. A conductor that
/// stops loses them. Its next process finds the create on record with
/// nothing said of what came of it, sends no other, and answers that the
/// outcome is unknown.
type Refusals = BTreeMap<uuid::Uuid, Refusal>;

/// One of them, and the run whose request it answers.
#[derive(Clone)]
struct Refusal {
    run: JobId,
    reply: Reply,
}

/// The answer to one request, and what goes on the run in the same write:
/// the result of a Job that was withdrawn, and nothing for any other.
#[derive(Clone)]
struct Reply {
    answer: check_request::Answer,
    results: Map<String, Value>,
}

impl From<check_request::Answer> for Reply {
    fn from(answer: check_request::Answer) -> Self {
        let results = Map::new();
        Self { answer, results }
    }
}

/// A receipt read, or why it was not.
type Read = Result<Option<Receipt>, String>;

/// Everything read about one unanswered request, the receipts of its answer
/// and of its create handed in as [`standing`] read them. What an earlier
/// read already settles is not read for: a record that is not a request
/// names nobody to look a receipt up by, and a taken lane or a create
/// already sent creates nothing, so the branch is not fetched every pass
/// while its request waits.
async fn read_asked(
    door: &dyn Doors,
    run: Job,
    steps: Vec<Step>,
    (answered, attempted): (Read, Read),
    jobs: &Result<Vec<SeenJob>, String>,
) -> Asked {
    let stored = run.metadata[KEY].clone();
    let told = |error: anyhow::Error| format!("{error:#}");
    let mut asked = Asked {
        run,
        steps,
        receipt: Err("the record is not a request".into()),
        answered,
        attempted,
        source: Err("it was not asked for".into()),
    };
    let (Ok(request), Ok(None)) = (Request::read(&stored), &asked.answered) else {
        return asked;
    };
    asked.receipt = receipt(door, &asked.run, &request.asked_by, request.id)
        .await
        .map_err(told);
    asked.source = match (&asked.receipt, &asked.attempted, jobs) {
        (Ok(Some(_)), Ok(None), Ok(jobs)) => match jobs.iter().find(|job| job.live) {
            Some(job) => Err(format!("{} for {} has the lane", job.name, job.branch)),
            None => door.source(&request.branch).await.map_err(told),
        },
        _ => asked.source,
    };
    asked
}

async fn send(
    door: &dyn Doors,
    run: &Job,
    command: Result<Conditional, String>,
) -> Result<Option<Value>> {
    let command = command.map_err(anyhow::Error::msg)?;
    let path = format!("/api/jobs/{}/metadata/conditional", run.id);
    door.api(Method::POST, &path, Some(serde_json::to_value(command)?))
        .await
}

/// Write `reply` on `run`, and say what it was.
async fn give(door: &dyn Doors, run: &Job, reply: &Reply) -> Result<String> {
    let command = check_request::write(&reply.answer, &run.metadata).map(|mut command| {
        command.patch.extend(reply.results.clone());
        command
    });
    send(door, run, command).await?;
    Ok(match &reply.answer.outcome {
        CheckOutcome::Refused { why } => format!("refused: {why}"),
        CheckOutcome::Overtaken { why } => format!("overtaken: {why}"),
        CheckOutcome::Unknown { why, .. } => format!("has no known outcome: {why}"),
        CheckOutcome::Created { job } => format!("has Job {job}"),
        CheckOutcome::Ended { job } => format!(
            "has no result of Job {job}: {}",
            reply.results[check_request::RESULT_KEY]["reason"]
        ),
    })
}

async fn record_wait(door: &dyn Doors, run: &Job, now: DateTime<Utc>, why: &str) -> Result<()> {
    if let Some(command) = check_request::record_wait(&run.metadata, now, why) {
        send(door, run, Ok(command)).await?;
    }
    Ok(())
}

/// Put the create of `job` on the server's record, once for its request and
/// for whichever pass sends it. Any error is a create that may not be sent:
/// the record did not land, is another's, or landed and was not heard of.
async fn put_on_record(door: &dyn Doors, run: &Job, job: &str) -> Result<()> {
    let command = check_request::attempt(job, uuid::Uuid::new_v4(), &run.metadata)
        .map_err(anyhow::Error::msg)?;
    let landed = send(door, run, Ok(command.clone()))
        .await
        .with_context(|| format!("the create of Job {job} was not sent: it is not on record"))?;
    let landed: Receipt = serde_json::from_value(landed.unwrap_or_default())
        .with_context(|| format!("the create of Job {job} was not sent: its record is unread"))?;
    if landed.job_id != run.id || landed.command != command {
        bail!("the create of Job {job} was not sent: the one on record is another's");
    }
    Ok(())
}

/// The lane as the active `checks` row states it now.
async fn lane(door: &dyn Doors) -> Result<check::Lane> {
    let path = format!("/api/stations/{}/versions", check::STATION);
    let versions = door
        .api(Method::GET, &path, None)
        .await?
        .with_context(|| format!("GET {path} answered no body"))?;
    check::lane_from(&versions)
}

/// The result of a `job` that judged nothing, as `boss check` leaves one.
fn not_judged(job: &str, request: &Request, cause: &str, why: &str) -> Value {
    json!({"job": job, "check": request.check, "head": request.head, "status": "not-judged",
           "exit": check::NOT_JUDGED_EXIT, "cause": cause,
           "reason": why.chars().take(WHY_MAX).collect::<String>()})
}

/// `run`'s request has a Job standing and no answer: answer that it stands,
/// if `lane`'s host, read again now, still has its room. If not, the check
/// is the one that yields ([`check_host`]): it is withdrawn under its own
/// uid, and that is the request's end, held until it is written. `there` is
/// the Job as it was read, and `None` for one this pass made, which was
/// rendered for this very lane. `Err` answers nothing, and the next pass
/// finds the Job and comes back here.
async fn keep(
    door: &dyn Doors,
    run: &Job,
    request: &Request,
    lane: &check::Lane,
    there: Option<&Value>,
    refusals: &mut Refusals,
) -> Result<Reply> {
    let job = request.job_name();
    let stored = &run.metadata[KEY];
    let created = || check_request::answer(stored, CheckOutcome::Created { job: job.clone() });
    // An ended Job has no room to lose, and its result is its own.
    if there.is_some_and(|there| !crate::gate::job_live(there)) {
        return Ok(created().into());
    }
    if there.is_some_and(|there| there.pointer("/metadata/deletionTimestamp").is_some()) {
        bail!("Job {job} is being deleted, and what came of it was not recorded");
    }
    let why = if there.is_some_and(|there| !check_host::pinned_to(there, &lane.node)) {
        format!("it is not on {}, the host the lane has now", lane.node)
    } else {
        match door.host(lane).await {
            Ok(_) => return Ok(created().into()),
            Err(why) => format!("{why:#}"),
        }
    };
    let uid = |job: &Value| job.pointer("/metadata/uid").cloned();
    let own = |stands: &Value| {
        let seen = seen_job(stands).context("it has no name")?;
        if seen.run != request.run.to_string()
            || seen.branch != request.branch
            || there.is_some_and(|there| uid(there) != uid(stands))
        {
            bail!("the Job read back by that name is another");
        }
        if !crate::gate::job_live(stands) {
            bail!("it ended meanwhile, and its result is to be collected");
        }
        Ok(())
    };
    let uid = check_host::withdraw(door.cluster(), &job, own)
        .await
        .map_err(|error| {
            anyhow!(
                "Job {job} may still stand, and its room is not shown to be there ({why}); \
                 withdrawing it failed: {error:#}"
            )
        })?;
    let why = format!(
        "the Job (uid {uid}) was withdrawn and no result of it was read; ask again if the check \
         is still wanted. Its host was read again once it stood: {why}"
    );
    let result = not_judged(&job, request, "WITHDRAWN", &why);
    let reply = Reply {
        answer: check_request::answer(stored, CheckOutcome::Ended { job }),
        results: Map::from_iter([(check_request::RESULT_KEY.to_string(), result)]),
    };
    let held = Refusal {
        run: run.id,
        reply: reply.clone(),
    };
    refusals.insert(check_request::answer_id(stored), held);
    Ok(reply)
}

/// Read the prerequisites before recording that a create may be sent.
async fn prepare_create(
    door: &dyn Doors,
    job: &str,
    request: &Request,
    crates: &[String],
) -> Result<(check::Lane, String, check_host::Settled)> {
    let lane = lane(door).await?;
    let run = request.run.to_string();
    let ask = check::Ask {
        branch: &request.branch,
        check: request.check,
        crates,
        run: Some(&run),
    };
    let manifest = check::named(
        &check::render(
            check::TEMPLATE,
            &check::SCRIPTS,
            &ask,
            &lane,
            &check::gate_image()?,
        )?,
        job,
    )?;
    let manifest = match request.check {
        check_request::Check::Tests => manifest,
        check_request::Check::PreFlight => {
            let path = crate::dispatch::EDIT_LEVEL_PATH;
            check::hand_edit_level(&manifest, door.api(Method::GET, path, None).await?.as_ref())?
        }
    };
    let host = door.host(&lane).await?;
    Ok((lane, manifest, host))
}

/// Create the request's Job once, on a receipt of the create intent. A
/// Job already there is checked by the same rule as one on the list.
async fn create(
    door: &dyn Doors,
    asked: &Asked,
    job: &str,
    request: &Request,
    crates: &[String],
    now: DateTime<Utc>,
    refusals: &mut Refusals,
) -> Result<Reply> {
    let (lane, manifest, host) = match prepare_create(door, job, request, crates).await {
        Ok(prepared) => prepared,
        Err(error) => {
            if let Err(write) = record_wait(door, &asked.run, now, &format!("{error:#}")).await {
                return Err(error.context(format!("its wait was not recorded: {write:#}")));
            }
            return Err(error);
        }
    };
    let stored = &asked.run.metadata[KEY];
    put_on_record(door, &asked.run, job).await?;
    match check::create(door.cluster(), &manifest, job, host).await {
        Ok(true) => return keep(door, &asked.run, request, &lane, None, refusals).await,
        Ok(false) => {}
        // The cluster judged it and said no, so nothing was made: that is
        // the request's answer, written once like any other refusal (review
        // 3a36bbc6 F1) and held until it is, for the cluster is not asked
        // again (review d196f135 F1). Any other failure leaves the create
        // unknown, and the next pass looks for the Job by its name.
        Err(error) => {
            let Some(refused) = error.downcast_ref::<check::CreateRefused>() else {
                return Err(error);
            };
            let why = refused.to_string();
            let reply = Reply::from(check_request::answer(stored, CheckOutcome::Refused { why }));
            let held = Refusal {
                run: asked.run.id,
                reply: reply.clone(),
            };
            refusals.insert(check_request::answer_id(stored), held);
            return Ok(reply);
        }
    }
    let there = cluster_json(door, &["get", "job", job, "-o", "json"]).await?;
    let seen = seen_job(&there).context("the Job already there has no name")?;
    let judged = check_request::plan(std::slice::from_ref(asked), &Ok(vec![seen]), now);
    match judged.into_iter().next() {
        Some((_, Verdict::Write(answer))) => match answer.outcome {
            CheckOutcome::Created { .. } => {
                keep(door, &asked.run, request, &lane, Some(&there), refusals).await
            }
            _ => Ok(answer.into()),
        },
        other => bail!("Job {job} is there and is not an answer: {other:?}"),
    }
}

/// `run`'s request has its Job `job` in `list` and no answer: the pass that
/// created it ended before it said so, so its host may not have been read
/// since it stood.
async fn found(
    door: &dyn Doors,
    run: &Job,
    job: &str,
    list: Option<&Value>,
    refusals: &mut Refusals,
) -> Result<Reply> {
    let request = Request::read(&run.metadata[KEY]).map_err(anyhow::Error::msg)?;
    let there = list
        .and_then(|list| list["items"].as_array())
        .and_then(|jobs| jobs.iter().find(|it| it["metadata"]["name"] == job))
        .with_context(|| format!("Job {job} is not in the list it was found in"))?;
    // An ended Job has no room to lose, so no row is asked about it.
    if !crate::gate::job_live(there) {
        let ended = CheckOutcome::Created { job: job.into() };
        return Ok(check_request::answer(&run.metadata[KEY], ended).into());
    }
    let lane = lane(door).await?;
    keep(door, run, &request, &lane, Some(there), refusals).await
}

/// What `seen`, the request's ended Job as it was listed, says about the
/// head that was asked for, as the record `boss check` leaves. `Err` is a
/// read that failed and is tried again.
async fn result_of(door: &dyn Doors, request: &Request, seen: &SeenJob) -> Result<Value> {
    let job = seen.name.as_str();
    let not_judged = |cause: &str, why: String| not_judged(job, request, cause, &why);
    let kubectl = async |args: &[&str]| check::kubectl_out(door.cluster(), args).await;
    let listed = check::Listed {
        uid: &seen.uid,
        run: &request.run.to_string(),
        branch: &request.branch,
    };
    let ended = match check::follow_listed(&kubectl, job, Some(&listed)).await {
        Ok(ended) => ended,
        Err(error) => {
            if let Some(interrupted) = error.downcast_ref::<check::InterruptedCheck>() {
                return Ok(interrupted.receipt.clone());
            }
            if let Some(other) = error.downcast_ref::<check::NotListed>() {
                return Ok(not_judged(other.cause, other.to_string()));
            }
            return Err(error);
        }
    };
    let settled = match check::settle(job, ended.complete, &ended.why, &ended.log) {
        Ok(settled) => settled.receipt,
        Err(error) => return Ok(not_judged("NO RECEIPT", format!("{error:#}"))),
    };
    // A result says which check it is of, and only the one asked for is an
    // answer: a pass of the tests is no pre-flight (item 7bfa8db1).
    if check_request::Check::of(&settled) != Some(request.check) {
        return Ok(not_judged(
            "ANOTHER CHECK",
            format!(
                "the check asked for is {}, and the result names {}",
                request.check.name(),
                match settled.get("check") {
                    Some(named) => named.to_string(),
                    None => "none, which is the tests".into(),
                }
            ),
        ));
    }
    // A refused fetch names no head and judged no branch.
    let ran = settled["head"].as_str().unwrap_or_default();
    if ran != request.head && settled["status"] != "refused" {
        return Ok(not_judged(
            "HEAD MOVED",
            format!(
                "{} was at {ran} when the check started, and the check was asked for {}",
                request.branch, request.head
            ),
        ));
    }
    Ok(settled)
}

/// Collect what `job`, the Job the server's receipt says was created for
/// `run`'s request, said, if it has ended. `Ok(None)` while it has not. A
/// Job missing from a whole list read after the answer that names it has
/// expired, or was deleted, and will say nothing. One by that name that is
/// another run's or branch's is not this request's, and its result is not
/// read as one.
async fn collect(
    door: &dyn Doors,
    run: &Job,
    job: &str,
    jobs: &[SeenJob],
) -> Result<Option<String>> {
    let request = Request::read(&run.metadata[KEY]).map_err(anyhow::Error::msg)?;
    let not_judged = |cause: &str, why: String| not_judged(job, &request, cause, &why);
    let result = match jobs.iter().find(|seen| seen.name == job) {
        Some(seen) if seen.run != request.run.to_string() || seen.branch != request.branch => {
            not_judged(
                "NOT ITS JOB",
                format!(
                    "Job {job} is there and is for run {} and branch {}, not this request",
                    seen.run, seen.branch
                ),
            )
        }
        Some(seen) if seen.live => return Ok(None),
        Some(seen) if seen.uid.is_empty() => not_judged(
            "NOT ITS JOB",
            format!(
                "Job {job} was listed with no uid, so a read of its name is not shown to be it"
            ),
        ),
        Some(seen) => tokio::time::timeout(COLLECT_LIMIT, result_of(door, &request, seen))
            .await
            .map_err(|_| anyhow!("Job {job} was not read in {}s", COLLECT_LIMIT.as_secs()))??,
        None => not_judged(
            "JOB GONE",
            "the Job is gone and its result was never read".into(),
        ),
    };
    let said = format!("Job {job} ended {}", result["status"]);
    let results = Map::from_iter([(check_request::RESULT_KEY.to_string(), result)]);
    send(door, run, check_request::end(&run.metadata, job, results)).await?;
    Ok(Some(said))
}

/// Where one owed request stands on the server's receipts, which outlive
/// whatever the run says (review 3a36bbc6 F2).
enum Standing {
    /// No answer of its own is kept: it is judged, with the receipts read
    /// of its answer and of its create.
    Unanswered(Box<(Read, Read)>),
    /// Its Job was created and its end is not kept: collect this Job.
    Collect(String),
    /// Refused, overtaken, ended or unknown, on the record. Nothing more is owed.
    Done,
    /// Not read, or not understood: said, and read again next pass.
    Unknown(String),
}

async fn standing(door: &dyn Doors, run: &Job) -> Standing {
    let stored = &run.metadata[KEY];
    let conductor = crate::identity::conductor();
    let shown = check_request::given(&run.metadata).map(|answer| answer.outcome);
    let id = check_request::answer_id(stored);
    let answered = receipt(door, run, &conductor, id)
        .await
        .map_err(|error| format!("{error:#}"));
    let kept = match &answered {
        Ok(Some(answered)) => check_request::kept(run, answered, id),
        // The run's copy says it was answered, and its record was not read.
        Err(why) if shown.is_some() => {
            return Standing::Unknown(format!("its answer's receipt was not read: {why}"));
        }
        _ => None,
    };
    let job = match kept.map(|answer| answer.outcome) {
        None => {
            let id = check_request::attempt_id(stored);
            let attempted = receipt(door, run, &conductor, id)
                .await
                .map_err(|error| format!("{error:#}"));
            // A final answer nobody has the record of: it stops the request,
            // as it always has. A kept Created one outranks it (review
            // aed2a70c on the F2 of 3a36bbc6), and so does a create on
            // record, whose Job may be there.
            if matches!(attempted, Ok(None))
                && shown.is_some_and(|shown| !matches!(shown, CheckOutcome::Created { .. }))
            {
                return Standing::Done;
            }
            return Standing::Unanswered(Box::new((answered, attempted)));
        }
        Some(CheckOutcome::Created { job }) => job,
        Some(_) => return Standing::Done,
    };
    let id = check_request::ended_id(stored);
    match receipt(door, run, &conductor, id).await {
        Ok(None) => Standing::Collect(job),
        Ok(Some(ended)) if check_request::kept(run, &ended, id).is_some() => Standing::Done,
        Ok(Some(_)) => Standing::Unknown(
            "the receipt read for its end is of another write, so whether its result was \
             written is unknown"
                .into(),
        ),
        Err(error) => Standing::Unknown(format!(
            "whether its result was written was not read: {error:#}"
        )),
    }
}

/// Write `held`, a refusal or a withdrawal, which is the answer `id`, on its
/// own run.
/// `Ok` is evidence about that very request, after which nothing is owed on
/// it: it was written (`Some`), or its run says it is over, was withdrawn or
/// replaced, or its answer is on the server's record (`None`). Any `Err`
/// says none of those, a 404 included, which is also what a denied read
/// answers.
async fn settle(door: &dyn Doors, id: uuid::Uuid, held: &Refusal) -> Result<Option<String>> {
    let path = format!("/api/jobs/{}", held.run);
    let row = door
        .api(Method::GET, &path, None)
        .await?
        .with_context(|| format!("GET {path} answered no body"))?;
    let (run, _) = run_of(&row)?;
    if run.id != held.run {
        bail!("GET {path} answered run {}", run.id);
    }
    let over = matches!(run.status, JobStatus::Closed | JobStatus::Cancelled);
    let stands = run.metadata.get(KEY).unwrap_or(&Value::Null);
    if over || check_request::answer_id(stands) != id {
        return Ok(None);
    }
    let answered = receipt(door, &run, &crate::identity::conductor(), id).await?;
    if answered.is_some_and(|answered| check_request::kept(&run, &answered, id).is_some()) {
        return Ok(None);
    }
    give(door, &run, &held.reply).await.map(Some)
}

/// PURE: the line for one request this pass tried to answer.
fn told(run: JobId, given: Result<String>) -> String {
    let run = id8(&run.to_string()).to_string();
    match given {
        Ok(what) => format!("run {run} {what}"),
        Err(error) => format!("run {run} has no answer yet: {error:#}"),
    }
}

/// One pass over the open runs that carry a request: what it has to say,
/// nothing when there was nothing to do.
async fn pass(
    door: &dyn Doors,
    now: DateTime<Utc>,
    refusals: &mut Refusals,
) -> Result<Vec<String>> {
    let page = door
        .api(Method::GET, &asking(), None)
        .await?
        .context("the list of requests answered no body")?;
    let rows = page
        .get("data")
        .and_then(Value::as_array)
        .context("the list of requests has no rows")?;
    let mut said = Vec::new();
    let mut owed = Vec::new();
    for row in rows {
        match run_of(row) {
            Ok((run, steps)) if asks(&run) => owed.push((run, steps)),
            Ok(_) => {}
            Err(error) => {
                let id = id8(row.get("id").and_then(Value::as_str).unwrap_or("?"));
                said.push(format!("run {id} cannot be read: {error:#}"));
            }
        }
    }
    if page.get("total").and_then(Value::as_u64) != Some(rows.len() as u64) {
        said.push(format!(
            "{} runs carry a request and {} were read",
            page["total"],
            rows.len()
        ));
    }
    // What each request is owed, off the server's receipts and never off
    // the run's copy of its answer, which anyone may take off it or write
    // over (review 3a36bbc6 F2). One that is done asks nothing of the cluster.
    let mut started = Vec::new();
    let mut waiting = Vec::new();
    // First the refusals held from an earlier pass, whether or not their
    // runs are on this page (review f43e056c F2).
    for (id, held) in refusals.clone() {
        let settled = settle(door, id, &held).await;
        if settled.is_ok() {
            refusals.remove(&id);
        }
        if let Some(given) = settled.transpose() {
            said.push(told(held.run, given));
        }
    }
    for (run, steps) in owed {
        // Its answer is known and could not be written: it is not judged.
        if refusals.contains_key(&check_request::answer_id(&run.metadata[KEY])) {
            continue;
        }
        match standing(door, &run).await {
            Standing::Unanswered(read) => waiting.push((run, steps, *read)),
            Standing::Collect(job) => started.push((run, job)),
            Standing::Done => {}
            Standing::Unknown(why) => {
                let id = id8(&run.id.to_string()).to_string();
                said.push(format!("run {id} has no result yet: {why}"));
            }
        }
    }
    if started.is_empty() && waiting.is_empty() {
        return Ok(said);
    }

    // After the runs and their receipts: an answer that names a Job was
    // written after that Job was made, so a list read now holds it or it
    // is gone.
    let list = cluster_json(door, &["get", "jobs", "-l", check::JOB_APP, "-o", "json"])
        .await
        .map_err(|error| format!("{error:#}"));
    let jobs = list.as_ref().map_err(Clone::clone).and_then(seen_jobs);
    let mut unanswered = Vec::new();
    for (run, steps, read) in waiting {
        unanswered.push(read_asked(door, run, steps, read, &jobs).await);
    }
    let verdicts = check_request::plan(&unanswered, &jobs, now);
    for (asked, (_, verdict)) in unanswered.into_iter().zip(verdicts) {
        let answer = match verdict {
            Verdict::Nothing => continue,
            Verdict::Wait(why) => {
                let run = id8(&asked.run.id.to_string()).to_string();
                if let Err(error) = record_wait(door, &asked.run, now, &why).await {
                    said.push(format!("run {run} has no wait record: {error:#}"));
                }
                said.push(format!("run {run} waits: {why}"));
                continue;
            }
            // Either may end in one more held, a found Job by its withdrawal.
            Verdict::Create { .. }
            | Verdict::Write(check_request::Answer {
                outcome: CheckOutcome::Created { .. },
                ..
            }) if refusals.len() >= REFUSALS_HELD => {
                let run = id8(&asked.run.id.to_string()).to_string();
                let why = format!("{} refusals are not written yet", refusals.len());
                if let Err(error) = record_wait(door, &asked.run, now, &why).await {
                    said.push(format!("run {run} has no wait record: {error:#}"));
                }
                said.push(format!("run {run} waits: {why}"));
                continue;
            }
            Verdict::Write(answer) => match &answer.outcome {
                CheckOutcome::Created { job } => {
                    found(door, &asked.run, job, list.as_ref().ok(), refusals).await
                }
                _ => Ok(answer.into()),
            },
            Verdict::Create {
                job,
                request,
                crates,
            } => create(door, &asked, &job, &request, &crates, now, refusals).await,
        };
        let given = match answer {
            Ok(reply) => give(door, &asked.run, &reply).await,
            Err(error) => Err(error),
        };
        if given.is_ok() {
            refusals.remove(&check_request::answer_id(&asked.run.metadata[KEY]));
        }
        said.push(told(asked.run.id, given));
    }
    for (run, job) in started {
        let collected = match &jobs {
            Ok(jobs) => collect(door, &run, &job, jobs).await,
            Err(why) => Err(anyhow!("the check Jobs were not read: {why}")),
        };
        let id = id8(&run.id.to_string()).to_string();
        match collected {
            Ok(None) => {}
            Ok(Some(what)) => said.push(format!("run {id}: {what}")),
            Err(error) => said.push(format!("run {id} has no result yet: {error:#}")),
        }
    }
    Ok(said)
}

/// One pass, and whatever ends it, a panic or a hang included, is a line to
/// say and never the end of the check line.
async fn contained(door: &dyn Doors, limit: Duration, refusals: &mut Refusals) -> Vec<String> {
    let one = std::panic::AssertUnwindSafe(pass(door, boss_clock_client::wall_now(), refusals));
    match tokio::time::timeout(limit, one.catch_unwind()).await {
        Ok(Ok(Ok(said))) => said,
        Ok(Ok(Err(error))) => vec![format!("no pass ran: {error:#}")],
        Ok(Err(_)) => vec!["a pass ended in a panic".into()],
        Err(_) => vec![format!("a pass was ended after {}s", limit.as_secs())],
    }
}

async fn answer_requests(door: &dyn Doors, say: impl Fn(&str)) {
    let mut before = BTreeSet::new();
    let mut refusals = Refusals::new();
    loop {
        // A request that waits hours says why once, not twice a minute.
        let said = contained(door, PASS_LIMIT, &mut refusals).await;
        let said: BTreeSet<String> = said.into_iter().collect();
        for line in said.difference(&before) {
            say(line);
        }
        before = said;
        tokio::time::sleep(EVERY).await;
    }
}

/// Start the line for the life of this process: a thread with a runtime and
/// a conductor of its own, so it shares no worker, task or connection with
/// the cadence loop and the gate watch, and an exit does not wait for it.
pub(super) fn start_check_line() {
    let line = || -> Result<()> {
        let cfg = Config::from_env(false);
        let forge = make_forge(&cfg)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        // Inside the runtime: the clients built here are its own.
        runtime.block_on(async {
            let door = Resident {
                conductor: Conductor::new(cfg, forge)?,
                kubectl: Kubectl::default(),
            };
            log(format!(
                "check line: answering check requests every {}s",
                EVERY.as_secs()
            ));
            answer_requests(&door, |line| log(format!("check line: {line}"))).await;
            Ok(())
        })
    };
    let started = std::thread::Builder::new()
        .name("check-line".into())
        .spawn(move || {
            if let Err(error) = line() {
                log(format!("check line: NOT started ({error:#})"));
            }
        });
    if let Err(error) = started {
        log(format!("check line: NOT started ({error})"));
    }
}

#[cfg(test)]
mod tests;
