//! `boss check <branch> -p <crate>...` — compile and test a pushed
//! branch's crates in the shared check lane: ONE gate-shaped Job on the
//! host the `checks` station row names, returning a receipt (item
//! 0ce148fc, design 71deb9bf decision 1, David 2026-12-11 17:37Z: "Yes,
//! let's use w-4"; car 1 of the item's plan).
//!
//! WHY A VERB. Every builder compiled cold inside a 40Gi dev-build
//! worker of its own: infra/dev/dev-build.py's WORKER_VOLUME_LIMIT (8)
//! caps building robots at 8 of 14 slots, one targeted test pass left
//! ~20G of target (e3ec2d95), and a pre-flight ran ~55 of ~70 min of run
//! 4d5fc254 (51555fc4). The lane runs the compile where the cores are,
//! under the record's own reservation, and says what it found.
//!
//! WHAT IS READ, NOT TYPED (rule 33fbff95). The host and the cores are
//! the active `checks` row's one `host:<node>` allocation, read off the
//! record at every launch ([`lane_from`]). Its host budget also bounds
//! memory and ephemeral storage. The deployed v1 row predates budgets.
//! The gate's image comes from infra/gate-runner/gate-runner.yaml
//! ([`gate_image`]). Both
//! manifests and the Job's two scripts are compiled in, so the published
//! `boss`, built from main, runs MAIN's Job and scripts, never a
//! candidate branch's.
//!
//! THE LANE SEATS ONE CHECK (reviews 0079efe1 and 5857fe89, F1). A
//! check's pod requests the row's WHOLE allocation, so two running at once
//! would hold cores the record never gave the lane. The seat is the pod's
//! place on a node: [`TEMPLATE`]'s required pod anti-affinity lets the
//! scheduler bind one check pod and keeps every other Pending until it has
//! ended. Nothing this verb reads decides it, so no list read at the wrong
//! moment can admit two, and nothing has to be released after a crash. The
//! verb still refuses while it sees a live check ([`lane_free`]), so a
//! builder is told at once. A Job's name is its own for good
//! ([`new_job_name`]): a create whose answer was lost is read back by that
//! name, and is never another check's.
//!
//! THE BRANCH'S CODE AND THE FORGE CREDENTIAL ARE IN TWO CONTAINERS
//! (review 5857fe89 F2, standing policy L4): fetch.sh, main's, fetches and
//! has exited before run.sh compiles the branch without it.
//!
//! THE VERDICT TAKES BOTH SOURCES (review 0079efe1 F2). run.sh's receipt
//! shares its stdout with the candidate's tests, so a test can print a
//! receipt line; the Job's terminal condition is the container's exit
//! status, which it cannot. A pass is both saying so ([`settle`]).
//!
//! A RED NEEDS A DATABASE THAT STAYED UP (review ce643188 F1). The sidecar
//! restarts when it dies, so its death fails the tests and not the pod. A
//! failed check is judged only once its pod's status shows no sidecar
//! killed or restarted ([`database_died`]) and the database's own log
//! names no full volume ([`database_full`]); either, or neither read, is
//! NOT JUDGED.
//!
//! A HOST THE BUILDERS STILL OVERDRAW IS NOT YET THE LANE'S (review
//! 3c9c026b F1). A new row can give the lane cores that running workers
//! took under the row before it, so before each create the verb reads the
//! claim ledger and the worker pods on that host ([`crate::check_host`]).
//! While a check runs, the published worker controller asks the same of that
//! host before it adds a worker, and no check starts until the record shows
//! a controller that does (reviews e6938d44 F3 and 4627c18d F4). The verb
//! reads the host again once its Job stands, and withdraws that Job when the
//! answer changed meanwhile (review 33e54743 F6).
//!
//! WHAT IT WRITES. One Kubernetes Job, created with the dev session's
//! own namespace Role (`kubectl create`, as `boss gate` does), and, when
//! `BOSS_AGENT_RUN` names the caller's run, ONE metadata key on that run
//! ([`RECEIPT_KEY`]), replaced by the next check, so the record never
//! grows with the number of checks. The run is written on the Job, so
//! `boss check --job <name>` records an interrupted check's receipt where
//! its launcher would have. `--render` prints the Job and writes nothing.
//!
//! EVERY KUBECTL IS THE CONDUCTOR'S BOUNDED ONE ([`Kubectl`]): ended by
//! this process when it does not answer, and never by kubectl's own
//! request timeout, a client-config override that makes a kubectl with no
//! kubeconfig ignore the pod's ServiceAccount and dial localhost:8080
//! (backlog 06ae925a; gate ea46dcda went red on it). One ended so is an
//! unknown: never a pass, and never "nothing was created".
//!
//! `--ask` DOES NONE OF THIS (item 7bfa8db1). It files a request on the
//! caller's run, and the conductor creates the Job ([`crate::check_ask`]).
//! With `--pre-flight` it asks for the builder's pre-flight, `infra/gate.sh
//! --lint`, in place of the tests. Only a request may: the lane has one
//! seat, and a pre-flight holds it the longest.
//!
//! CAR 1 IS COLD: the receipt says `seed: "none"`. The warm seed, a claim
//! on the lane's host written only from a main sha, is the next car.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use boss_jobs::check_request::{Check, JOB_PREFIX, valid_branch, valid_crate};
use boss_jobs::stations::StationHostBudget;
use serde_json::{Value, json};

use crate::train::Kubectl;

/// The Job, as `boss check` renders it.
pub(crate) const TEMPLATE: &str = include_str!("../../../../infra/check-lane/check-lane.yaml");
/// What the Job's `fetch` stage runs, the one that holds the forge
/// credential, inlined into [`TEMPLATE`].
const FETCHER: &str = include_str!("../../../../infra/check-lane/fetch.sh");
/// What the Job's `check` container runs, the same.
const RUNNER: &str = include_str!("../../../../infra/check-lane/run.sh");
/// The gate's Job, read for its images: a check runs in the gate's own.
const GATE_TEMPLATE: &str = include_str!("../../../../infra/gate-runner/gate-runner.yaml");
/// The station row whose one host allocation is the lane.
pub(crate) const STATION: &str = "checks";
/// Where the Job runs: the namespace the gate Jobs and the dev session's
/// Role share (infra/cluster/manifests/boss-dev.yaml).
pub(crate) const NAMESPACE: &str = "boss-dev";
/// The line run.sh prints its receipt on.
const RECEIPT_PREFIX: &str = "check-lane: receipt ";
/// The run metadata key the latest receipt is recorded under.
pub(crate) const RECEIPT_KEY: &str = "check_receipt";
/// The label every check Job carries, as [`TEMPLATE`] declares it.
pub(crate) const JOB_APP: &str = "app=check-lane";
/// The Job annotation naming the run its receipt is recorded on.
pub(crate) const RUN_ANNOTATION: &str = "boss.dev/agent-run";
/// The Job annotation naming the branch, whole: its label is ground down
/// to what a label may carry ([`crate::gate::name_hint`]).
pub(crate) const BRANCH_ANNOTATION: &str = "boss.dev/check-branch";
/// How often a launched check's Job is read while it runs.
const POLL: Duration = Duration::from_secs(10);
/// How long the Job may stay unreadable before the wait gives it up: the
/// wait lasts up to the Job's 2 h, and one failed read is not its end
/// (review 0079efe1 F5). A control-plane roll is shorter than this.
const JOB_TOLERANCE: Duration = Duration::from_secs(180);
/// The same for the pod log, read once the Job has ended.
const LOG_TOLERANCE: Duration = Duration::from_secs(60);
/// When a check with no running pod is first said to have none, and how
/// often it is said again.
const IDLE_FIRST: Duration = Duration::from_secs(60);
const IDLE_AGAIN: Duration = Duration::from_secs(300);
/// The most jobs a pre-flight builds with. Its container has 8 GiB under the
/// `checks` row (version 5) and four cores. Clippy four wide held compilers
/// of about 3.3, 2.6 and 2.1 GiB at once, which is all of it (run 31908d27,
/// read off builders' own pre-flights). gate.sh narrows the pin build
/// further by itself, to what the container's memory holds.
const PRE_FLIGHT_JOBS: u64 = 2;
/// The longest receipt line taken onto a run. run.sh's is under 1 KiB;
/// the line is candidate-writable, and a run's metadata is bounded.
const RECEIPT_MAX: usize = 8 * 1024;
/// The exit when nothing was judged: the lane is taken, the cluster could
/// not be read, or the check left no receipt. Never a red.
pub(crate) const NOT_JUDGED_EXIT: i32 = 75;

/// Nothing here says the tests passed or failed ([`NOT_JUDGED_EXIT`]).
#[derive(Debug)]
pub(crate) struct NotJudged(String);

impl std::fmt::Display for NotJudged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NOT JUDGED, not a red: {}", self.0)
    }
}

impl std::error::Error for NotJudged {}

pub(crate) fn not_judged(why: String) -> anyhow::Error {
    anyhow::Error::from(NotJudged(why))
}

/// Top-level registration for `boss check` — see `merged::Cmd` for why
/// the variant lives in its verb's module (84f9fbc0).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Compile and test a pushed branch's crates in the shared check lane
    ///
    /// Launches ONE Job on the host the `checks` station row names, with
    /// that row's cores, and waits for its receipt: branch head, base
    /// (the merge-base with main), seed, seconds, test counts and exit
    /// status. With BOSS_AGENT_RUN set the receipt is recorded on that
    /// run as `check_receipt`.
    ///
    /// Exits 0 only when the tests passed, 75 when nothing was judged
    /// (another check holds the lane, the cluster could not be read, or
    /// the check left no receipt), and 1 otherwise. With --ask, exit 1 is
    /// a failed check and nothing else is.
    Check {
        /// The pushed branch to check (the forge's refs/heads/<branch>).
        #[arg(required_unless_present = "job")]
        branch: Option<String>,
        /// A crate to test; repeat for several (`cargo test -p` each).
        #[arg(short = 'p', long = "package", required_unless_present_any = ["job", "ask"])]
        packages: Vec<String>,
        /// Ask the conductor for the check, on the run BOSS_AGENT_RUN names,
        /// and wait for its result. This creates no Job and needs no key to
        /// the cluster. It tests the crates the branch changes. Run again,
        /// it takes the same wait up.
        #[arg(long, requires = "branch", conflicts_with_all = ["packages", "render", "job"])]
        ask: bool,
        /// With --ask, ask for the builder's pre-flight, `infra/gate.sh
        /// --lint`, in place of the tests. It takes any branch, one that
        /// changes no crate too. It is not the car's gate.
        // The conflicts are stated here too: clap drops the `requires` once
        // `ask` is ruled out by a `-p` beside it, and the tests were run.
        #[arg(long, requires = "ask", conflicts_with_all = ["packages", "render", "job"])]
        pre_flight: bool,
        /// Print the Job this check would create, and create nothing.
        #[arg(long)]
        render: bool,
        /// Wait for a check already launched (check-lane-<id>) and record
        /// its receipt on the run it was launched for; launches nothing.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["branch", "packages", "render"])]
        job: Option<String>,
    },
}

/// The one thing an invocation does.
#[derive(Debug, PartialEq, Eq)]
enum Act {
    /// Wait for a Job already launched.
    Attach(String),
    /// Ask the conductor for one ([`crate::check_ask`]). Nothing here is
    /// launched.
    Ask { branch: String, check: Check },
    /// Launch one, or print it.
    Launch {
        branch: String,
        packages: Vec<String>,
        render: bool,
    },
}

/// PURE: which of them `cmd` is.
fn act(cmd: Cmd) -> Result<Act> {
    let Cmd::Check {
        branch,
        packages,
        ask,
        pre_flight,
        render,
        job,
    } = cmd;
    match (job, branch) {
        (Some(job), _) => Ok(Act::Attach(job)),
        (None, Some(branch)) if ask => Ok(Act::Ask {
            branch,
            check: match pre_flight {
                true => Check::PreFlight,
                false => Check::Tests,
            },
        }),
        (None, Some(branch)) => Ok(Act::Launch {
            branch,
            packages,
            render,
        }),
        (None, None) => Err(anyhow!("name the pushed branch to check, or --job <name>")),
    }
}

pub async fn dispatch(cmd: Cmd) -> Result<()> {
    let outcome = match act(cmd)? {
        Act::Attach(job) => attach(&job).await,
        Act::Ask { branch, check } => crate::check_ask::run(&branch, check).await,
        Act::Launch {
            branch,
            packages,
            render,
        } => run(&branch, &packages, render).await,
    };
    if let Err(error) = &outcome
        && error.is::<NotJudged>()
    {
        eprintln!("Error: {error:#}");
        std::process::exit(NOT_JUDGED_EXIT);
    }
    outcome
}

/// The lane as the record states it: the node the Job is required onto
/// and the whole pod's resource reservation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lane {
    /// The `checks` row version it was read off: what
    /// [`crate::check_host`] holds the claim ledger's own row to.
    pub(crate) version: i64,
    pub(crate) node: String,
    pub(crate) millis: u64,
    pub(crate) budget: Option<StationHostBudget>,
}

/// PURE: a CPU quantity as millicores — `5`, `"2.5"`, `250m`, `"4750m"`.
/// `None` for anything else, a negative or a finer fraction than a
/// millicore: a quantity read wrong is refused, never rounded.
pub(crate) fn cpu_millis(raw: &str) -> Option<u64> {
    let raw = raw.trim().trim_matches('"');
    if let Some(m) = raw.strip_suffix('m') {
        return (!m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()))
            .then(|| m.parse().ok())
            .flatten();
    }
    let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || frac.len() > 3
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let frac: u64 = format!("{frac:0<3}").parse().ok()?;
    whole.checked_mul(1000)?.checked_add(frac)
}

/// PURE: the lane out of the `checks` row's ACTIVE version, as `GET
/// /api/stations/checks/versions` answers it. Exactly ONE `host:<node>`
/// allocation with a positive amount, or a refusal naming what the row
/// holds: two hosts would be a choice this verb does not make, and an
/// empty or zero allocation is a lane with no cores, never a default.
/// Where the row reserves more than one host it makes that choice itself,
/// by budgeting one: a host it reserves with no budget seats nothing.
pub(crate) fn lane_from(versions: &Value) -> Result<Lane> {
    let row = crate::gate::active_station_row(versions).ok_or_else(|| {
        anyhow!(
            "the `{STATION}` station has no ACTIVE version on the record, so the lane has no \
             host and no cores (infra/platform/stations/{STATION}.toml publishes it)"
        )
    })?;
    let allocation = row
        .get("allocation")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("the active `{STATION}` row carries no allocation"))?;
    let hosts: Vec<(&String, &Value)> = allocation
        .iter()
        .filter(|(pool, _)| pool.starts_with("host:"))
        .collect();
    let budgets = row.get("host_budgets").and_then(Value::as_object);
    // A row may still RESERVE a host its lane has left (checks v3 keeps
    // w-2's 3, and v5 does again): the lane is the host it budgets.
    let budgeted: Vec<_> = hosts
        .iter()
        .filter(|(pool, _)| budgets.is_some_and(|b| b.contains_key(pool.as_str())))
        .copied()
        .collect();
    let named = if hosts.len() > 1 && !budgeted.is_empty() {
        &budgeted
    } else {
        &hosts
    };
    let [(pool, amount)] = named.as_slice() else {
        bail!(
            "the active `{STATION}` row allocates {} host pool(s) ({}) and does not budget exactly \
             one of them; the lane is exactly one",
            hosts.len(),
            hosts
                .iter()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let amount_text = match amount {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => bail!("`{STATION}`'s {pool} allocation is {other}, not a quantity"),
    };
    let millis = cpu_millis(&amount_text).ok_or_else(|| {
        anyhow!("`{STATION}`'s {pool} allocation {amount_text:?} is not a CPU quantity")
    })?;
    if millis == 0 {
        bail!("`{STATION}`'s {pool} allocation is 0: the lane has no cores");
    }
    let node = pool.trim_start_matches("host:").to_string();
    if !dns_label(&node) {
        bail!("`{STATION}`'s pool {pool} does not name a node");
    }
    let version = row
        .get("version")
        .and_then(Value::as_i64)
        .filter(|version| *version > 0)
        .with_context(|| format!("the active `{STATION}` row for {pool} has no valid version"))?;
    let budget_error = || {
        format!(
            "the active `{STATION}` v{version} row requires one complete host budget for {pool}"
        )
    };
    let budget = match row.get("host_budgets") {
        // Roll out this reader before publishing the first budgeted checks row.
        None if version == 1 => None,
        Some(Value::Object(budgets)) if budgets.len() == 1 => Some(
            serde_json::from_value(
                budgets
                    .get(pool.as_str())
                    .with_context(budget_error)?
                    .clone(),
            )
            .with_context(budget_error)?,
        ),
        _ => bail!("{}", budget_error()),
    };
    Ok(Lane {
        version,
        node,
        millis,
        budget,
    })
}

fn dns_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// PURE: the image of the container `name` in a manifest, the first
/// `image:` after its `- name: <name>` line. Refused unless it is pinned
/// by digest, so "the gate's image" can only mean one image.
pub(crate) fn container_image(manifest: &str, name: &str) -> Result<String> {
    let start = format!("- name: {name}");
    let image = manifest
        .lines()
        .skip_while(|l| l.trim() != start)
        .skip(1)
        .find_map(|l| l.trim().strip_prefix("image: "))
        .map(str::trim)
        .ok_or_else(|| anyhow!("the gate manifest has no image for its `{name}` container"))?;
    if !image.contains("@sha256:") && name == "gate" {
        bail!("the gate manifest's `{name}` image {image} is not pinned by digest");
    }
    Ok(image.to_string())
}

/// The gate's images, `(gate, database sidecar)`.
pub(crate) fn gate_image() -> Result<(String, String)> {
    Ok((
        container_image(GATE_TEMPLATE, "gate")?,
        container_image(GATE_TEMPLATE, "postgres")?,
    ))
}

/// PURE: the sum of every LITERAL `requests: {cpu: <q>` in a manifest:
/// the requests the template types itself (the database sidecar's), so
/// the check container takes the row's amount less them and the POD
/// requests what the row reserves. A placeholder request is skipped.
pub(crate) fn literal_cpu_requests(manifest: &str) -> Result<u64> {
    let mut sum = 0u64;
    for line in manifest
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
    {
        let Some((_, rest)) = line.split_once("requests: {cpu: ") else {
            continue;
        };
        let q = rest.split([',', '}']).next().unwrap_or_default().trim();
        if q.trim_matches('"').starts_with('$') {
            continue;
        }
        sum += cpu_millis(q).ok_or_else(|| anyhow!("unreadable CPU request {q:?}"))?;
    }
    Ok(sum)
}

/// Every `$CHECK_*` token in `text`, whole: `$CHECK_IMAGE` is never read
/// as a prefix of a longer name (gate.rs's `gate_tokens`, for the same
/// reason).
fn tokens(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(pos) = text[i..].find("$CHECK_") {
        let start = i + pos;
        let mut end = start + 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        out.push((start, end));
        i = end;
    }
    out
}

/// The Job's two scripts: the trusted stage's and the branch's.
pub(crate) struct Scripts<'a> {
    pub(crate) fetch: &'a str,
    pub(crate) check: &'a str,
}

pub(crate) const SCRIPTS: Scripts<'static> = Scripts {
    fetch: FETCHER,
    check: RUNNER,
};

/// What a check is asked to do.
#[derive(Debug, Clone)]
pub(crate) struct Ask<'a> {
    pub(crate) branch: &'a str,
    pub(crate) check: Check,
    /// The crates to test; none for a pre-flight, which reads its own scope.
    pub(crate) crates: &'a [String],
    /// The run the receipt is recorded on ([`caller_run`]).
    pub(crate) run: Option<&'a str>,
}

/// PURE: the caller's run out of `BOSS_AGENT_RUN`: none when unset or
/// blank, and a refusal for anything but a full packet id, BEFORE a Job
/// is created — it is written into the Job and then into a path.
pub(crate) fn caller_run(env: Option<String>) -> Result<Option<String>> {
    let Some(text) = env.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    match uuid::Uuid::try_parse(&text) {
        Ok(id) if id.to_string() == text => Ok(Some(text)),
        _ => bail!("BOSS_AGENT_RUN {text:?} is not a run's full id, so nothing was launched"),
    }
}

/// A name no other check Job has or had, so whatever is read under it is
/// the check this launch asked for, even once expired.
fn new_job_name() -> String {
    format!("{JOB_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

/// PURE: whether `job` is a name [`new_job_name`] makes: it goes into
/// kubectl's argv.
fn is_job_name(job: &str) -> bool {
    job.strip_prefix(JOB_PREFIX).is_some_and(|id| {
        uuid::Uuid::try_parse(id).is_ok_and(|uuid| uuid.simple().to_string() == id)
    })
}

pub(crate) fn annotation<'a>(job: &'a Value, key: &str) -> Option<&'a str> {
    job.pointer("/metadata/annotations")?
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
}

/// PURE: whether the lane is free to ask for, off the list of its Jobs
/// (`kubectl get jobs -l app=check-lane -o json`), or the refusal naming
/// the check in it.
///
/// This is the courtesy, not the guarantee: it tells a builder at once
/// that another check has the lane. Two launchers may both read it free;
/// the pods' anti-affinity ([`TEMPLATE`]) is what seats one of them. Live
/// is the gates' reading ([`crate::gate::job_live`]): no terminal
/// condition, or a pod still running or terminating. A body with no
/// `items` is an unread lane, never a free one.
pub(crate) fn lane_free(listed: &Value) -> Result<()> {
    let jobs = listed
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            not_judged(
                "the check-lane Jobs did not list, so whether the lane is free is unknown; \
                 nothing was created"
                    .into(),
            )
        })?;
    let name = |job: &Value| {
        job.pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or("(unnamed)")
            .to_string()
    };
    let live: Vec<String> = jobs
        .iter()
        .filter(|j| crate::gate::job_live(j))
        .map(|j| {
            format!(
                "{} for {}",
                name(j),
                annotation(j, BRANCH_ANNOTATION).unwrap_or("a branch it does not name")
            )
        })
        .collect();
    if !live.is_empty() {
        return Err(not_judged(format!(
            "the check lane is taken by {}; a check takes the whole `{STATION}` row, so nothing \
             was created. Run this again when that one ends (`boss check --job <name>` watches it)",
            live.join(", ")
        )));
    }
    Ok(())
}

/// PURE: the rendered Job under its own name. The template carries
/// `generateName`, so the tree's readers know it for a template
/// (infra/cluster/undeclared-objects.sh) and `--render` needs no cluster.
pub(crate) fn named(manifest: &str, job: &str) -> Result<String> {
    let unnamed = format!("  generateName: {JOB_PREFIX}\n");
    if manifest.matches(&unnamed).count() != 1 {
        bail!("the check template must carry `generateName: {JOB_PREFIX}` exactly once");
    }
    Ok(manifest.replacen(&unnamed, &format!("  name: {job}\n"), 1))
}

/// PURE: the Job, rendered. Every value is validated before it is placed,
/// every `$CHECK_*` token outside the script must be one this knows (an
/// unknown one is a template this binary cannot fill), and the scripts are
/// inlined LAST, so a `$CHECK_*` a script reads from its environment is
/// never rewritten.
pub(crate) fn render(
    template: &str,
    scripts: &Scripts<'_>,
    ask: &Ask<'_>,
    lane: &Lane,
    images: &(String, String),
) -> Result<String> {
    if !valid_branch(ask.branch) {
        bail!(
            "{:?} is not a branch name this lane carries (ref characters only)",
            ask.branch
        );
    }
    match (ask.check, ask.crates.is_empty()) {
        (Check::Tests, true) => bail!("name at least one crate with -p"),
        (Check::PreFlight, false) => {
            bail!("a pre-flight reads its own scope off the tree, and takes no crate")
        }
        _ => {}
    }
    if let Some(bad) = ask.crates.iter().find(|c| !valid_crate(c)) {
        bail!("{bad:?} is not a crate name");
    }
    let sidecar = literal_cpu_requests(template)?;
    let check = lane
        .millis
        .checked_sub(sidecar)
        .filter(|m| *m > 0)
        .ok_or_else(|| {
            anyhow!(
                "the `{STATION}` row's {}m on {} leaves the check container nothing after the \
             template's own {sidecar}m of requests",
                lane.millis,
                lane.node
            )
        })?;
    let cores = (check / 1000).max(1);
    let jobs = match ask.check {
        Check::Tests => cores,
        Check::PreFlight => cores.min(PRE_FLIGHT_JOBS),
    };
    let value = |token: &str| -> Option<String> {
        Some(match token {
            "$CHECK_NAME_HINT" => crate::gate::name_hint(ask.branch),
            "$CHECK_BRANCH" => ask.branch.to_string(),
            "$CHECK_KIND" => ask.check.name().to_string(),
            "$CHECK_CRATES" => ask.crates.join(" "),
            "$CHECK_RUN" => ask.run.unwrap_or_default().to_string(),
            "$CHECK_NODE" => lane.node.clone(),
            "$CHECK_CPU" => format!("{check}m"),
            "$CHECK_JOBS" => jobs.to_string(),
            "$CHECK_IMAGE" => images.0.clone(),
            "$CHECK_DB_IMAGE" => images.1.clone(),
            "$CHECK_FETCH_SCRIPT" | "$CHECK_SCRIPT" => token.to_string(),
            _ => return None,
        })
    };
    let mut out = String::with_capacity(template.len());
    let mut at = 0;
    for (start, end) in tokens(template) {
        let token = &template[start..end];
        let filled = value(token).ok_or_else(|| {
            anyhow!("the check template names {token}, which this verb does not fill")
        })?;
        out.push_str(&template[at..start]);
        out.push_str(&filled);
        at = end;
    }
    out.push_str(&template[at..]);
    let out = inline(&out, "$CHECK_FETCH_SCRIPT", scripts.fetch)?;
    let out = inline(&out, "$CHECK_SCRIPT", scripts.check)?;
    match &lane.budget {
        Some(budget) => apply_station_budget(&out, budget).with_context(|| {
            format!(
                "applying the active `{STATION}` row's budget for host:{}",
                lane.node
            )
        }),
        None => Ok(out),
    }
}

/// PURE: `manifest` with the instance's edit level, as its door answered it,
/// in the check container's environment. The lint
/// a-car-stays-under-the-edit-level judges it, and has no token in a pod to
/// ask the door with, so a gate's launcher hands it over the same way
/// ([`crate::gate::EDIT_LEVEL_ENV`]). An answer that is not the door's own
/// is refused: without it gate.sh refuses the whole pre-flight.
pub(crate) fn hand_edit_level(manifest: &str, answer: Option<&Value>) -> Result<String> {
    let level = crate::gate::handable_edit_level(answer)
        .context("the instance's edit level, which a pre-flight is judged under, was not read")?;
    let mut job: Value = yaml_serde::from_str(manifest).context("reading the check Job YAML")?;
    job.pointer_mut("/spec/template/spec/containers/0/env")
        .and_then(Value::as_array_mut)
        .context("the check container has no environment")?
        .push(json!({"name": crate::gate::EDIT_LEVEL_ENV, "value": level}));
    yaml_serde::to_string(&job).context("writing the pre-flight's Job YAML")
}

/// The fetch stage runs alone. The restartable Postgres init runs beside
/// check, so their sum is the steady-state pod budget. Its database and
/// shared memory are memory volumes. Reserve disk for its writable layer
/// and logs, and cap the shared work volume at the check container's share.
fn apply_station_budget(manifest: &str, budget: &StationHostBudget) -> Result<String> {
    const POSTGRES_EPHEMERAL_MIB: u32 = 64;

    let mut job: Value = yaml_serde::from_str(manifest).context("reading the check Job YAML")?;
    let pod = job
        .pointer_mut("/spec/template/spec")
        .and_then(Value::as_object_mut)
        .context("the check Job has no Pod spec")?;
    if ["resources", "overhead", "runtimeClassName"]
        .iter()
        .any(|key| pod.contains_key(*key))
    {
        bail!("the check Pod has pod-level resources or overhead outside its container budget");
    }
    let Some([fetch, postgres]) = pod
        .get_mut("initContainers")
        .and_then(Value::as_array_mut)
        .map(Vec::as_mut_slice)
    else {
        bail!("the check Pod requires exactly two init stages for its budget");
    };
    if fetch["name"] != "fetch"
        || fetch.get("restartPolicy").is_some()
        || postgres["name"] != "postgres"
        || postgres["restartPolicy"] != "Always"
    {
        bail!("the check Pod budget requires a finite fetch stage before the Postgres sidecar");
    }
    let memory = budget.memory_mib.get();
    let disk = budget.ephemeral_storage_mib.get();
    let fetch_memory = template_memory_mib(fetch, "limits")?.min(memory);
    let postgres_memory = template_memory_mib(postgres, "requests")?;
    let check_memory = memory
        .checked_sub(postgres_memory)
        .filter(|left| *left > 0)
        .with_context(|| {
            format!(
                "{memory}Mi memory leaves no check budget after {postgres_memory}Mi for Postgres"
            )
        })?;
    let check_disk = disk.checked_sub(POSTGRES_EPHEMERAL_MIB).filter(|left| *left > 0)
        .with_context(|| format!("{disk}Mi ephemeral storage leaves no check budget after {POSTGRES_EPHEMERAL_MIB}Mi for Postgres"))?;
    set_container_budget(fetch, fetch_memory, disk)?;
    set_container_budget(postgres, postgres_memory, POSTGRES_EPHEMERAL_MIB)?;

    let Some([check]) = pod
        .get_mut("containers")
        .and_then(Value::as_array_mut)
        .map(Vec::as_mut_slice)
    else {
        bail!("the check Pod requires exactly one app container for its budget");
    };
    if check["name"] != "check" {
        bail!("the check Pod's app container must be named check");
    }
    set_container_budget(check, check_memory, check_disk)?;
    let work = pod
        .get_mut("volumes")
        .and_then(Value::as_array_mut)
        .and_then(|volumes| volumes.iter_mut().find(|volume| volume["name"] == "work"))
        .and_then(|volume| volume.get_mut("emptyDir"))
        .and_then(Value::as_object_mut)
        .context("the check Pod requires a work emptyDir")?;
    if work.contains_key("medium") {
        bail!("the check Pod's work emptyDir must use disk");
    }
    work.insert("sizeLimit".into(), format!("{check_disk}Mi").into());

    yaml_serde::to_string(&job).context("writing the budgeted check Job YAML")
}

fn template_memory_mib(container: &Value, kind: &str) -> Result<u32> {
    let raw = container["resources"][kind]["memory"]
        .as_str()
        .unwrap_or_default();
    let amount = raw
        .strip_suffix("Gi")
        .and_then(|n| n.parse::<u32>().ok()?.checked_mul(1024))
        .or_else(|| raw.strip_suffix("Mi")?.parse().ok());
    amount.filter(|mib| *mib > 0).with_context(|| {
        format!(
            "the check template's {} container needs a positive {kind} memory in Mi or Gi",
            container["name"]
        )
    })
}

fn set_container_budget(container: &mut Value, memory_mib: u32, storage_mib: u32) -> Result<()> {
    for path in ["/resources/requests", "/resources/limits"] {
        let resources = container
            .pointer_mut(path)
            .and_then(Value::as_object_mut)
            .with_context(|| format!("the check template needs a resource map at {path}"))?;
        resources.insert("memory".into(), format!("{memory_mib}Mi").into());
        resources.insert(
            "ephemeral-storage".into(),
            format!("{storage_mib}Mi").into(),
        );
    }
    Ok(())
}

/// PURE: `script` as a YAML block scalar, at the indent of the one line
/// that is `token` alone.
fn inline(manifest: &str, token: &str, script: &str) -> Result<String> {
    let mut placed = 0;
    let mut out = String::with_capacity(manifest.len() + script.len() * 2);
    for line in manifest.lines() {
        if line.trim() != token {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        placed += 1;
        let indent = &line[..line.len() - line.trim_start().len()];
        for s in script.lines() {
            if !s.is_empty() {
                out.push_str(indent);
                out.push_str(s);
            }
            out.push('\n');
        }
    }
    if placed != 1 {
        bail!(
            "the check template places {token} {placed} times; it must be once, alone on its line"
        );
    }
    Ok(out)
}

/// PURE: the receipt run.sh left — the pod log's ONE `check-lane: receipt`
/// line, as JSON, with the fields every reader relies on. `None` when the
/// log holds no such line (a pod killed, preempted or never started): no
/// receipt is reported as none, never as a red. run.sh prints exactly one,
/// so of two at least one is the candidate's, and neither is believed.
pub(crate) fn parse_receipt(log: &str) -> Result<Option<Value>> {
    let lines: Vec<&str> = log
        .lines()
        .filter_map(|l| l.strip_prefix(RECEIPT_PREFIX))
        .collect();
    let line = match lines.as_slice() {
        [] => return Ok(None),
        [line] => *line,
        more => bail!(
            "the log holds {} receipt lines where run.sh prints one; the code under test printed \
             the others, so none is believed and nothing was recorded",
            more.len()
        ),
    };
    if line.len() > RECEIPT_MAX {
        bail!(
            "the check's receipt line is {} bytes, longer than the {RECEIPT_MAX} a run is given",
            line.len()
        );
    }
    let receipt: Value =
        serde_json::from_str(line.trim()).context("the check's receipt line is not JSON")?;
    for field in ["head", "base", "seed", "seconds", "tests", "exit", "status"] {
        if receipt.get(field).is_none() {
            bail!("the check's receipt carries no `{field}`: {line}");
        }
    }
    if receipt.get("exit").and_then(Value::as_i64).is_none() {
        bail!("the check's receipt `exit` is not an integer: {line}");
    }
    Ok(Some(receipt))
}

/// PURE: the Job's end, out of `kubectl get job -o json`: `true` complete,
/// `false` failed, each with its reason; `None` still running. One reading
/// of a Job's end with the gates' ([`crate::gate::terminal_condition`]).
pub(crate) fn job_ended(job: &Value) -> Option<(bool, String)> {
    let end = crate::gate::terminal_condition(job)?;
    let why = [end.get("reason"), end.get("message")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(": ");
    Some((
        end.get("type").and_then(Value::as_str) == Some("Complete"),
        why,
    ))
}

/// What an ended check says, both of its sources agreeing.
#[derive(Debug, PartialEq)]
pub(crate) struct Settled {
    pub(crate) passed: bool,
    pub(crate) receipt: Value,
}

/// PURE: the verdict of an ended check, taken from BOTH places it is
/// said: the Job's terminal condition, which is the container's exit
/// status and which candidate code cannot print, and the receipt, which
/// shares the candidate's stdout. A pass is a Complete Job whose receipt
/// says exit 0 and `passed`; a red is a Failed one whose receipt says
/// neither. Anything else is refused naming both, and returns no receipt,
/// so it is never recorded (review 0079efe1 F2: a red branch whose test
/// printed a pass read as one).
pub(crate) fn settle(job: &str, complete: bool, why: &str, log: &str) -> Result<Settled> {
    let end = ended(complete, why);
    let look = format!("its pod log, for a day: kubectl -n {NAMESPACE} logs job/{job} -c check");
    let Some(mut receipt) =
        parse_receipt(log).with_context(|| format!("check Job {job} {end}; {look}"))?
    else {
        return Err(not_judged(format!(
            "check Job {job} {end} and left NO receipt: nothing was recorded; {look}"
        )));
    };
    let exit_zero = receipt.get("exit").and_then(Value::as_i64) == Some(0);
    let says_passed = receipt.get("status").and_then(Value::as_str) == Some("passed");
    if exit_zero != complete || says_passed != complete {
        bail!(
            "check Job {job} {end}, but its receipt says exit {} and status {}: the two \
             disagree, so this is no pass and nothing was recorded; {look}",
            receipt["exit"],
            receipt["status"]
        );
    }
    receipt["job"] = json!(job);
    receipt["job_end"] = json!(if complete { "Complete" } else { "Failed" });
    Ok(Settled {
        passed: complete,
        receipt,
    })
}

/// PURE: why an unended check's pods run nothing, in the cluster's words;
/// `None` when the check container is running.
pub(crate) fn idle_because(pods: &Value) -> Option<String> {
    let Some(pod) = pods
        .get("items")
        .and_then(Value::as_array)
        .and_then(|p| p.first())
    else {
        return Some(
            "the cluster has made no pod for it (a missing boss-check PriorityClass refuses \
             every one)"
                .into(),
        );
    };
    let check = pod
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .and_then(|all| all.iter().find(|c| c["name"] == "check"));
    if check.is_some_and(|c| c.pointer("/state/waiting").is_none()) {
        return None;
    }
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let unplaced = pod
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .and_then(|all| {
            all.iter()
                .find(|c| c["type"] == "PodScheduled" && c["status"] == "False")
        });
    Some(match unplaced {
        Some(c) => format!(
            "its pod is not scheduled: {}",
            text(c.get("message")).unwrap_or_else(|| "no reason given".into())
        ),
        None => format!(
            "its pod is placed and its check container has not started ({})",
            text(check.and_then(|c| c.pointer("/state/waiting/reason")))
                .or_else(|| text(pod.pointer("/status/phase")))
                .unwrap_or_else(|| "no phase given".into())
        ),
    })
}

/// One kubectl read, answered or ended: a read that fails is tried again
/// every [`POLL`] until it has failed for `tolerance`, because the check
/// runs on whether or not it is watched. NotFound is an answer.
async fn patiently(
    kubectl: &impl AsyncFn(&[&str]) -> Result<String>,
    args: &[&str],
    tolerance: Duration,
    job: &str,
) -> Result<String> {
    let began = tokio::time::Instant::now();
    loop {
        let said = match kubectl(args).await {
            Ok(answer) => return Ok(answer),
            Err(e) => format!("{e:#}"),
        };
        if said.contains("(NotFound)") {
            return Err(not_judged(format!(
                "check Job {job} is not there to read, so nothing was recorded: {said}"
            )));
        }
        let lost = began.elapsed();
        if lost >= tolerance {
            return Err(not_judged(format!(
                "LOST CONTACT with check Job {job} for {}s, so nothing was recorded; the Job \
                 itself is unaffected. Read it when the cluster answers: boss check --job {job}. \
                 Last error: {said}",
                lost.as_secs()
            )));
        }
        eprintln!("boss check: {said}; Job {job} runs on, still waiting");
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct PodInterruption {
    pod: String,
    pod_uid: Option<String>,
    cause: &'static str,
    reason: String,
    message: Option<String>,
}

/// What an interruption's `message` keeps of the words it quotes.
fn quoted(text: &str) -> String {
    text.chars().take(512).collect()
}

/// PURE: the database sidecar's death under the tests, off a failed pod's
/// status. It is a restartable init container, so a kill leaves its reason
/// in `lastState` and a count, and the pod fails on the tests' connection
/// errors instead: a red on a branch that did nothing (review ce643188
/// F1). Read only on a failed check: a pass that outlived a restart stands.
fn database_died(status: &Value) -> Option<(&'static str, String, String)> {
    let postgres = status["initContainerStatuses"]
        .as_array()?
        .iter()
        .find(|container| container["name"] == "postgres")?;
    let last = postgres.pointer("/lastState/terminated/reason");
    let restarts = postgres["restartCount"].as_u64().unwrap_or(0);
    if last.is_none() && restarts == 0 {
        return None;
    }
    let reason = last.and_then(Value::as_str).unwrap_or("unknown");
    let cause = if reason == "OOMKilled" {
        "OOMKILLED"
    } else {
        "DATABASE RESTARTED"
    };
    Some((
        cause,
        reason.to_owned(),
        format!("the postgres sidecar ended ({reason}) and was restarted {restarts} time(s)"),
    ))
}

/// PURE: the line in which Postgres says one of its memory volumes is
/// full. The kubelet mounts a memory volume at its sizeLimit, so a write
/// past it fails and nothing is ever over the limit to evict: gate
/// ee119546 filled its 6Gi that way and went red (backlog 7423e9d8). Only
/// the server's own `could not …` message counts, never a test's SQL
/// quoted back in an error or a STATEMENT line.
fn database_full(log: &str) -> Option<&str> {
    log.lines().map(str::trim_end).find(|line| {
        line.split_once(":  ").is_some_and(|(head, said)| {
            ["LOG", "ERROR", "FATAL", "PANIC"]
                .iter()
                .any(|severity| head.ends_with(severity))
                && said.starts_with("could not ")
                && (said.ends_with(": No space left on device")
                    || (said.starts_with("could not extend file ")
                        && said.contains(": wrote only ")))
        })
    })
}

/// Name only causes reported by Kubernetes. A missing log, an unknown
/// container exit, and a generic disruption condition name no cause.
fn pod_interruption(pod: &Value) -> Option<PodInterruption> {
    let status = pod.get("status")?;
    if status["phase"] != "Failed" {
        return None;
    }
    let condition = |reason: &str| {
        status["conditions"].as_array()?.iter().find(|entry| {
            entry["type"] == "DisruptionTarget"
                && entry["status"] == "True"
                && entry["reason"] == reason
        })
    };
    let observed = |cause, reason: &str, evidence: &Value| {
        let message = evidence["message"].as_str().map(quoted);
        (cause, reason.to_owned(), message)
    };
    let oom = || {
        ["containerStatuses", "initContainerStatuses"]
            .iter()
            .filter_map(|field| status.get(*field)?.as_array())
            .flatten()
            .filter_map(|container| container.pointer("/state/terminated"))
            .find(|state| state["reason"] == "OOMKilled")
    };
    let (cause, reason, message) = match status["reason"].as_str() {
        Some("Evicted") => observed("EVICTED", "Evicted", status),
        Some("NodeLost") => observed("NODE LOST", "NodeLost", status),
        _ => {
            if let Some(preempted) = condition("PreemptionByScheduler") {
                observed("PREEMPTED", "PreemptionByScheduler", preempted)
            } else if let Some(evicted) = condition("EvictionByEvictionAPI") {
                observed("EVICTED", "EvictionByEvictionAPI", evicted)
            } else if let Some(lost) = condition("DeletionByPodGC") {
                observed("NODE LOST", "DeletionByPodGC", lost)
            } else if let Some(killed) = oom() {
                observed("OOMKILLED", "OOMKilled", killed)
            } else {
                let (cause, reason, message) = database_died(status)?;
                (cause, reason, Some(message))
            }
        }
    };
    Some(PodInterruption {
        pod: pod.pointer("/metadata/name")?.as_str()?.to_owned(),
        pod_uid: pod
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .map(str::to_owned),
        cause,
        reason,
        message,
    })
}

#[derive(Debug)]
pub(crate) struct InterruptedCheck {
    run: Option<String>,
    pub(crate) receipt: Value,
}

impl std::fmt::Display for InterruptedCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} in check Job {} pod {}",
            self.receipt["cause"].as_str().unwrap_or_default(),
            self.receipt["job"].as_str().unwrap_or_default(),
            self.receipt["pod"].as_str().unwrap_or_default()
        )
    }
}

#[derive(Debug)]
pub(crate) struct FinishedCheck {
    pub(crate) complete: bool,
    pub(crate) why: String,
    state: Value,
    pub(crate) log: String,
    interruptions: Vec<PodInterruption>,
}

/// The one Job a result may be read from, as the cluster listed it for a
/// request. Every later read is by its name, which another Job can have by
/// then; its UID is its own (review aed2a70c F1 on car 21a19cfa).
pub(crate) struct Listed<'a> {
    pub(crate) uid: &'a str,
    pub(crate) run: &'a str,
    pub(crate) branch: &'a str,
}

impl Listed<'_> {
    /// Is `state`, read by the name `job`, this Job and for this request?
    fn is_read(&self, job: &str, state: &Value) -> Result<()> {
        let uid = state.pointer("/metadata/uid").and_then(Value::as_str);
        let (run, branch) = (
            annotation(state, RUN_ANNOTATION),
            annotation(state, BRANCH_ANNOTATION),
        );
        if (uid, run, branch) == (Some(self.uid), Some(self.run), Some(self.branch)) {
            return Ok(());
        }
        let said = |read: Option<&str>| read.unwrap_or("none").to_string();
        Err(NotListed {
            cause: "NOT ITS JOB",
            why: format!(
                "Job {job} was listed as uid {} for run {} and branch {}, and read as uid {} for \
                 run {} and branch {}",
                self.uid,
                self.run,
                self.branch,
                said(uid),
                said(run),
                said(branch)
            ),
        }
        .into())
    }
}

/// What was read is not the [`Listed`] Job's to say, so it judges nothing.
/// Typed, so a caller that records an answer can tell it from a read that
/// failed and is tried again.
#[derive(Debug)]
pub(crate) struct NotListed {
    pub(crate) cause: &'static str,
    why: String,
}

impl std::fmt::Display for NotListed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for NotListed {}

/// PURE: did the server say it left something out of this list? What is not
/// in such a list may still be there.
pub(crate) fn cut_short(list: &Value) -> bool {
    let more = |key: &str| match list.pointer(&format!("/metadata/{key}")) {
        None | Some(Value::Null) => false,
        Some(Value::String(at)) => !at.is_empty(),
        Some(left) => left.as_u64() != Some(0),
    };
    more("continue") || more("remainingItemCount")
}

/// Watch a check Job to its end and read the pod that owns its result.
async fn follow(
    kubectl: &impl AsyncFn(&[&str]) -> Result<String>,
    job: &str,
) -> Result<FinishedCheck> {
    follow_listed(kubectl, job, None).await
}

/// [`follow`], and with `listed`, only of that Job: each read of the name is
/// held to it before anything more is asked, and a log is read off a pod it
/// owns or not at all.
pub(crate) async fn follow_listed(
    kubectl: &impl AsyncFn(&[&str]) -> Result<String>,
    job: &str,
    listed: Option<&Listed<'_>>,
) -> Result<FinishedCheck> {
    let began = tokio::time::Instant::now();
    let mut say_at = IDLE_FIRST;
    let (complete, why, state) = loop {
        let raw = patiently(
            kubectl,
            &["get", "job", job, "-o", "json"],
            JOB_TOLERANCE,
            job,
        )
        .await?;
        let state: Value =
            serde_json::from_str(&raw).context("kubectl get job answered no JSON")?;
        if let Some(listed) = listed {
            listed.is_read(job, &state)?;
        }
        if let Some((complete, why)) = job_ended(&state) {
            break (complete, why, state);
        }
        let waited = began.elapsed();
        if waited >= say_at {
            say_at = waited + IDLE_AGAIN;
            let of_job = format!("job-name={job}");
            let pods = kubectl(&["get", "pods", "-l", &of_job, "-o", "json"])
                .await
                .and_then(|raw| Ok(serde_json::from_str::<Value>(&raw)?));
            // A read that fails here costs a line, never the wait.
            match pods.map(|p| idle_because(&p)) {
                Ok(None) => {}
                Ok(Some(idle)) => eprintln!(
                    "boss check: Job {job} has run nothing for {}s: {idle}; it is in the lane \
                     until it ends",
                    waited.as_secs()
                ),
                Err(e) => eprintln!("boss check: Job {job}'s pods could not be read: {e:#}"),
            }
        }
        tokio::time::sleep(POLL).await;
    };
    let selector = format!("job-name={job}");
    let of_job = ["get", "pods", "-l", &selector, "-o", "json"];
    let needs_no_pod = complete && listed.is_none();
    let pods = if needs_no_pod {
        kubectl(&of_job).await
    } else {
        // A red is believed only once its pod's status has been read, so
        // that read is ridden out like the log's. A pass needs none of it,
        // unless it is a listed Job's, whose pod must be shown to be its own.
        Ok(patiently(kubectl, &of_job, LOG_TOLERANCE, job).await?)
    };
    let pods = match pods.and_then(|raw| Ok(serde_json::from_str::<Value>(&raw)?)) {
        Ok(pods) => pods,
        Err(error) if needs_no_pod => {
            eprintln!("boss check: Job {job}'s terminal pods could not be read: {error:#}");
            Value::Null
        }
        Err(error) => {
            return Err(not_judged(format!(
                "check Job {job}'s pods answered no JSON: {error:#}"
            )));
        }
    };
    // An answer with no list in it, or with part of one, is not a list with
    // no such pod in it.
    if listed.is_some() && (!pods["items"].is_array() || cut_short(&pods)) {
        return Err(not_judged(format!(
            "check Job {job}'s pods were answered with no whole list of them"
        )));
    }
    let uid = state.pointer("/metadata/uid").and_then(Value::as_str);
    let mut owned: Vec<&Value> = pods["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pod| {
            pod.pointer("/metadata/ownerReferences")
                .and_then(Value::as_array)
                .is_some_and(|owners| {
                    owners.iter().any(|owner| {
                        owner["kind"] == "Job"
                            && owner["controller"] == true
                            && uid.is_some_and(|uid| owner["uid"] == uid)
                    })
                })
        })
        .collect();
    owned.sort_by(|a, b| {
        let left = (&a["metadata"]["creationTimestamp"], &a["metadata"]["name"]);
        let right = (&b["metadata"]["creationTimestamp"], &b["metadata"]["name"]);
        (left.0.as_str(), left.1.as_str()).cmp(&(right.0.as_str(), right.1.as_str()))
    });
    let pod = owned
        .iter()
        .rev()
        .copied()
        .find(|pod| !complete || pod["status"]["phase"] == "Succeeded");
    // The deadline bounds retries, while the receipt also has a packet
    // budget. Keep a bounded tail of the attempts the API still holds.
    let mut interruptions: Vec<_> = owned
        .iter()
        .rev()
        .filter_map(|pod| pod_interruption(pod))
        .take(8)
        .collect();
    let its_pod = pod.and_then(|pod| pod.pointer("/metadata/name")?.as_str());
    if listed.is_some() && its_pod.is_none() {
        return Err(NotListed {
            cause: "NO POD",
            why: format!(
                "Job {job} {}, and no pod that Job owns is there to say how",
                ended(complete, &why)
            ),
        }
        .into());
    }
    let log_source = its_pod.map_or_else(|| format!("job/{job}"), |pod| format!("pod/{pod}"));
    let mut latest = pod.filter(|_| !complete).and_then(pod_interruption);
    // A failed check whose pod names no cause: its database may have run
    // out of room, which no status says ([`database_full`]). Its log is
    // read before the red is believed, and one that cannot be read leaves
    // the check unjudged, as the check's own log does.
    if let Some(pod) = pod
        && !complete
        && latest.is_none()
    {
        let said = patiently(
            kubectl,
            &["logs", &log_source, "-c", "postgres"],
            LOG_TOLERANCE,
            job,
        )
        .await
        .with_context(|| format!("check Job {job}'s database log, read to judge its red"))?;
        latest = database_full(&said).map(|line| PodInterruption {
            pod: log_source.trim_start_matches("pod/").to_owned(),
            pod_uid: pod
                .pointer("/metadata/uid")
                .and_then(Value::as_str)
                .map(str::to_owned),
            cause: "DATABASE FULL",
            reason: "No space left on device".to_owned(),
            message: Some(quoted(line)),
        });
        interruptions.splice(0..0, latest.clone());
        interruptions.truncate(8);
    }
    if let Some(latest) = latest {
        return Err(
            not_judged("this check pod left no verdict on the branch".into()).context(
                InterruptedCheck {
                    run: annotation(&state, RUN_ANNOTATION).map(str::to_owned),
                    receipt: json!({
                        "job": job, "job_end": "Failed", "status": "not-judged",
                        "job_uid": uid, "pod_uid": latest.pod_uid, "exit": NOT_JUDGED_EXIT,
                        "cause": latest.cause, "pod": latest.pod, "reason": latest.reason,
                        "message": latest.message, "interruptions": interruptions,
                    }),
                },
            ),
        );
    }
    let log = patiently(
        kubectl,
        &["logs", &log_source, "-c", "check"],
        LOG_TOLERANCE,
        job,
    )
    .await
    .with_context(|| format!("check Job {job} {}", ended(complete, &why)))?;
    Ok(FinishedCheck {
        complete,
        why,
        state,
        log,
        interruptions,
    })
}

/// PURE: a Job's end in words.
fn ended(complete: bool, why: &str) -> String {
    let end = if complete { "Complete" } else { "Failed" };
    if why.is_empty() {
        format!("ended {end}")
    } else {
        format!("ended {end} ({why})")
    }
}

/// One bounded read of the lane's namespace.
pub(crate) async fn kubectl_out(client: &Kubectl, args: &[&str]) -> Result<String> {
    let out = client.read(NAMESPACE, args).await?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The lane's Jobs, or nothing judged: a lane that cannot be read is not
/// a free one.
async fn lane_jobs(client: &Kubectl) -> Result<Value> {
    kubectl_out(client, &["get", "jobs", "-l", JOB_APP, "-o", "json"])
        .await
        .and_then(|raw| Ok(serde_json::from_str::<Value>(&raw)?))
        .map_err(|e| {
            not_judged(format!(
                "whether the lane is free could not be read, so nothing was created: {e:#}"
            ))
        })
}

/// PURE: whether the API server judged the CREATE and said no, off
/// kubectl's stderr. A timeout or a 5xx it also prints as `Error from
/// server (...)` says nothing about whether the Job was made.
fn refused_outright(stderr: &str) -> bool {
    [
        "Forbidden",
        "Invalid",
        "BadRequest",
        "NotFound",
        "Unauthorized",
    ]
    .iter()
    .any(|reason| stderr.contains(&format!("({reason})")))
}

/// `kubectl create -f -`. Only a refusal ([`refused_outright`]) says
/// nothing was made; any other failure, a client ended at its bound among
/// them, leaves it unknown, and says where to look. `false` is a name
/// already there: this launch's own when the name is [`new_job_name`]'s,
/// and for a name a request chose, a Job to read before it is believed.
///
/// It takes the host's settling ([`crate::check_host::Settled`]) by value:
/// no check is created on a host nobody read.
pub(crate) async fn create(
    client: &Kubectl,
    manifest: &str,
    job: &str,
    _host: crate::check_host::Settled,
) -> Result<bool> {
    let unknown = |said: &str| {
        not_judged(format!(
            "kubectl create failed, so whether Job {job} exists is unknown: {said}. If it does, \
             it runs when the lane's seat is free and no other check can be taken for it: \
             `boss check --job {job}`"
        ))
    };
    let args = ["create", "-f", "-", "-o", "name"];
    let out = client
        .output(NAMESPACE, &args, Some(manifest.as_bytes()))
        .await
        .map_err(|e| unknown(&format!("{e:#}")))?;
    let said = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        return Ok(true);
    }
    if said.contains("(AlreadyExists)") {
        return Ok(false);
    }
    if refused_outright(&said) {
        return Err(CreateRefused(said.trim().to_string()).into());
    }
    Err(unknown(said.trim()))
}

/// The API server judged a create and said no, so nothing was made: the
/// one failed create that is an answer, where every other leaves it
/// unknown. Typed, so a caller that records an answer once can tell it
/// from an unknown outcome (review 3a36bbc6 F1 on car 21a19cfa).
#[derive(Debug)]
pub(crate) struct CreateRefused(String);

impl std::fmt::Display for CreateRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the cluster refused the check Job, so nothing was created: {}",
            self.0
        )
    }
}

impl std::error::Error for CreateRefused {}

async fn run(branch: &str, packages: &[String], render_only: bool) -> Result<()> {
    let caller = caller_run(std::env::var("BOSS_AGENT_RUN").ok())?;
    let http = crate::sor_client::machine_client()?;
    let path = format!("/api/stations/{STATION}/versions");
    let versions = crate::sor_client::api(&http, reqwest::Method::GET, &path, None)
        .await
        .with_context(|| format!("reading the lane off the record (GET {path})"))?
        .ok_or_else(|| anyhow!("GET {path} answered no body"))?;
    let lane = lane_from(&versions)?;
    let images = gate_image()?;
    let ask = Ask {
        branch,
        check: Check::Tests,
        crates: packages,
        run: caller.as_deref(),
    };
    let manifest = render(TEMPLATE, &SCRIPTS, &ask, &lane, &images)?;
    if render_only {
        print!("{manifest}");
        return Ok(());
    }
    let client = Kubectl::default();
    lane_free(&lane_jobs(&client).await?)?;
    let job = new_job_name();
    // The host is read, the Job created, and the host read again.
    let look = async || crate::check_host::settled(&http, &client, &lane).await;
    crate::check_host::launched(&client, &named(&manifest, &job)?, &job, look).await?;
    eprintln!(
        "boss check: Job {job} created in {NAMESPACE} for {branch} ({}), on {} with {}m; \
         waiting for its receipt (if this stops first: boss check --job {job})",
        packages.join(" "),
        lane.node,
        lane.millis
    );
    finish(&http, &job).await
}

/// `boss check --job <name>`: a check already launched, its receipt read
/// and recorded as its launcher would have.
async fn attach(job: &str) -> Result<()> {
    if !is_job_name(job) {
        bail!("{job:?} is not a check Job's name ({JOB_PREFIX}<32 hex digits>)");
    }
    let http = crate::sor_client::machine_client()?;
    finish(&http, job).await
}

/// Wait for `job`, judge it, and record its receipt on the run the JOB
/// names, whichever shell reads it.
async fn finish(http: &crate::machine_http::MachineClient, job: &str) -> Result<()> {
    let client = Kubectl::default();
    let kubectl = async |args: &[&str]| kubectl_out(&client, args).await;
    let followed = follow(&kubectl, job).await;
    if let Err(error) = &followed
        && let Some(interrupted) = error.downcast_ref::<InterruptedCheck>()
    {
        println!("{}", serde_json::to_string_pretty(&interrupted.receipt)?);
        record(http, interrupted.run.as_deref(), &interrupted.receipt).await;
    }
    let FinishedCheck {
        complete,
        why,
        state,
        log,
        interruptions,
    } = followed?;
    let Settled {
        passed,
        mut receipt,
    } = settle(job, complete, &why, &log)?;
    if !interruptions.is_empty() {
        receipt["interruptions"] = json!(interruptions);
    }
    println!("{}", serde_json::to_string_pretty(&receipt)?);
    record(http, annotation(&state, RUN_ANNOTATION), &receipt).await;
    if !passed {
        bail!(
            "the check {} (exit {}); the receipt above names the head it ran",
            receipt["status"].as_str().unwrap_or("did not pass"),
            receipt["exit"]
        );
    }
    Ok(())
}

/// The receipt onto `run`, when the check was launched for one: ONE key, replaced by the next check, read back before it is claimed.
/// A refused or unread write is said. The receipt remains in the output.
async fn record(http: &crate::machine_http::MachineClient, run: Option<&str>, receipt: &Value) {
    let Some(run) = run else {
        eprintln!(
            "boss check: the check was launched with no BOSS_AGENT_RUN, so the receipt was not \
             recorded"
        );
        return;
    };
    let path = format!("/api/jobs/{run}/metadata");
    let body = Value::Object(serde_json::Map::from_iter([(
        RECEIPT_KEY.to_string(),
        receipt.clone(),
    )]));
    let outcome = async {
        crate::sor_client::api(http, reqwest::Method::PATCH, &path, Some(body)).await?;
        let after = crate::sor_client::api(
            http,
            reqwest::Method::GET,
            &format!("/api/jobs/{run}"),
            None,
        )
        .await?
        .context("the run read back with no body")?;
        let after = after.get("data").unwrap_or(&after);
        if after.pointer(&format!("/metadata/{RECEIPT_KEY}")) != Some(receipt) {
            bail!("the receipt did not read back on run {run}");
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match outcome {
        Ok(()) => eprintln!("boss check: receipt recorded on run {run} as `{RECEIPT_KEY}`"),
        Err(e) => eprintln!(
            "boss check: the receipt was NOT recorded on run {run} ({e:#}). It stands above."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(allocation: Value) -> Value {
        json!({"data": [
            {"name": "checks", "version": 2, "status": "draft", "allocation": {"host:w-1": "9"}},
            {"name": "checks", "version": 1, "status": "active", "allocation": allocation},
        ]})
    }

    /// `boss <args>`, as clap reads it, and the one thing it does.
    fn acts(args: &[&str]) -> std::result::Result<Act, clap::error::ErrorKind> {
        #[derive(clap::Parser)]
        struct Boss {
            #[command(subcommand)]
            cmd: Cmd,
        }
        let args = [&["boss", "check"], args].concat();
        let boss = <Boss as clap::Parser>::try_parse_from(args).map_err(|error| error.kind())?;
        Ok(act(boss.cmd).expect("clap requires a branch or a Job"))
    }

    #[test]
    fn asking_launches_nothing_and_takes_a_branch_alone() {
        use clap::error::ErrorKind::{ArgumentConflict, MissingRequiredArgument};
        let ask = |check| {
            Ok(Act::Ask {
                branch: "feat/x".into(),
                check,
            })
        };
        assert_eq!(acts(&["feat/x", "--ask"]), ask(Check::Tests));
        let pre_flight = ["feat/x", "--ask", "--pre-flight"];
        assert_eq!(acts(&pre_flight), ask(Check::PreFlight));
        // Asked for by itself, or beside a launch, it is refused: a lone
        // `--pre-flight` would otherwise read as a check that ran.
        assert_eq!(
            acts(&["feat/x", "--pre-flight"]),
            Err(MissingRequiredArgument)
        );
        for with in [&["-p", "boss-cli"][..], &["--render"]] {
            let launch = [&["feat/x", "--pre-flight"], with].concat();
            assert_eq!(acts(&launch), Err(ArgumentConflict), "{launch:?}");
            let both = [&pre_flight[..], with].concat();
            assert_eq!(acts(&both), Err(ArgumentConflict), "{both:?}");
        }
        assert_eq!(acts(&["--ask"]), Err(MissingRequiredArgument));
        for with in [&["-p", "boss-cli"][..], &["--render"]] {
            let args = [&["feat/x", "--ask"], with].concat();
            assert_eq!(acts(&args), Err(ArgumentConflict), "{args:?}");
        }
        let job = "check-lane-00000000000000000000000000000000";
        assert_eq!(acts(&["--ask", "--job", job]), Err(ArgumentConflict));
        // The plain check is as it was.
        assert_eq!(acts(&["feat/x"]), Err(MissingRequiredArgument));
        assert_eq!(acts(&["--job", job]), Ok(Act::Attach(job.into())));
        let launch = |render| {
            Ok(Act::Launch {
                branch: "feat/x".into(),
                packages: crates(&["boss-cli", "boss-jobs"]),
                render,
            })
        };
        let plain = ["feat/x", "-p", "boss-cli", "-p", "boss-jobs"];
        assert_eq!(acts(&plain), launch(false));
        assert_eq!(acts(&[&plain[..], &["--render"]].concat()), launch(true));
    }

    /// A host the create's own tests need not read.
    fn assumed() -> crate::check_host::Settled {
        crate::check_host::Settled::assumed()
    }

    fn lane() -> Lane {
        Lane {
            version: 1,
            node: "w-4".into(),
            millis: 5000,
            budget: None,
        }
    }

    fn images() -> (String, String) {
        gate_image().expect("the gate manifest names its images")
    }

    fn crates(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn check_job_keeps_the_forge_secret_mode_numeric_for_each_lane() {
        let mut served = versions(json!({"host:w-4": "5"}));
        served["data"][1]["version"] = json!(2);
        served["data"][1]["host_budgets"] = json!({
            "host:w-4": {"memory_mib": 8192, "ephemeral_storage_mib": 30720},
        });
        let budgeted = lane_from(&served).expect("a budgeted lane");
        let ask = Ask {
            branch: "feat/x",
            check: Check::Tests,
            crates: &crates(&["boss-cli"]),
            run: None,
        };
        for (version, lane) in [("budgeted", budgeted), ("v1", lane())] {
            let job =
                render(TEMPLATE, &SCRIPTS, &ask, &lane, &images()).expect("the lane renders a Job");
            let job = named(&job, "check-lane-11").expect("the Job can be named for create");
            let job: Value = yaml_serde::from_str(&job).expect("the rendered Job is YAML");
            let forge_token = job["spec"]["template"]["spec"]["volumes"]
                .as_array()
                .expect("the Job has volumes")
                .iter()
                .find(|volume| volume["name"] == "forge-token")
                .expect("the Job has a forge token volume");
            assert_eq!(
                forge_token["secret"]["defaultMode"].as_i64(),
                Some(0o400),
                "{version} Job must encode the Secret mode as an integer"
            );
        }
    }

    #[test]
    fn check_renders_the_active_stations_host_budgets() {
        let mut served = versions(json!({"host:w-4": "5"}));
        served["data"][0]["status"] = json!("superseded");
        served["data"][1]["version"] = json!(3);
        served["data"][1]["host_budgets"] = json!({
            "host:w-4": {"memory_mib": 8192, "ephemeral_storage_mib": 30720},
        });
        let lane = lane_from(&served).expect("a budgeted lane");
        let job = render(
            TEMPLATE,
            &SCRIPTS,
            &Ask {
                branch: "feat/x",
                check: Check::Tests,
                crates: &crates(&["boss-cli"]),
                run: None,
            },
            &lane,
            &images(),
        )
        .expect("a budgeted manifest");
        let job = named(&job, "check-lane-11").expect("the budgeted Job can be named for create");
        let job: Value = yaml_serde::from_str(&job).expect("the rendered Job is YAML");
        assert_eq!(job["metadata"]["name"], "check-lane-11");
        let pod = &job["spec"]["template"]["spec"];
        let fetch = &pod["initContainers"][0]["resources"];
        let postgres = &pod["initContainers"][1]["resources"];
        let check = &pod["containers"][0]["resources"];
        assert_eq!(pod["initContainers"][0]["args"][0], FETCHER);
        assert_eq!(pod["containers"][0]["args"][0], RUNNER);
        let mib = |container: &Value, kind: &str, resource: &str| -> u32 {
            container[kind][resource]
                .as_str()
                .expect("quantity")
                .strip_suffix("Mi")
                .expect("quantity in MiB")
                .parse()
                .expect("MiB number")
        };
        assert_eq!(check["requests"]["memory"], "7168Mi");
        for (resource, budget) in [("memory", 8192), ("ephemeral-storage", 30720)] {
            for container in [fetch, postgres, check] {
                assert_eq!(
                    container["requests"][resource],
                    container["limits"][resource]
                );
            }
            assert_eq!(
                mib(check, "limits", resource) + mib(postgres, "limits", resource),
                budget
            );
            assert!(mib(fetch, "limits", resource) <= budget);
        }
        assert_eq!(
            pod["volumes"][0]["emptyDir"]["sizeLimit"],
            check["limits"]["ephemeral-storage"]
        );
    }

    #[test]
    fn the_active_check_row_requires_its_own_complete_budget_after_v1() {
        let mut served = versions(json!({"host:w-4": "5"}));
        served["data"][0]["version"] = json!(3);
        served["data"][0]["host_budgets"] =
            json!({"host:w-1": {"memory_mib": 8192, "ephemeral_storage_mib": 30720}});
        served["data"][1]["version"] = json!(2);
        let exact = json!({"memory_mib": 8192, "ephemeral_storage_mib": 30720});
        assert!(
            lane_from(&served).is_err(),
            "versioned rows require a budget"
        );
        for invalid in [
            json!(null),
            json!({}),
            json!({"host:w-1": exact}),
            json!({"host:w-4": exact, "host:w-1": exact}),
            json!({"host:w-4": {"memory_mib": 8192}}),
            json!({"host:w-4": {"memory_mib": 0, "ephemeral_storage_mib": 30720}}),
        ] {
            served["data"][1]["host_budgets"] = invalid.clone();
            let error = lane_from(&served).unwrap_err().to_string();
            assert!(
                error.contains("host:w-4") && error.contains("v2"),
                "{invalid}: {error}"
            );
        }
    }

    #[test]
    fn check_budget_must_cover_the_postgres_sidecar_and_the_check() {
        let mut served = versions(json!({"host:w-4": "5"}));
        served["data"][1]["version"] = json!(3);
        let crates = crates(&["boss-cli"]);
        let ask = Ask {
            check: Check::Tests,
            branch: "feat/x",
            crates: &crates,
            run: None,
        };
        for (memory_mib, ephemeral_storage_mib, resource) in
            [(1024, 30720, "memory"), (7168, 64, "ephemeral storage")]
        {
            served["data"][1]["host_budgets"] = json!({
                "host:w-4": {"memory_mib": memory_mib, "ephemeral_storage_mib": ephemeral_storage_mib},
            });
            let lane = lane_from(&served).expect("both quantities are positive");
            let error = render(TEMPLATE, &SCRIPTS, &ask, &lane, &images()).unwrap_err();
            let verdict = format!("{error:#}");
            assert!(
                verdict.contains("host:w-4") && verdict.contains(resource),
                "{verdict}"
            );
        }
    }

    #[test]
    fn cpu_quantities_read_exactly_or_not_at_all() {
        assert_eq!(cpu_millis("5"), Some(5000));
        assert_eq!(cpu_millis("\"2.5\""), Some(2500));
        assert_eq!(cpu_millis("250m"), Some(250));
        assert_eq!(cpu_millis("0.125"), Some(125));
        for bad in ["", "m", "-1", "1.2345", "2,5", "1e3", "five", ".5"] {
            assert_eq!(cpu_millis(bad), None, "{bad:?}");
        }
    }

    /// The lane is the ACTIVE row's one host allocation, read as the
    /// record serves it (amounts are strings on GET /api/stations).
    #[test]
    fn the_lane_is_the_active_rows_one_host_allocation() {
        let lane = lane_from(&versions(json!({"host:w-4": "5"}))).expect("a lane");
        assert_eq!(
            lane,
            Lane {
                version: 1,
                node: "w-4".into(),
                millis: 5000,
                budget: None,
            }
        );
        // A non-host pool beside it is not a second host.
        let lane =
            lane_from(&versions(json!({"host:w-4": 2.5, "robots:opus": "0"}))).expect("a lane");
        assert_eq!(lane.millis, 2500);
    }

    /// No row, no host, two hosts or no cores: refused, never defaulted.
    #[test]
    fn a_lane_the_record_does_not_state_is_refused() {
        let none = json!({"data": [{"name": "checks", "status": "superseded", "allocation": {"host:w-4": "5"}}]});
        assert!(
            lane_from(&none)
                .unwrap_err()
                .to_string()
                .contains("no ACTIVE version")
        );
        assert!(lane_from(&json!([])).is_err());
        let two = lane_from(&versions(json!({"host:w-4": "5", "host:w-1": "5"}))).unwrap_err();
        assert!(two.to_string().contains("2 host pool(s)"), "{two}");
        assert!(lane_from(&versions(json!({"robots:opus": "1"}))).is_err());
        assert!(
            lane_from(&versions(json!({"host:w-4": "0"})))
                .unwrap_err()
                .to_string()
                .contains("no cores")
        );
        assert!(lane_from(&versions(json!({"host:W_4": "5"}))).is_err());
        assert!(lane_from(&versions(json!({"host:w-4": "lots"}))).is_err());
    }

    /// checks v3 and v5 seat the lane on w-1 and keep w-2 reserved, so the
    /// `boss` built before it, which wants one host,
    /// refuses the row rather than launch with no look at the old workers
    /// (review 3c9c026b F1). The lane is the host the row budgets.
    #[test]
    fn a_row_reserving_two_hosts_seats_its_lane_on_the_one_it_budgets() {
        let budget = json!({"memory_mib": 9216, "ephemeral_storage_mib": 61504});
        let mut served = versions(json!({"host:w-1": "5", "host:w-2": "3"}));
        served["data"][1]["version"] = json!(3);
        for none in [json!({}), json!({"host:w-1": budget, "host:w-2": budget})] {
            served["data"][1]["host_budgets"] = none.clone();
            let two = lane_from(&served).unwrap_err().to_string();
            assert!(two.contains("2 host pool(s)"), "{none}: {two}");
        }
        served["data"][1]["host_budgets"] = json!({"host:w-1": budget});
        let lane = lane_from(&served).expect("one budgeted host");
        assert_eq!((lane.node.as_str(), lane.millis), ("w-1", 5000));
        assert_eq!(lane.version, 3);
        // A budget for a host the row does not hold seats nothing.
        served["data"][1]["host_budgets"] = json!({"host:w-4": budget});
        assert!(lane_from(&served).is_err());
    }

    /// The row the tree publishes is one the verb accepts: the lane's
    /// host and cores come from checks.toml and nowhere else.
    #[test]
    fn the_published_checks_row_states_a_lane() {
        let rows = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .expect("the platform stations parse");
        let row = rows
            .iter()
            .find(|r| r.name == STATION)
            .expect("a `checks` row");
        let as_served = json!({"data": [serde_json::to_value(row).expect("a row serializes")]});
        let lane = lane_from(&as_served).expect("the published row states a lane");
        assert!(lane.millis > literal_cpu_requests(TEMPLATE).expect("requests read"));
        // Since checks v2 (backlog 9161d217) the row budgets its host, and
        // the budget it ships is one the renderer applies.
        assert!(lane.budget.is_some(), "the published row budgets its host");
        let job = render(
            TEMPLATE,
            &SCRIPTS,
            &Ask {
                branch: "main",
                check: Check::Tests,
                crates: &crates(&["boss-jobs"]),
                run: None,
            },
            &lane,
            &images(),
        )
        .expect("the published row's budget renders");
        // AS RENDERED, the database's limit is over its memory volumes'
        // (review ce643188 F1): the budget replaces the template's numbers,
        // so the template alone does not show it. How far over is pinned on
        // the template, the_gate_postgres_data_lives_in_memory.rs.
        let job: Value = yaml_serde::from_str(&job).expect("the rendered Job is YAML");
        let pod = &job["spec"]["template"]["spec"];
        let postgres = &pod["initContainers"][1];
        assert_eq!(postgres["name"], "postgres");
        let limit = template_memory_mib(postgres, "limits").expect("a limit");
        assert_eq!(limit, template_memory_mib(postgres, "requests").unwrap());
        let volumes: u32 = pod["volumes"]
            .as_array()
            .expect("volumes")
            .iter()
            .filter(|v| v["emptyDir"]["medium"] == "Memory")
            .map(|v| {
                let size = v["emptyDir"]["sizeLimit"].as_str().expect("a sizeLimit");
                let (n, unit) = size.split_at(size.len() - 2);
                let mib = [("Mi", 1), ("Gi", 1024)]
                    .iter()
                    .find_map(|(u, mib)| (*u == unit).then_some(*mib))
                    .expect("a size in Mi or Gi");
                n.parse::<u32>().expect("a whole number") * mib
            })
            .sum();
        assert!(
            volumes > 0 && volumes < limit,
            "the database's memory volumes may hold {volumes}Mi of its {limit}Mi limit: the \
             kernel kills it before they are full"
        );
    }

    #[test]
    fn branches_and_crates_are_refused_not_sanitized() {
        for ok in ["feat/boss-check-lane", "fix/a.b_c-1", "main"] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in [
            "", "-x", "a..b", "a b", "a\"b", "a$b", "a/", "/a", ".a", "a.lock", "a//b", "a\nb",
            "a:b",
        ] {
            assert!(!valid_branch(bad), "{bad:?}");
        }
        assert!(valid_crate("boss-cli") && valid_crate("boss_jobs"));
        for bad in ["", "-p", "a b", "a;b", "a/b"] {
            assert!(!valid_crate(bad), "{bad:?}");
        }
    }

    /// The check runs in the gate's image and the gate's database image,
    /// read from gate-runner.yaml — the same image by construction.
    #[test]
    fn the_check_runs_in_the_gates_images() {
        let (gate, db) = images();
        assert!(gate.contains("@sha256:"), "{gate}");
        assert!(!db.is_empty());
        let job = render(
            TEMPLATE,
            &SCRIPTS,
            &Ask {
                branch: "feat/x",
                check: Check::Tests,
                crates: &crates(&["boss-cli"]),
                run: None,
            },
            &lane(),
            &images(),
        )
        .expect("renders");
        assert!(
            job.contains(&format!("image: {gate}")),
            "the check container"
        );
        assert!(
            job.contains(&format!("image: {db}")),
            "the database sidecar"
        );
    }

    /// The pod requests exactly what the row reserves: the check
    /// container takes the row's cores less the sidecar's literal
    /// request, as both its request and its limit.
    #[test]
    fn the_pod_requests_what_the_row_reserves() {
        let sidecar = literal_cpu_requests(TEMPLATE).expect("requests read");
        assert!(sidecar > 0, "the database sidecar's request is read");
        let job = render(
            TEMPLATE,
            &SCRIPTS,
            &Ask {
                branch: "feat/x",
                check: Check::Tests,
                crates: &crates(&["a"]),
                run: None,
            },
            &lane(),
            &images(),
        )
        .expect("renders");
        let check = 5000 - sidecar;
        let parsed = rendered("w-4");
        let (_, container) = *containers(&parsed)
            .iter()
            .find(|(_, c)| c["name"] == "check")
            .expect("a check container");
        for kind in ["requests", "limits"] {
            assert_eq!(
                container["resources"][kind]["cpu"],
                json!(format!("{check}m")),
                "the row's {}m less the sidecar's {sidecar}m",
                lane().millis
            );
        }
        assert!(
            job.contains(&format!("value: \"{}\"", (check / 1000).max(1))),
            "cargo jobs"
        );
        let starved = Lane {
            version: 1,
            node: "w-4".into(),
            millis: sidecar,
            budget: None,
        };
        assert!(
            render(
                TEMPLATE,
                &SCRIPTS,
                &Ask {
                    branch: "feat/x",
                    check: Check::Tests,
                    crates: &crates(&["a"]),
                    run: None,
                },
                &starved,
                &images()
            )
            .is_err()
        );
    }

    /// The POD runs no wider than the row (review 0079efe1 F3): every
    /// container's CPU limit is its request, so the limits sum to the
    /// row's amount as the requests do.
    #[test]
    fn the_pods_limits_are_its_requests() {
        let job = rendered("w-4");
        // The stages that run one at a time never add up: the scheduler
        // takes the larger of the ended init container and what follows it
        // (the sidecar and the check), and no sidecar starts before fetch.
        let all = containers(&job);
        assert_eq!(all[0].1["name"], "fetch");
        let sum = |kind: &str| -> u64 {
            let cpu = |c: &Value| {
                let q = c["resources"][kind]["cpu"].as_str().expect("a CPU");
                cpu_millis(q).expect("a CPU quantity")
            };
            let together: u64 = all[1..].iter().map(|(_, c)| cpu(c)).sum();
            together.max(cpu(all[0].1))
        };
        assert_eq!(sum("requests"), lane().millis);
        assert_eq!(sum("limits"), lane().millis);
    }

    /// The posture the item's trust boundary names, as rendered: the
    /// host the row names, required; below the gates; the gate's uid;
    /// no service-account token; the script main's binary carries.
    #[test]
    fn the_rendered_job_keeps_the_gates_posture_on_the_rows_host() {
        let ask = Ask {
            branch: "feat/boss-check-lane-on-w-4",
            check: Check::Tests,
            crates: &crates(&["boss-cli", "boss-jobs"]),
            run: None,
        };
        let job = render(TEMPLATE, &SCRIPTS, &ask, &lane(), &images()).expect("renders");
        assert!(job.contains("{key: kubernetes.io/hostname, operator: In, values: [\"w-4\"]}"));
        assert!(job.contains("priorityClassName: boss-check"));
        assert!(job.contains("automountServiceAccountToken: false"));
        assert!(job.contains("runAsUser: 65534") && job.contains("runAsGroup: 1500"));
        assert!(job.contains("{name: CHECK_BRANCH, value: \"feat/boss-check-lane-on-w-4\"}"));
        assert!(job.contains("{name: CHECK_CRATES, value: \"boss-cli boss-jobs\"}"));
        assert!(job.contains("    boss.dev/branch: feat-boss-check-lane\n"));
        // Each script is inlined whole, at the block scalar's indent, and
        // its own $CHECK_* reads survive the rendering.
        assert!(job.contains("              set -uo pipefail\n"));
        assert!(
            job.contains("${CHECK_BRANCH:-}"),
            "the script's env reads are not rewritten"
        );
        assert_eq!(
            job.matches("check-lane: receipt ").count(),
            RUNNER.matches("check-lane: receipt ").count(),
            "only the check container prints one"
        );
        // Outside the script, no placeholder survives.
        let outside: String = job
            .lines()
            .filter(|l| !l.starts_with("              "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!outside.contains("$CHECK_"), "{outside}");
    }

    /// The PriorityClass the Job names is declared, below the gates'
    /// default 0, and never preempts.
    #[test]
    fn the_priority_class_ranks_below_the_gates_and_never_preempts() {
        // Read at test time, not compiled in: the image's cargo stage
        // carries only what the shipped binary reads.
        let manifest = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/cluster/manifests/boss-dev.yaml"),
        )
        .expect("boss-dev.yaml reads");
        let doc = manifest
            .split("\n---")
            .find(|d| d.contains("kind: PriorityClass") && d.contains("name: boss-check\n"))
            .expect("boss-dev.yaml declares the boss-check PriorityClass");
        let value: i64 = doc
            .lines()
            .find_map(|l| l.strip_prefix("value: "))
            .and_then(|v| v.trim().parse().ok())
            .expect("a value");
        assert!(value < 0, "below the gates' default 0: {value}");
        assert!(doc.contains("preemptionPolicy: Never"));
        assert!(doc.contains("globalDefault: false"));
    }

    #[test]
    fn an_unknown_placeholder_or_a_misplaced_script_is_refused() {
        let ask = Ask {
            branch: "feat/x",
            check: Check::Tests,
            crates: &crates(&["a"]),
            run: None,
        };
        let unknown = format!("{TEMPLATE}\n# $CHECK_SURPRISE\n");
        assert!(
            render(&unknown, &SCRIPTS, &ask, &lane(), &images())
                .unwrap_err()
                .to_string()
                .contains("$CHECK_SURPRISE")
        );
        for script in ["$CHECK_SCRIPT", "$CHECK_FETCH_SCRIPT"] {
            let twice = format!("{TEMPLATE}            - |\n              {script}\n");
            assert!(render(&twice, &SCRIPTS, &ask, &lane(), &images()).is_err());
        }
        assert!(
            render(
                TEMPLATE,
                &SCRIPTS,
                &Ask {
                    branch: "a b",
                    check: Check::Tests,
                    crates: &crates(&["a"]),
                    run: None,
                },
                &lane(),
                &images()
            )
            .is_err()
        );
        assert!(
            render(
                TEMPLATE,
                &SCRIPTS,
                &Ask {
                    check: Check::Tests,
                    branch: "feat/x",
                    crates: &[],
                    run: None,
                },
                &lane(),
                &images()
            )
            .is_err()
        );
        assert!(
            render(
                TEMPLATE,
                &SCRIPTS,
                &Ask {
                    branch: "feat/x",
                    check: Check::Tests,
                    crates: &crates(&["a;b"]),
                    run: None,
                },
                &lane(),
                &images()
            )
            .is_err()
        );
    }

    fn receipt_line(head: &str, exit: i64, status: &str) -> String {
        format!(
            "check-lane: receipt {{\"head\":\"{head}\",\"base\":\"b\",\"seed\":\"none\",\
             \"seconds\":9,\"tests\":{{\"passed\":3,\"failed\":0,\"ignored\":1}},\
             \"exit\":{exit},\"status\":\"{status}\"}}\n"
        )
    }

    #[test]
    fn the_receipt_is_the_logs_one_receipt_line() {
        assert_eq!(
            parse_receipt("compiling\nno receipt here\n").expect("reads"),
            None
        );
        let log = format!("noise\n{}more noise\n", receipt_line("c", 0, "passed"));
        let r = parse_receipt(&log).expect("reads").expect("a receipt");
        assert_eq!(r["head"], "c");
        assert_eq!(r["tests"]["passed"], 3);
        assert!(
            parse_receipt("check-lane: receipt {\"head\":\"a\"}").is_err(),
            "fields are required"
        );
        assert!(parse_receipt("check-lane: receipt not json").is_err());
        // It goes onto a run's metadata, and candidate code can print it.
        let long = receipt_line(&"h".repeat(RECEIPT_MAX), 0, "passed");
        let said = parse_receipt(&long).unwrap_err().to_string();
        assert!(said.contains("longer than"), "{said}");
    }

    /// run.sh prints ONE receipt line, so a second is the candidate's
    /// (review 0079efe1 F2): neither is believed, and the refusal says so.
    #[test]
    fn a_log_with_two_receipt_lines_has_no_receipt_to_believe() {
        let log = receipt_line("a", 101, "failed") + &receipt_line("a", 0, "passed");
        let said = parse_receipt(&log).unwrap_err().to_string();
        assert!(said.contains("2 receipt lines"), "{said}");
    }

    /// Review 0079efe1 F2: the Job's terminal condition is the container's
    /// exit status, which candidate code cannot print. A receipt that
    /// disagrees with it is refused either way round, naming both.
    #[test]
    fn a_pass_is_the_jobs_condition_and_the_receipt_agreeing() {
        let passed = receipt_line("a", 0, "passed");
        let failed = receipt_line("a", 101, "failed");

        let pass = settle("check-lane-7", true, "", &passed).expect("both say passed");
        assert!(pass.passed);
        assert_eq!(pass.receipt["job"], "check-lane-7");
        assert_eq!(pass.receipt["job_end"], "Complete");
        let red = settle("check-lane-7", false, "BackoffLimitExceeded", &failed).expect("agree");
        assert!(!red.passed);
        assert_eq!(red.receipt["job_end"], "Failed");
        let refused = receipt_line("", 78, "refused");
        assert!(
            !settle("check-lane-7", false, "", &refused)
                .expect("agree")
                .passed
        );

        for (complete, log, names) in [
            // The finding: a red branch whose test printed a pass.
            (false, &passed, ["ended Failed", "exit 0", "passed"]),
            (true, &failed, ["ended Complete", "exit 101", "failed"]),
            (
                true,
                &receipt_line("a", 0, "failed"),
                ["ended Complete", "exit 0", "failed"],
            ),
            (
                false,
                &receipt_line("a", 1, "passed"),
                ["ended Failed", "exit 1", "passed"],
            ),
        ] {
            let error = settle("check-lane-7", complete, "", log).expect_err("they disagree");
            let said = error.to_string();
            for name in names {
                assert!(said.contains(name), "{name:?} missing: {said}");
            }
            assert!(said.contains("nothing was recorded"), "{said}");
        }
    }

    /// No receipt is nothing judged (exit 75), whatever the Job says.
    #[test]
    fn no_receipt_is_not_judged_and_never_a_red() {
        for (complete, why) in [(false, "DeadlineExceeded"), (true, "")] {
            let error = settle("check-lane-7", complete, why, "compiling\n").unwrap_err();
            assert!(error.is::<NotJudged>(), "{error:#}");
            assert!(error.to_string().contains("NO receipt"), "{error:#}");
        }
    }

    fn check_job(name: &str, status: Value) -> Value {
        json!({"metadata": {"name": name, "annotations": {
            "boss.dev/agent-run": "2e9ddee9-16b8-46fd-89c8-16fe1225cbc5",
            "boss.dev/check-branch": "feat/x"}}, "status": status})
    }

    fn over(kind: &str) -> Value {
        json!({"conditions": [{"type": kind, "status": "True"}]})
    }

    /// Review 0079efe1 F1: a check takes the row's whole allocation, so
    /// one live check Job is the lane full, and a second is refused before
    /// anything is created, naming the one that holds it.
    #[test]
    fn a_lane_with_a_live_check_is_refused_naming_it() {
        for status in [
            json!({}),
            json!({"active": 1}),
            // Ended, with its pod still terminating: it holds its cores.
            json!({"terminating": 1, "conditions": [{"type": "Failed", "status": "True"}]}),
        ] {
            let listed = json!({"items": [
                check_job("check-lane-3", over("Complete")),
                check_job("check-lane-4", status),
            ]});
            let error = lane_free(&listed).expect_err("the lane is taken");
            assert!(error.is::<NotJudged>(), "{error:#}");
            let said = error.to_string();
            for name in ["check-lane-4", "feat/x", "nothing was created"] {
                assert!(said.contains(name), "{name:?} missing: {said}");
            }
            assert!(!said.contains("check-lane-3"), "an ended check: {said}");
        }
    }

    /// Ended checks leave the lane free, and a body that is not a list is
    /// an unread lane, never a free one.
    #[test]
    fn an_ended_check_leaves_the_lane_free_and_an_unread_one_does_not() {
        lane_free(&json!({"items": []})).expect("free");
        let ended = [over("Failed"), over("Complete")].map(|s| check_job("check-lane-9", s));
        lane_free(&json!({"items": ended})).expect("free");
        for unread in [json!({}), json!({"items": null}), json!([])] {
            assert!(
                lane_free(&unread).unwrap_err().is::<NotJudged>(),
                "{unread}"
            );
        }
    }

    /// A name is one check's for good, expired or not, so an unknown create
    /// is read back as itself; and only such a name reaches kubectl's argv.
    #[test]
    fn a_job_name_is_never_another_checks() {
        let (a, b) = (new_job_name(), new_job_name());
        assert_ne!(a, b);
        assert!(is_job_name(&a) && is_job_name(&b));
        assert!(a.len() <= 63, "it is a label value too: {a}");
        let id = a.trim_start_matches(JOB_PREFIX);
        for bad in [
            "check-lane-".to_string(),
            "check-lane-7".into(),
            "--all".into(),
            format!("gate-{id}"),
            format!("{a} -A"),
            a.to_uppercase(),
            format!("{JOB_PREFIX}{}", uuid::Uuid::new_v4()),
        ] {
            assert!(!is_job_name(&bad), "{bad:?}");
        }
    }

    /// What a seat's request becomes (item 7bfa8db1): the very Job `boss
    /// check` makes from main's definition, told apart by its name, its
    /// branch, its crates and its run alone; and a Job that outlives the
    /// time in which its request may still be answered.
    #[test]
    fn a_request_names_a_job_of_this_lane_that_outlives_it() {
        use boss_jobs::check_request::{GOOD_FOR, Request};
        let request = Request {
            check: Check::Tests,
            schema: 1,
            id: uuid::Uuid::new_v4(),
            asked_by: "agent-codex".into(),
            run: uuid::Uuid::new_v4(),
            branch: "feat/x".into(),
            head: "14be611b5b7f262e11b19a053c111fd20885add9".into(),
        };
        let name = request.job_name();
        assert!(is_job_name(&name), "`boss check --job {name}` reads it");
        let run = request.run.to_string();
        let ask = Ask {
            branch: &request.branch,
            check: Check::Tests,
            crates: &crates(&["boss-jobs"]),
            run: Some(&run),
        };
        let job = render(TEMPLATE, &SCRIPTS, &ask, &lane(), &images()).expect("renders");
        let job: Value = yaml_serde::from_str(&named(&job, &name).expect("named")).expect("YAML");
        assert_eq!(job["metadata"]["name"], json!(name));
        // What the planner holds a Job it finds by name to.
        assert_eq!(annotation(&job, RUN_ANNOTATION), Some(run.as_str()));
        assert_eq!(annotation(&job, BRANCH_ANNOTATION), Some("feat/x"));
        let kept = job["spec"]["ttlSecondsAfterFinished"]
            .as_i64()
            .expect("a TTL");
        assert!(GOOD_FOR.num_seconds() < kept, "{GOOD_FOR} against {kept}s");
    }

    /// The rendered Job as the cluster reads it: parsed, never grepped.
    fn rendered(node: &str) -> Value {
        let ask = Ask {
            branch: "feat/x",
            check: Check::Tests,
            crates: &crates(&["boss-cli"]),
            run: None,
        };
        let lane = Lane {
            version: 1,
            node: node.into(),
            millis: 5000,
            budget: None,
        };
        let job = render(TEMPLATE, &SCRIPTS, &ask, &lane, &images()).expect("renders");
        yaml_serde::from_str(&job).expect("the rendered Job is YAML")
    }

    /// Every container of the rendered Job, `(is an init container, it)`.
    fn containers(job: &Value) -> Vec<(bool, &Value)> {
        let of = |key: &str| {
            job.pointer(&format!("/spec/template/spec/{key}"))
                .and_then(Value::as_array)
                .expect("a list of containers")
        };
        let init = of("initContainers").iter().map(|c| (true, c));
        init.chain(of("containers").iter().map(|c| (false, c)))
            .collect()
    }

    /// The scheduler's rule for a REQUIRED pod anti-affinity term, on the
    /// shape this Job's pods may use: may `pod` be bound to `node` while
    /// `seated` (each a Job and its node) have pods that have not ended?
    /// A term holds in both directions, whichever pod came first.
    fn placeable(pod: &Value, node: &Value, seated: &[(&Value, &Value)]) -> bool {
        let keeps_away = |holder: &Value, other: &Value, other_node: &Value, mine: &Value| {
            let terms = holder.pointer(
                "/spec/template/spec/affinity/podAntiAffinity/requiredDuringSchedulingIgnoredDuringExecution",
            );
            terms.and_then(Value::as_array).is_some_and(|terms| {
                terms.iter().any(|term| {
                    let wanted = term["labelSelector"]["matchLabels"]
                        .as_object()
                        .expect("matchLabels");
                    let labels = &other["spec"]["template"]["metadata"]["labels"];
                    let zone = term["topologyKey"].as_str().expect("a topologyKey");
                    wanted.iter().all(|(k, v)| labels.get(k) == Some(v))
                        && mine.get(zone).is_some()
                        && mine.get(zone) == other_node.get(zone)
                })
            })
        };
        !seated
            .iter()
            .any(|(s, on)| keeps_away(pod, s, on, node) || keeps_away(s, pod, node, on))
    }

    /// Review 5857fe89 F1: the last ended Job expires between two reads of
    /// the lane, so both launchers read it free and the API server accepts
    /// both Jobs. One pod of the two may hold the cores, whatever either
    /// launcher read: the seat is the pods' own rule.
    #[test]
    fn two_checks_admitted_either_side_of_an_expiry_have_one_seat() {
        let before = json!({"items": [check_job("check-lane-9", over("Complete"))]});
        let after = json!({"items": []});
        for read in [&before, &after] {
            lane_free(read).expect("each launcher reads the lane free");
        }

        let w4 = json!({"kubernetes.io/hostname": "w-4", "kubernetes.io/os": "linux"});
        let w1 = json!({"kubernetes.io/hostname": "w-1", "kubernetes.io/os": "linux"});
        let (a, b) = (rendered("w-4"), rendered("w-4"));
        assert!(placeable(&a, &w4, &[]), "an empty lane seats a check");
        assert!(
            !placeable(&b, &w4, &[(&a, &w4)]),
            "both checks hold the row's whole allocation at once"
        );
        // The row moved to another host while a check was on the old one.
        assert!(
            !placeable(&rendered("w-1"), &w1, &[(&a, &w4)]),
            "one seat for the lane, not one per host"
        );
        // The holder ended, however it ended: nothing is left to release.
        assert!(placeable(&b, &w4, &[]), "a dead holder keeps no seat");
    }

    /// Review 5857fe89 F2 (standing policy L4): the container that runs
    /// the branch's code holds no credential, and only one container does.
    /// Read off the parsed Job, so a mount added in any spelling is seen.
    #[test]
    fn the_container_that_runs_branch_code_holds_no_credential() {
        let job = rendered("w-4");
        let spec = &job["spec"]["template"]["spec"];
        let secret: Vec<&str> = spec["volumes"]
            .as_array()
            .expect("volumes")
            .iter()
            .filter(|v| v.get("emptyDir").is_none() && v.get("configMap").is_none())
            .map(|v| v["name"].as_str().expect("a name"))
            .collect();
        assert_eq!(secret, ["forge-token"], "the pod's one credential");

        let mounts = |c: &Value| -> Vec<String> {
            let all = c["volumeMounts"].as_array().cloned().unwrap_or_default();
            let name = |m: &Value| m["name"].as_str().expect("a name").to_string();
            all.iter().map(name).collect()
        };
        // What a container runs, its comments aside.
        let runs_cargo = |c: &Value| {
            let script = c["args"][0].as_str().unwrap_or_default();
            script
                .lines()
                .any(|l| !l.trim_start().starts_with('#') && l.contains("cargo "))
        };
        let (mut holders, mut testers) = (Vec::new(), Vec::new());
        for (init, c) in containers(&job) {
            let name = c["name"].as_str().expect("a name");
            assert!(c.get("envFrom").is_none(), "{name} inherits an environment");
            for e in c["env"].as_array().cloned().unwrap_or_default() {
                let from = e.get("valueFrom");
                assert!(
                    from.is_none_or(|f| f.get("fieldRef").is_some()),
                    "{name} takes {e} from a secret or a config"
                );
            }
            if mounts(c).iter().any(|m| m == "forge-token") {
                holders.push((init, name, c));
            }
            if runs_cargo(c) {
                assert_eq!(mounts(c), ["work"], "{name} runs the branch's code");
                testers.push(name);
            }
        }
        let [(true, "fetch", fetch)] = holders.as_slice() else {
            let names: Vec<&str> = holders.iter().map(|(_, n, _)| *n).collect();
            panic!("the credential's one holder is the fetch stage, not {names:?}");
        };
        // An init container that is no sidecar has ENDED before the check
        // starts, and nothing in the pod can look into another container.
        assert!(fetch.get("restartPolicy").is_none(), "fetch must end");
        assert_eq!(testers, ["check"], "where the branch's code runs");
        assert!(spec.get("shareProcessNamespace").is_none());
        assert_eq!(spec["automountServiceAccountToken"], json!(false));
    }

    /// One command in `dir`, with nothing inherited but PATH: a container
    /// inherits nothing either.
    fn bare(program: &str, dir: &std::path::Path) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var("PATH").expect("a PATH"))
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        cmd
    }

    const TOKEN: &str = "not-a-real-token-5857fe89";

    /// A scratch pod: the fake credential and the declared forge, each
    /// where the fetch stage is told to read it, and the shared volume.
    struct Pod {
        dir: std::path::PathBuf,
    }

    impl Pod {
        fn new(name: &str, forge: &str) -> Self {
            let dir = boss_testing::scratch_dir(name);
            for sub in ["work", "bin"] {
                std::fs::create_dir_all(dir.join(sub)).expect("a directory");
            }
            std::fs::write(dir.join("token"), format!("{TOKEN}\n")).expect("token");
            std::fs::write(dir.join("forge"), format!("{forge}\n")).expect("forge");
            Self { dir }
        }

        /// Run the trusted stage; it exits 0 on a refusal too.
        fn fetch(&self, branch: &str) -> Value {
            self.fetch_for(branch, "tests")
        }

        /// The same, for the check `kind`.
        fn fetch_for(&self, branch: &str, kind: &str) -> Value {
            let (handed, said) = self.fetch_said(branch, kind, &[]);
            assert!(!said.contains(TOKEN), "the log holds the credential");
            handed
        }

        /// The same, and what it printed, with `env` as well. A `git` in
        /// bin/ stands in for the real one.
        fn fetch_said(&self, branch: &str, kind: &str, env: &[(&str, &str)]) -> (Value, String) {
            let path = std::env::var("PATH").expect("a PATH");
            let out = bare("bash", &self.dir)
                .args(["-c", FETCHER])
                .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
                .envs(env.iter().copied())
                .env("CHECK_BRANCH", branch)
                .env("CHECK_KIND", kind)
                .env("CHECK_WORK", self.dir.join("work"))
                .env("CHECK_FORGE_TOKEN", self.dir.join("token"))
                .env("CHECK_FORGE_REPOSITORY", self.dir.join("forge"))
                .output()
                .expect("bash runs");
            let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{said}");
            let handed = std::fs::read(self.dir.join("work/source.json")).expect("a handover");
            let handed = serde_json::from_slice(&handed).expect("the handover is JSON");
            (handed, said.into_owned())
        }

        /// A `git` for the fetch stage that runs `lines`, shell, where git
        /// is asked for `step`, and is the real git for everything else.
        fn git_at(&self, step: &str, lines: &str) {
            boss_testing::write_exec(
                &self.dir.join("bin/git"),
                &format!(
                    "#!/bin/bash\nPATH=${{PATH#*:}}\n\
                     for a in \"$@\"; do\n\
                     if [ \"$a\" = {step} ]; then\n{lines}\nfi\n\
                     done\nexec git \"$@\"\n"
                ),
            );
        }

        /// Run the branch's stage over what fetch left, with a `cargo` that
        /// prints its environment: its exit, its log, and what cargo saw.
        fn check(&self, branch: &str, cargo_exit: i32) -> (Option<i32>, String, String) {
            self.check_while(branch, cargo_exit, "")
        }

        /// The same, with a `cargo` that also runs `work`, shell lines.
        fn check_while(
            &self,
            branch: &str,
            cargo_exit: i32,
            work: &str,
        ) -> (Option<i32>, String, String) {
            let saw = self.dir.join("saw");
            boss_testing::write_exec(
                &self.dir.join("bin/cargo"),
                &format!(
                    "#!/bin/sh\n{{ env; echo \"args=$*\"; git rev-parse HEAD; }} > '{}'\n\
                     {work}\n\
                     echo 'test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured'\n\
                     exit {cargo_exit}\n",
                    saw.display()
                ),
            );
            self.runs(branch, "tests", "boss-cli boss-jobs", &saw)
        }

        /// The branch's stage for the check `kind`, whose program is there.
        fn runs(
            &self,
            branch: &str,
            kind: &str,
            crates: &str,
            saw: &std::path::Path,
        ) -> (Option<i32>, String, String) {
            let db = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
            let path = std::env::var("PATH").expect("a PATH");
            let out = bare("bash", &self.dir)
                .args(["-c", RUNNER])
                .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
                .env("CHECK_BRANCH", branch)
                .env("CHECK_KIND", kind)
                .env("CHECK_CRATES", crates)
                .env("CHECK_WORK", self.dir.join("work"))
                .env("CHECK_DISK_EVERY", "1")
                .env("CHECK_CGROUP", self.dir.join("cgroup"))
                .env(
                    "CHECK_DB_PORT",
                    db.local_addr().expect("bound").port().to_string(),
                )
                .output()
                .expect("bash runs");
            // Both streams, as the pod's log has them.
            let log = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            (
                out.status.code(),
                log.into_owned(),
                std::fs::read_to_string(saw).unwrap_or_default(),
            )
        }

        /// A pre-flight of feat/x whose `infra/gate.sh` runs `gate`, shell
        /// lines: its exit, its log and its receipt.
        fn pre_flight(&self, gate: &str) -> (Option<i32>, String, Value) {
            let work = self.dir.join("work/src/infra");
            std::fs::create_dir_all(&work).expect("infra");
            // mode-bits-ok: run.sh only ever runs it as `bash infra/gate.sh`
            std::fs::write(work.join("gate.sh"), format!("{gate}\n")).expect("gate.sh");
            let saw = self.dir.join("saw");
            let (exit, log, _) = self.runs("feat/x", "pre-flight", "", &saw);
            let receipt = parse_receipt(&log).expect("reads").expect("a receipt");
            (exit, log, receipt)
        }

        /// What the kernel's memory files say to the next check.
        fn memory(&self, files: &[(&str, &str)]) {
            let dir = self.dir.join("cgroup");
            std::fs::create_dir_all(&dir).expect("cgroup");
            for (name, text) in files {
                std::fs::write(dir.join(name), text).expect("a memory file");
            }
        }

        /// Every file on the shared volume that holds the credential.
        fn leaks(&self) -> Vec<String> {
            let out = bare("grep", &self.dir)
                .args(["-rlaF", TOKEN, "work"])
                .output()
                .expect("grep runs");
            assert_ne!(out.status.code(), Some(2), "grep could not read the volume");
            let found = String::from_utf8_lossy(&out.stdout).into_owned();
            found.lines().map(str::to_string).collect()
        }
    }

    /// A forge with `main` and a branch one commit past it: its URL, the
    /// branch's head and main's.
    fn forge(name: &str) -> (String, String, String) {
        let dir = boss_testing::scratch_dir(name);
        let git = |args: &[&str]| -> String {
            let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
            let out = bare("git", &dir).args(who).args(args).output();
            let out = out.expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "main"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "feat/x"]);
        std::fs::write(dir.join("branch.txt"), "the branch's\n").expect("a file");
        git(&["add", "branch.txt"]);
        git(&["commit", "-q", "-m", "branch"]);
        let head = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        (format!("file://{}", dir.display()), head, base)
    }

    /// The two lines gate.sh ends a pre-flight that passed on.
    const CLEAN: &str = "pre-flight: clean; the gate still runs clippy on dependent crates and the other tree-wide pins.";
    const CLEAN_END: &str =
        "pre-flight: the build and the test suites are still unproven \u{2014} this is NOT a gate.";
    /// And one that failed, once every check has run.
    const RED: &str = "pre-flight: 2 check(s) failed: fmt clippy";
    const RED_END: &str = "pre-flight: fix these before spending a gate on them.";

    /// The text of infra/gate.sh, read as the test runs: rustc in the image
    /// has no gate.sh to compile in.
    fn gate_sh() -> String {
        let gate = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../infra/gate.sh");
        std::fs::read_to_string(gate).expect("gate.sh")
    }

    /// Every way the `--lint` branch of gate.sh stops, in gate.sh's own
    /// lines: the setup steps that give up, each `{ echo ...; exit 1; }`,
    /// and what it prints before each `exit` of its own, with that exit.
    fn lint_endings() -> (Vec<String>, Vec<(String, i32)>) {
        let gate = gate_sh();
        let mut blocks = gate.split("\nif [ \"$LINT\" -eq 1 ]; then\n").skip(1);
        let lint = blocks.next().expect("gate.sh has a --lint branch");
        assert!(blocks.next().is_none(), "gate.sh has two --lint branches");
        let lint = lint.split("\nfi\n").next().expect("the branch closes");
        let lines: Vec<&str> = lint
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        let (mut gives_up, mut whole) = (vec![], vec![]);
        for (at, line) in lines.iter().enumerate() {
            if let Some(code) = line.strip_prefix("exit ") {
                let from = lines[..at]
                    .iter()
                    .rposition(|l| !l.starts_with("echo \"pre-flight: "))
                    .map_or(0, |other| other + 1);
                let code = code.parse().expect("a number");
                whole.push((lines[from..at].join("\n"), code));
            } else if line.contains("exit ") {
                let (_, gives) = line.split_once(" || ").expect("a step that gives up");
                assert!(
                    gives.starts_with("{ echo \"gate: ") && gives.ends_with(" >&2; exit 1; }"),
                    "gate.sh --lint stops in a way no case here runs: {line}"
                );
                gives_up.push(gives.to_string());
            }
        }
        (gives_up, whole)
    }

    /// The pre-flight as the Job carries it: told to both stages, naming no
    /// crate, and two jobs wide where the tests would have run four.
    #[test]
    fn a_pre_flight_job_says_so_and_builds_two_wide() {
        let of = |check, crates: &[String], millis| {
            let ask = Ask {
                branch: "feat/x",
                check,
                crates,
                run: None,
            };
            let lane = Lane { millis, ..lane() };
            render(TEMPLATE, &SCRIPTS, &ask, &lane, &images()).map(|job| {
                let job: Value = yaml_serde::from_str(&job).expect("a Job");
                let said = |container: &str, name: &str| {
                    let all = containers(&job);
                    let (_, c) = all.iter().find(|(_, c)| c["name"] == container).unwrap();
                    let env = c["env"].as_array().unwrap();
                    env.iter().find(|e| e["name"] == name).unwrap()["value"].clone()
                };
                assert_eq!(said("fetch", "CHECK_KIND"), json!(check.name()));
                assert_eq!(said("check", "CHECK_KIND"), json!(check.name()));
                (
                    said("check", "CARGO_BUILD_JOBS"),
                    said("check", "CHECK_CRATES"),
                )
            })
        };
        let one = crates(&["boss-cli"]);
        assert_eq!(
            of(Check::Tests, &one, 5000).unwrap(),
            (json!("4"), json!("boss-cli"))
        );
        assert_eq!(
            of(Check::PreFlight, &[], 5000).unwrap(),
            (json!("2"), json!(""))
        );
        assert_eq!(of(Check::PreFlight, &[], 2000).unwrap().0, json!("1"));
        // Each names crates exactly when it reads them.
        assert!(of(Check::Tests, &[], 5000).is_err());
        assert!(of(Check::PreFlight, &one, 5000).is_err());
    }

    /// A pre-flight is `infra/gate.sh --lint` and passes on two things: its
    /// exit 0 and the two lines gate.sh ends a whole one on.
    #[test]
    fn a_pre_flight_passes_only_whole() {
        let (url, head, _) = forge("check-preflight-forge");
        let pod = Pod::new("check-preflight-pod", &url);
        pod.fetch_for("feat/x", "pre-flight");
        let whole = format!(
            "echo \"args=$* target=$CARGO_TARGET_DIR db=$BOSS_TEST_POSTGRES_ADMIN_URL\"\n\
             echo 'test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured'\n\
             echo '{CLEAN}'; echo '{CLEAN_END}'"
        );
        let (exit, log, receipt) = pod.pre_flight(&whole);
        assert_eq!(exit, Some(0), "{log}");
        assert!(log.contains("args=--lint target="), "{log}");
        assert_eq!(receipt["check"], "pre-flight");
        assert_eq!(receipt["status"], "passed");
        assert_eq!(receipt["said"], CLEAN);
        assert_eq!(receipt["head"], json!(head));
        assert_eq!(receipt["crates"], json!([]));
        assert!(receipt["phases"]["pre-flight"].is_u64(), "{receipt}");
        assert!(settle("check-lane-7", true, "", &log).unwrap().passed);

        // The branch's own verdict, naming what failed.
        let red = format!("echo '{RED}' >&2; echo '{RED_END}' >&2; exit 1");
        let (exit, log, receipt) = pod.pre_flight(&red);
        assert_eq!((exit, &receipt["status"]), (Some(1), &json!("failed")));
        assert_eq!(receipt["said"], RED);
        assert!(!settle("check-lane-7", false, "", &log).unwrap().passed);

        assert!(receipt.get("failed_tests").is_none(), "{receipt}");

        std::fs::remove_file(pod.dir.join("work/src/infra/gate.sh")).unwrap();
        let (exit, log, _) = pod.runs("feat/x", "pre-flight", "", &pod.dir.join("saw"));
        assert_eq!(exit, Some(78), "{log}");
    }

    /// A red check names the tests that failed, once each and ten at most,
    /// in either check; one that passed names none, whatever it printed.
    #[test]
    fn a_red_check_names_the_tests_that_failed() {
        let (url, _, _) = forge("check-names-forge");
        let pod = Pod::new("check-names-pod", &url);
        let receipt = |log: &str| parse_receipt(log).expect("one receipt").expect("a receipt");
        let two = "echo 'test a::fine ... ok'\n\
                   echo 'test a::broke ... FAILED'\n\
                   echo 'test a::panics - should panic ... FAILED'\n\
                   echo 'test a::broke ... FAILED'\n\
                   echo '    test a::quoted ... FAILED'";
        let named = json!(["a::broke", "a::panics - should panic"]);

        pod.fetch_for("feat/x", "tests");
        let (exit, log, _) = pod.check_while("feat/x", 101, two);
        assert_eq!(exit, Some(101), "{log}");
        assert_eq!(receipt(&log)["failed_tests"], named, "{log}");
        let (exit, log, _) = pod.check_while("feat/x", 0, two);
        assert_eq!(exit, Some(0), "{log}");
        assert!(receipt(&log).get("failed_tests").is_none(), "{log}");
        let many = "for n in $(seq 1 12); do echo \"test a::t$n ... FAILED\"; done";
        let (_, log, _) = pod.check_while("feat/x", 101, many);
        let names = receipt(&log)["failed_tests"].clone();
        let names = names.as_array().expect("names");
        assert_eq!((names.len(), &names[9]), (10, &json!("a::t10")), "{log}");

        pod.fetch_for("feat/x", "pre-flight");
        let red = format!("{two}; echo '{RED}' >&2; echo '{RED_END}' >&2; exit 1");
        let (exit, log, receipt) = pod.pre_flight(&red);
        assert_eq!(exit, Some(1), "{log}");
        assert_eq!(receipt["failed_tests"], named, "{log}");
    }

    /// The names of the failed tests never cost the verdict: a receipt they
    /// would make longer than [`RECEIPT_MAX`] goes out without them.
    #[test]
    fn a_receipt_its_names_would_overfill_goes_out_without_them() {
        assert!(RUNNER.contains(&format!("\nRECEIPT_MAX={RECEIPT_MAX}\n")));
        let (url, _, _) = forge("check-fit-forge");
        let pod = Pod::new("check-fit-pod", &url);
        pod.fetch_for("feat/x", "tests");
        let printed = pod.dir.join("printed");
        // Ten names that add `extra` bytes to the receipt, in the control
        // character JSON writes as six.
        let red = |extra: usize| -> (usize, Vec<String>, Value) {
            let names: Vec<String> = (0..10)
                .map(|n| {
                    let plain = if n == 0 { extra % 60 } else { 0 };
                    format!("n{n}{}{}", "\u{1}".repeat(extra / 60), "a".repeat(plain))
                })
                .collect();
            let said: String = names
                .iter()
                .map(|name| format!("test {name} ... FAILED\n"))
                .collect();
            std::fs::write(&printed, said).expect("what cargo prints");
            let work = format!("cat '{}'", printed.display());
            let (exit, log, _) = pod.check_while("feat/x", 101, &work);
            assert_eq!(exit, Some(101), "{log}");
            let settled = settle("check-lane-7", false, "", &log).expect("a verdict");
            assert!(!settled.passed, "{log}");
            let mut receipt = parse_receipt(&log).expect("read").expect("a receipt");
            let named = receipt.get("failed_tests").cloned();
            receipt["failed_tests"] = json!(names);
            let whole = receipt.to_string().len();
            assert_eq!(
                named.is_some(),
                whole <= RECEIPT_MAX,
                "{whole} bytes: {log}"
            );
            (whole, names, named.unwrap_or_default())
        };
        let (short, names, named) = red(0);
        assert_eq!(named, json!(names));
        // The byte itself, and far enough each side that a check which took
        // a second longer lands where it is meant to.
        for (past, fits) in [
            (-16_isize, Some(true)),
            (0, None),
            (1, None),
            (16, Some(false)),
        ] {
            let extra = (RECEIPT_MAX - short)
                .checked_add_signed(past)
                .expect("room");
            let (whole, _, named) = red(extra);
            assert!(
                whole.abs_diff(short + extra) < 8,
                "{whole} for {short} + {extra}"
            );
            if let Some(fits) = fits {
                assert_eq!(!named.is_null(), fits, "{whole} bytes");
            }
        }
    }

    /// Naming ten tests takes the memory of ten names, however many failed.
    #[test]
    fn a_long_log_of_failures_is_not_held_in_memory() {
        let dir = boss_testing::scratch_dir("check-many-failures");
        let start = RUNNER
            .find("\nfailed_names() {\n")
            .expect("the reader of names");
        let reader = &RUNNER[start..];
        let reader = &reader[..reader.find("\n}\n").expect("it closes") + 3];
        let far = "x".repeat(230);
        let log: String = (0..100_000)
            .map(|n| format!("test t{n}::{far} ... FAILED\n"))
            .collect();
        std::fs::write(dir.join("test.log"), log).expect("the log");
        // 10 MiB of data for each program; the names alone are 23.
        let out = bare("bash", &dir)
            .args([
                "-c",
                &format!("set -o pipefail; ulimit -d 10240; LOG=test.log{reader}failed_names"),
            ])
            .output()
            .expect("bash runs");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        let named = String::from_utf8_lossy(&out.stdout);
        let named: Vec<&str> = named.lines().collect();
        assert_eq!(named.len(), 10, "{said}");
        assert!(
            named[9].starts_with("t9::x") && named[9].len() == 200,
            "{named:?}"
        );
    }

    /// Each whole ending of gate.sh is believed as gate.sh prints it, and
    /// only its own: a check inside the run may have printed another's (the
    /// pins run gate.sh against trees of their own).
    #[test]
    fn a_pre_flight_is_judged_on_its_own_ending() {
        let (url, _, _) = forge("check-ending-forge");
        let pod = Pod::new("check-ending-pod", &url);
        pod.fetch_for("feat/x", "pre-flight");
        let (_, whole) = lint_endings();
        let exits: Vec<i32> = whole.iter().map(|(_, exit)| *exit).collect();
        assert_eq!(exits, [1, 1, 0], "an early red, a late red and a clean");
        for (earlier, _) in &whole {
            for (ending, exit) in &whole {
                let gate = format!(
                    "FAILED=(build)\n{earlier}\nFAILED=(fmt clippy)\n{ending}\nexit {exit}"
                );
                let (got, log, receipt) = pod.pre_flight(&gate);
                assert_eq!(got, Some(*exit), "{gate}: {log}");
                let (status, said) = match exit {
                    0 => ("passed", CLEAN),
                    _ => ("failed", RED),
                };
                assert_eq!(receipt["status"], status, "{gate}: {receipt}");
                assert_eq!(receipt["said"], said, "{gate}: {receipt}");
            }
        }
    }

    /// Review c138cc60 F1: a red summary from inside the run, then a setup
    /// step that gave up with the same exit 1, was recorded as the branch's
    /// red. Whatever was printed on the way, a run that did not end on its
    /// own verdict judged nothing.
    #[test]
    fn a_pre_flight_that_stopped_short_judged_nothing() {
        let (url, _, _) = forge("check-short-forge");
        let pod = Pod::new("check-short-pod", &url);
        pod.fetch_for("feat/x", "pre-flight");
        let refused = |gate: &str, says: &str| {
            let (exit, log, receipt) = pod.pre_flight(gate);
            assert_eq!(exit, Some(78), "{gate}: {log}");
            assert_eq!(receipt["status"], "refused", "{gate}: {receipt}");
            assert_eq!(receipt["check"], "pre-flight");
            assert_eq!(receipt["said"], Value::Null, "{gate}: {receipt}");
            let why = receipt["reason"].as_str().unwrap();
            assert!(why.contains(says), "{gate}: {why}");
        };
        let (gives_up, whole) = lint_endings();
        assert!(gives_up.len() >= 6, "{gives_up:?}");
        // gate.sh's own exit 1 that is no verdict, alone and after each.
        for step in &gives_up {
            let said = step.split('"').nth(1).expect("its words");
            refused(step, said);
            for (earlier, _) in &whole {
                refused(&format!("FAILED=(fmt)\n{earlier}\n{step}"), said);
            }
        }
        // Its refusals, exit 2, each in words gate.sh holds.
        let gate = gate_sh();
        for says in [
            "GB free, need ",
            "gate: could not read free space for every volume this run writes",
            "gate: the disk floor is not a whole number",
            "gate: could not make a file to keep a lint's stderr",
            "gate: unread integration packaging",
            "gate: the tree holds untracked files the lints cannot see.",
            "gate: cannot tell which files are untracked",
            "gate.sh: infra/lint/lib/git-answer.sh could not be read",
            "gate.sh: refusing \u{2014} this script checks the tree it lives in",
        ] {
            assert!(gate.contains(says), "gate.sh no longer says: {says}");
            let line = match says {
                "GB free, need " => {
                    "gate: 3GB free, need 12GB. Refusing to continue before 'clippy'."
                }
                says => says,
            };
            for (earlier, _) in &whole {
                let gate = format!("FAILED=(fmt)\n{earlier}\necho \"{line}\" >&2; exit 2");
                refused(&gate, line);
            }
        }
        let red = format!("echo '{RED}'; echo '{RED_END}'");
        let clean = format!("echo '{CLEAN}'; echo '{CLEAN_END}'");
        for (gate, says) in [
            // A verdict's lines with an exit that is not its own: a refusal,
            // a kill, a timeout, or the other verdict's.
            (format!("{red}; exit 2"), "exited 2 without"),
            (format!("{red}; exit 0"), "exited 0 without"),
            (format!("{red}; exit 124"), "exited 124 without"),
            (format!("{red}; kill -9 $$"), "exited 137 without"),
            (format!("{red}; kill -15 $$"), "exited 143 without"),
            (format!("{clean}; exit 1"), "exited 1 without"),
            (format!("{clean}; exit 2"), "exited 2 without"),
            (format!("{clean}; kill -9 $$"), "exited 137 without"),
            // bash gave up on the script itself.
            (
                format!("{red}; set -u; echo \"$unset_name\""),
                "infra/gate.sh: line 1: unset_name",
            ),
            // The output stopped before the verdict's last line was whole.
            (format!("echo '{RED}'; exit 1"), "exited 1 without"),
            (
                format!("echo '{RED}'; printf 'pre-flight: fix these bef'; exit 1"),
                "exited 1 without",
            ),
            (
                format!(
                    "echo '{RED}'; echo 'pre-flight: stopped after fmt and the lint roster \u{2014} clippy, the'; exit 1"
                ),
                "exited 1 without",
            ),
            (format!("echo '{CLEAN}'"), "exited 0 without"),
            // The verdict's lines apart, the wrong way round, or not last.
            (
                format!("echo '{CLEAN}'; echo; echo '{CLEAN_END}'"),
                "exited 0 without",
            ),
            (
                format!("echo '{CLEAN_END}'; echo '{CLEAN}'"),
                "exited 0 without",
            ),
            (format!("{red}; echo more; exit 1"), "exited 1 without"),
            (format!("{clean}; echo more"), "exited 0 without"),
            // One verdict's first line on the other's last, or no failure.
            (
                format!("echo '{RED}'; echo '{CLEAN_END}'; exit 1"),
                "exited 1 without",
            ),
            (
                format!("echo '{CLEAN}'; echo '{RED_END}'"),
                "exited 0 without",
            ),
            (
                format!("echo 'pre-flight: 0 check(s) failed: fmt'; echo '{RED_END}'; exit 1"),
                "exited 1 without",
            ),
            (
                format!("echo 'pre-flight: 2 check(s) failed: '; echo '{RED_END}'; exit 1"),
                "exited 1 without",
            ),
            // A `--quick` run's endings, and no ending at all.
            (
                format!("echo 'pre-flight: clean except 1 lint(s)'; echo '{CLEAN_END}'"),
                "exited 0 without",
            ),
            (
                format!("echo 'pre-flight: clean \u{2014} no build ran'; echo '{CLEAN_END}'"),
                "exited 0 without",
            ),
            ("exit 0".to_string(), "exited 0 without"),
            ("exit 1".to_string(), "exited 1 without"),
        ] {
            refused(&gate, says);
        }
        // Bytes that are no text do not hide the reason.
        refused(
            &format!("{red}; printf 'a\\0b\\n'; echo 'gate: cannot derive'; exit 1"),
            "gate: cannot derive",
        );
        // The last words lost on the way to the log, as a full volume loses
        // them: what is left ends on the earlier red.
        boss_testing::write_exec(
            &pod.dir.join("bin/tee"),
            "#!/bin/sh\nhead -n 2 > \"$1\"\ncat > /dev/null\nexit 1\n",
        );
        refused(
            &format!("{red}; echo 'gate: cannot resolve integration pin membership'; exit 1"),
            "tee exited 1",
        );
    }

    /// A check nobody named is not taken for the one there was.
    #[test]
    fn a_kind_the_lane_does_not_know_runs_nothing() {
        let (url, _, _) = forge("check-kind-forge");
        let pod = Pod::new("check-kind-pod", &url);
        let handed = pod.fetch_for("feat/x", "clippy");
        assert!(
            handed["reason"].as_str().unwrap().contains("clippy"),
            "{handed}"
        );
        pod.fetch("feat/x");
        let saw = pod.dir.join("saw");
        for kind in ["clippy", ""] {
            let (exit, log, saw) = pod.runs("feat/x", kind, "boss-cli", &saw);
            assert_eq!((exit, &*saw), (Some(78), ""), "{kind:?}: {log}");
        }
        let (exit, log, _) = pod.runs("feat/x", "tests", "", &saw);
        assert_eq!(exit, Some(78), "tests of no crate: {log}");
    }

    /// The most memory the check held, read off the kernel, and why not when
    /// it could not be: never a number nobody read.
    #[test]
    fn the_receipt_says_its_peak_memory_or_that_it_was_not_read() {
        let (url, _, _) = forge("check-memory-forge");
        let pod = Pod::new("check-memory-pod", &url);
        pod.fetch_for("feat/x", "pre-flight");
        let gate = format!("sleep 2; echo '{CLEAN}'; echo '{CLEAN_END}'");
        let (_, log, receipt) = pod.pre_flight(&gate);
        assert_eq!(receipt["memory_peak_mib"], Value::Null, "{receipt}");
        assert_eq!(receipt["memory_anon_peak_mib"], Value::Null);
        assert!(log.contains("peak memory was not read"), "{log}");

        pod.memory(&[
            ("memory.peak", "8589934592\n"),
            (
                "memory.stat",
                "anon 5368709120\nfile 7\nanon_thp 9999999999999\n",
            ),
        ]);
        let (_, log, receipt) = pod.pre_flight(&gate);
        assert_eq!(receipt["memory_peak_mib"], 8192, "{receipt}");
        assert_eq!(receipt["memory_anon_peak_mib"], 5120, "{receipt}");
        assert!(!log.contains("peak memory was not read"), "{log}");

        for bad in ["max\n", "", "-1\n", "12 34\n", "99999999999999999999999\n"] {
            pod.memory(&[("memory.peak", bad), ("memory.stat", bad)]);
            let (exit, _, receipt) = pod.pre_flight(&gate);
            assert_eq!(exit, Some(0));
            assert_eq!(receipt["memory_peak_mib"], Value::Null, "{bad:?}");
            assert_eq!(receipt["memory_anon_peak_mib"], Value::Null, "{bad:?}");
        }
        // The tests' receipt says it too.
        pod.memory(&[("memory.peak", "1048576\n")]);
        let (_, log, _) = pod.check("feat/x", 0);
        let receipt = parse_receipt(&log).unwrap().unwrap();
        assert_eq!(receipt["memory_peak_mib"], 1);
        assert_eq!(receipt["check"], "tests");
    }

    /// Review 5857fe89 F2, run rather than read: the trusted stage leaves
    /// the pinned checkout and nothing that holds the credential, and the
    /// branch's stage makes its receipt from that alone.
    #[test]
    fn the_fetch_stage_hands_over_no_credential() {
        let (url, head, base) = forge("check-fetch-forge");
        let pod = Pod::new("check-fetch-pod", &url);
        let handed = pod.fetch("feat/x");
        assert_eq!(handed["reason"], "", "{handed}");
        assert_eq!(
            (&handed["head"], &handed["base"]),
            (&json!(head), &json!(base))
        );
        assert_eq!(pod.leaks(), Vec::<String>::new());
        let config = std::fs::read_to_string(pod.dir.join("work/src/.git/config")).expect("config");
        assert!(!config.contains("credential"), "{config}");

        let (exit, log, saw) = pod.check("feat/x", 0);
        assert_eq!(exit, Some(0), "{log}");
        assert!(
            saw.contains(&head),
            "the pinned head is what is tested: {saw}"
        );
        assert!(saw.contains("args=test -p boss-cli -p boss-jobs"), "{saw}");
        for trace in [TOKEN, "FORGE", "GIT_CONFIG_PARAMETERS", "credential"] {
            assert!(!saw.contains(trace), "{trace} reached the branch: {saw}");
        }
        let pass = settle("check-lane-7", true, "", &log).expect("both say passed");
        assert!(pass.passed);
        assert_eq!(pass.receipt["head"], json!(head));
        assert_eq!(pass.receipt["base"], json!(base));
        assert_eq!(pass.receipt["tests"]["passed"], 2);

        let (exit, log, _) = pod.check("feat/x", 101);
        assert_eq!(exit, Some(101));
        assert!(
            !settle("check-lane-7", false, "", &log)
                .expect("agree")
                .passed
        );
    }

    /// The lane fits its volume and says what it used (backlog 9161d217).
    /// `boss check main -p boss-jobs` was evicted at 60 GiB after 77
    /// minutes: cargo's incremental files, which a one-shot build never
    /// reads, and every crate's line tables, copied into each of 284 test
    /// binaries. The receipt carries the PEAK, so a file deleted
    /// before the end still counts, and the log shows it growing.
    #[test]
    fn the_check_leaves_out_what_filled_its_volume_and_says_its_peak() {
        let (url, _, _) = forge("check-disk-forge");
        let pod = Pod::new("check-disk-pod", &url);
        pod.fetch("feat/x");
        let (exit, log, saw) = pod.check_while(
            "feat/x",
            0,
            "mkdir -p \"$CARGO_TARGET_DIR\"\n\
             head -c 33554432 /dev/zero > \"$CARGO_TARGET_DIR/big\"\n\
             sleep 4\n\
             rm \"$CARGO_TARGET_DIR/big\"",
        );
        assert_eq!(exit, Some(0), "{log}");
        assert!(saw.contains("CARGO_INCREMENTAL=0\n"), "{saw}");
        assert!(saw.contains("CARGO_PROFILE_DEV_DEBUG=0\n"), "{saw}");
        let receipt = parse_receipt(&log).expect("reads").expect("a receipt");
        let peak = receipt["disk_peak_mib"].as_u64().expect("a peak");
        assert!((32..1024).contains(&peak), "{receipt}");
        assert!(log.contains("check-lane: work volume "), "{log}");
    }

    /// Builders push `check/<run>`, and the lane keeps the branch as
    /// origin/check: git, asked for both, refused every real check
    /// (backlog 87986fe5).
    #[test]
    fn a_branch_under_check_is_fetched() {
        let (url, head, base) = forge("check-prefix-forge");
        let dir = std::path::Path::new(url.trim_start_matches("file://"));
        let made = bare("git", dir)
            .args(["update-ref", "refs/heads/check/8f078e50", &head])
            .status();
        assert!(made.expect("git runs").success());
        for kind in ["tests", "pre-flight"] {
            let handed = Pod::new(&format!("check-prefix-pod-{kind}"), &url)
                .fetch_for("check/8f078e50", kind);
            assert_eq!(handed["reason"], "", "{handed}");
            assert_eq!(
                (&handed["head"], &handed["base"]),
                (&json!(head), &json!(base))
            );
        }
    }

    /// Nothing git prints leaves the fetch stage (review 860c4f48 F1). It
    /// used to go out with the credential masked, and the mask was a second
    /// read of a file that rotates: git's words with the first value in them
    /// passed it. Here git prints the value it was given, on both streams,
    /// at each step the stage asks it for, and the file is then as it was,
    /// rotated, gone, or not to be read.
    #[test]
    fn nothing_git_prints_leaves_the_fetch_stage() {
        let (url, head, base) = forge("check-words-forge");
        let asked = "could not fetch refs/heads/main and refs/heads/feat/x from the forge";
        let steps = [
            ("init", "could not initialise"),
            ("remote", "could not initialise"),
            ("fetch", asked),
            ("rev-parse", "refs/heads/feat/x but it is not a commit"),
            ("merge-base", "shares no history with main"),
            ("checkout", "could not check out"),
        ];
        let files = [
            ("unchanged", ":"),
            ("rotated", "echo not-a-real-token-rotated > \"$t\""),
            ("missing", "rm -f \"$t\""),
            ("unreadable", "chmod 0 \"$t\""),
            ("a directory", "rm -f \"$t\" && mkdir \"$t\""),
        ];
        let mut wrong = vec![];
        for (step, says) in steps {
            for (n, (file, change)) in files.into_iter().enumerate() {
                // Refused, and then let through with the same words.
                for exit in [Some(3), None] {
                    let how = if exit.is_some() { "refused" } else { "warned" };
                    let pod = Pod::new(&format!("check-words-pod-{step}-{n}-{how}"), &url);
                    let then = exit.map_or(String::new(), |code| format!("exit {code}"));
                    pod.git_at(
                        step,
                        &format!(
                            "t='{}'\n\
                             said=\"fatal: unable to access 'http://u:$(cat \"$t\")@forge/': odd\"\n\
                             echo \"$said\"; echo \"$said\" >&2\n{change}\n{then}",
                            pod.dir.join("token").display()
                        ),
                    );
                    let case = format!("{step} {how}, the file {file}");
                    let (handed, said) = pod.fetch_said("feat/x", "tests", &[]);
                    let (code, log, _) = pod.check("feat/x", 0);
                    for (out, text) in [
                        ("the fetch log", &said),
                        ("the handover", &handed.to_string()),
                        ("the check's log and receipt", &log),
                        ("the volume", &pod.leaks().join(" ")),
                    ] {
                        let held = text.contains(TOKEN) || text.contains("unable to access");
                        if held || (out == "the volume" && !text.is_empty()) {
                            wrong.push(format!("{case}: {out} has git's words"));
                        }
                    }
                    let reason = handed["reason"].as_str().expect("a reason");
                    // Words where a sha belongs are no sha, whatever git's exit.
                    let shaless = ["rev-parse", "merge-base"].contains(&step);
                    if exit.is_some() || shaless {
                        let exited = format!("exited {}", exit.unwrap_or(0));
                        let told = reason.contains(says) && reason.contains(&exited);
                        if !told || handed["stage"] != "fetch" || code != Some(78) {
                            wrong.push(format!("{case}: the refusal says {handed}"));
                        }
                    } else if (&handed["head"], &handed["base"]) != (&json!(head), &json!(base)) {
                        wrong.push(format!("{case}: not fetched: {handed}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// A shell and a git can each be told by the environment to write down
    /// what they do, and both would write the credential.
    #[test]
    fn the_fetch_stage_leaves_no_trace() {
        let (url, _, _) = forge("check-trace-forge");
        let pod = Pod::new("check-trace-pod", &url);
        pod.git_at("fetch", &format!("echo 'fatal: {TOKEN}' >&2"));
        let file = pod.dir.join("work/trace");
        let file = file.to_str().expect("a path");
        let traces = [
            ("SHELLOPTS", "xtrace"),
            ("GIT_TRACE", file),
            ("GIT_TRACE2_EVENT", file),
            ("GIT_TRACE_CURL", file),
            ("GIT_TRACE_REDACT", "0"),
        ];
        let (handed, said) = pod.fetch_said("feat/x", "tests", &traces);
        assert_eq!(handed["reason"], "", "{handed}");
        assert!(!said.contains(TOKEN), "the shell's trace holds it");
        assert!(!std::path::Path::new(file).exists(), "git wrote a trace");
        assert_eq!(pod.leaks(), Vec::<String>::new());
    }

    /// The refusal still says why, in words of the lane's own: git's are
    /// read to choose one, and the shapes they come in are git's and curl's.
    #[test]
    fn a_refused_fetch_says_which_known_reason_it_was() {
        let (url, head, _) = forge("check-why-forge");
        let dir = std::path::Path::new(url.trim_start_matches("file://"));
        let made = bare("git", dir)
            .args(["update-ref", "refs/heads/check/8f078e50", &head])
            .status();
        assert!(made.expect("git runs").success());
        let dark = boss_testing::dark_port();
        let closed = format!("{}/o/r.git", dark.base);
        // The real git, with `lines` run first at its fetch.
        let old = "for w in \"$@\"; do shift; [ \"$w\" = --refmap= ] || set -- \"$@\" \"$w\"; done";
        let says = |words: &str| format!("echo \"{words}\" >&2; exit 128");
        let mut cases = vec![
            // Backlog 87986fe5, made again: the fetch as it was then.
            (url.as_str(), old.to_string(), "two ref names collide"),
            (
                closed.as_str(),
                ":".to_string(),
                "the forge was not reached",
            ),
            (
                "file:///no-such/r.git",
                ":".to_string(),
                "no such repository",
            ),
        ];
        for (words, why) in [
            (
                "error: fetching ref refs/remotes/origin/check/x failed: refname conflict",
                "two ref names collide",
            ),
            (
                "error: some local refs could not be updated; try running\n 'git remote prune origin' to remove any old, conflicting branches",
                "two ref names collide",
            ),
            (
                "fatal: couldn't find remote ref refs/heads/x",
                "the forge has no such ref",
            ),
            (
                "fatal: Authentication failed for 'http://f/'",
                "the credential was refused",
            ),
            (
                "fatal: could not read Username for 'http://f': No such device",
                "the credential was refused",
            ),
            (
                "fatal: unable to access 'http://f/': The requested URL returned error: 403",
                "the credential was refused",
            ),
            (
                "fatal: unable to access 'http://f/': Could not resolve host: f",
                "the forge was not reached",
            ),
            (
                "fatal: unable to access 'http://f/': Failed to connect to f port 1: Connection timed out",
                "it timed out",
            ),
            (
                "fatal: write error: No space left on device",
                "the volume is full",
            ),
            ("fatal: something new", "unclassified"),
            ("", "unclassified"),
        ] {
            cases.push((url.as_str(), says(words), why));
        }
        for (n, (forge, lines, why)) in cases.iter().enumerate() {
            let pod = Pod::new(&format!("check-why-pod-{n}"), forge);
            pod.git_at("fetch", lines);
            let handed = pod.fetch("check/8f078e50");
            let reason = handed["reason"].as_str().expect("a reason");
            let (asked, answer) = reason.split_once(": git exited ").expect(reason);
            assert_eq!(
                asked,
                "could not fetch refs/heads/main and refs/heads/check/8f078e50 from the forge"
            );
            let (exit, said) = answer.split_once(": ").expect(reason);
            assert_ne!(exit.parse(), Ok(0), "{reason}");
            assert_eq!(said, *why, "case {n}");
        }
    }

    /// A fetch that could not be made is the receipt's refusal, naming the
    /// fetch stage, and none of the branch's code runs.
    #[test]
    fn a_refused_fetch_is_the_receipts_refusal() {
        let (url, _, _) = forge("check-refused-forge");
        for (n, (declared, branch, stage, says)) in [
            (
                url.as_str(),
                "feat/none",
                "fetch",
                "from the forge: git exited 128: the forge has no such ref",
            ),
            ("", "feat/x", "forge", "is empty"),
            (
                "http://u:p@forge.invalid/r.git",
                "feat/x",
                "forge",
                "carries a username",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let pod = Pod::new(&format!("check-refused-pod-{n}"), declared);
            pod.fetch(branch);
            let (exit, log, saw) = pod.check(branch, 0);
            assert_eq!((exit, saw.as_str()), (Some(78), ""), "{log}");
            let receipt = parse_receipt(&log).expect("reads").expect("a receipt");
            assert_eq!(receipt["status"], "refused");
            assert_eq!(receipt["stage"], stage, "{receipt}");
            assert!(
                receipt["reason"].as_str().unwrap().contains(says),
                "{receipt}"
            );
        }
        // A fetch stage that left nothing is a refusal too, never a pass.
        let (exit, log, _) = Pod::new("check-refused-pod-none", "").check("feat/x", 0);
        assert_eq!(exit, Some(78));
        assert!(log.contains("left no source"), "{log}");
    }

    /// The credential does reach the forge that asks for it, from the one
    /// stage that has it, and is still nowhere on the volume after.
    #[test]
    fn the_fetch_stage_answers_the_forge_with_the_credential() {
        use base64::Engine as _;
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("bound").port();
        let (seen, offered) = std::sync::mpsc::channel();
        // Refuses everyone, so the fetch ends at the second 401. It is left
        // to the test process's end, like any accept loop in a test.
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let mut offer = None;
                for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(("authorization", basic)) = line
                        .split_once(": Basic ")
                        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
                        .as_ref()
                        .map(|(k, v)| (k.as_str(), v))
                    {
                        offer = Some(basic.clone());
                    }
                }
                if let Some(offer) = offer {
                    let _ = seen.send(offer);
                }
                let _ = (&stream).write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"forge\"\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let pod = Pod::new(
            "check-auth-pod",
            &format!("http://127.0.0.1:{port}/o/r.git"),
        );
        let handed = pod.fetch("feat/x");
        assert_eq!(handed["stage"], "fetch", "{handed}");
        let reason = handed["reason"].as_str().expect("a reason");
        assert!(reason.ends_with(": the credential was refused"), "{reason}");
        let offer = offered.try_recv().expect("the forge was offered one");
        let said = base64::engine::general_purpose::STANDARD.decode(offer);
        assert_eq!(
            String::from_utf8(said.expect("base64")).expect("text"),
            format!("x-access-token:{TOKEN}")
        );
        assert_eq!(pod.leaks(), Vec::<String>::new());
    }

    /// The Job created carries its own name and no generated one, and its
    /// run, and the label the census selects is the template's own.
    #[test]
    fn the_job_is_created_under_its_own_name() {
        let run = "2e9ddee9-16b8-46fd-89c8-16fe1225cbc5";
        let ask = Ask {
            branch: "feat/x",
            check: Check::Tests,
            crates: &crates(&["a"]),
            run: Some(run),
        };
        let job = render(TEMPLATE, &SCRIPTS, &ask, &lane(), &images()).expect("renders");
        assert!(job.contains(&format!("    {RUN_ANNOTATION}: \"{run}\"\n")));
        assert!(job.contains(&format!("    {BRANCH_ANNOTATION}: \"feat/x\"\n")));
        assert!(job.contains(&format!("    {}\n", JOB_APP.replace('=', ": "))));
        let named = named(&job, "check-lane-11").expect("named");
        assert!(named.contains("  name: check-lane-11\n"));
        assert!(!named.contains("generateName"), "a generated name is lost");
        assert!(super::named(&named, "check-lane-12").is_err(), "once");
    }

    #[test]
    fn only_a_refusal_says_nothing_was_created() {
        assert!(refused_outright(
            "Error from server (Forbidden): error when creating \"STDIN\": jobs.batch is forbidden"
        ));
        for unknown in [
            "Error from server (Timeout): error when creating \"STDIN\": request did not finish",
            "Error from server (InternalError): an error on the server",
            "Unable to connect to the server: net/http: request canceled",
            "",
        ] {
            assert!(!refused_outright(unknown), "{unknown:?}");
        }
    }

    #[test]
    fn the_callers_run_is_a_full_id_or_none() {
        let run = "2e9ddee9-16b8-46fd-89c8-16fe1225cbc5";
        assert_eq!(caller_run(None).unwrap(), None);
        assert_eq!(caller_run(Some(" ".into())).unwrap(), None);
        assert_eq!(
            caller_run(Some(format!("{run}\n"))).unwrap().as_deref(),
            Some(run)
        );
        for bad in [
            "2e9ddee9",
            "x\"\n  name: y",
            "2E9DDEE9-16b8-46fd-89c8-16fe1225cbc5",
        ] {
            assert!(caller_run(Some(bad.into())).is_err(), "{bad:?}");
        }
    }

    /// A kubectl that answers the given replies in turn, the last one for
    /// good, and the count of calls it took.
    fn kubectl_of(
        replies: Vec<std::result::Result<String, &'static str>>,
        calls: &std::cell::Cell<usize>,
    ) -> impl AsyncFn(&[&str]) -> Result<String> {
        async move |args: &[&str]| {
            if args.contains(&"logs") {
                return Ok("the log".into());
            }
            if args.contains(&"pods") {
                return Ok("{}".into());
            }
            let at = calls.get();
            calls.set(at + 1);
            match &replies[at.min(replies.len() - 1)] {
                Ok(s) => Ok(s.clone()),
                Err(e) => Err(anyhow!("kubectl get job failed: {e}")),
            }
        }
    }

    /// Review 0079efe1 F5: one failed read in a wait of up to two hours
    /// abandoned the running Job unrecorded. It is ridden out now.
    #[tokio::test(start_paused = true)]
    async fn a_failed_read_does_not_abandon_the_check() {
        let calls = std::cell::Cell::new(0);
        let kubectl = kubectl_of(
            vec![
                Ok(check_job("check-lane-7", json!({"active": 1})).to_string()),
                Err("the connection to the server was refused"),
                Err("the connection to the server was refused"),
                Ok(check_job("check-lane-7", over("Complete")).to_string()),
            ],
            &calls,
        );
        let FinishedCheck {
            complete,
            state,
            log,
            ..
        } = follow(&kubectl, "check-lane-7").await.expect("ends");
        assert!(complete);
        assert_eq!(log, "the log");
        assert_eq!(calls.get(), 4);
        assert_eq!(
            annotation(&state, RUN_ANNOTATION),
            Some("2e9ddee9-16b8-46fd-89c8-16fe1225cbc5"),
            "the receipt goes to the run the Job was launched for"
        );
    }

    /// Past the tolerance the wait ends as nothing judged, naming the door
    /// back to the check; a Job that is gone is answered at once.
    #[tokio::test(start_paused = true)]
    async fn a_lost_check_is_not_judged_and_names_the_way_back() {
        let calls = std::cell::Cell::new(0);
        let lost = follow(
            &kubectl_of(vec![Err("i/o timeout")], &calls),
            "check-lane-7",
        )
        .await
        .expect_err("lost");
        assert!(lost.is::<NotJudged>(), "{lost:#}");
        let said = format!("{lost:#}");
        for name in ["boss check --job check-lane-7", "i/o timeout"] {
            assert!(said.contains(name), "{name:?} missing: {said}");
        }
        assert!(
            calls.get() > 10,
            "it was tried for minutes: {}",
            calls.get()
        );

        calls.set(0);
        let gone = "Error from server (NotFound): jobs.batch \"check-lane-7\" not found";
        let error = follow(&kubectl_of(vec![Err(gone)], &calls), "check-lane-7")
            .await
            .expect_err("gone");
        assert!(error.is::<NotJudged>(), "{error:#}");
        assert_eq!(calls.get(), 1);
    }

    /// A kubectl that says its pid, reads nothing and never answers.
    fn hung(name: &str) -> (std::path::PathBuf, Kubectl) {
        let dir = boss_testing::scratch_dir(name);
        let pid = dir.join("pid");
        let program = dir.join("kubectl");
        boss_testing::write_exec(
            &program,
            &format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n", pid.display()),
        );
        let client = Kubectl {
            program: program.display().to_string(),
            bound: Duration::from_millis(400),
        };
        (pid, client)
    }

    /// A create whose kubectl hangs is ended at the bound and is an
    /// unknown, never "created" and never "nothing was created". The
    /// paused clock holds still while a blocking task runs, so the bound
    /// cannot expire before the stand-in has started, however loaded the
    /// host is; only then does the wait end it. The manifest is wider than
    /// a pipe, so the client hangs with its input half sent.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_hung_create_is_ended_and_leaves_the_job_unknown() {
        let (pid_file, client) = hung("check-kubectl-hung-create");
        let started = tokio::task::spawn_blocking(move || {
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while std::time::Instant::now() < until {
                if let Ok(pid) = std::fs::read_to_string(&pid_file)
                    && pid.ends_with('\n')
                {
                    return pid.trim().to_string();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the stand-in never started");
        });
        let manifest = "x".repeat(1024 * 1024);
        let error = create(&client, &manifest, "check-lane-7", assumed())
            .await
            .expect_err("a hung create is no create");
        assert!(error.is::<NotJudged>(), "{error:#}");
        let said = format!("{error:#}");
        for part in [
            "did not answer within",
            "whether Job check-lane-7 exists is unknown",
            "boss check --job check-lane-7",
        ] {
            assert!(said.contains(part), "{part:?} missing: {said}");
        }
        let stat = format!("/proc/{}/stat", started.await.expect("started"));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        // Gone, or a zombie the runtime has yet to reap: ended either way.
        while std::fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
            assert!(
                std::time::Instant::now() < until,
                "the hung kubectl outlived its bound"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// What the API server said to a create, read off a client that
    /// answered, with the whole manifest on its stdin.
    #[tokio::test]
    async fn a_create_is_judged_on_what_the_cluster_said() {
        let dir = boss_testing::scratch_dir("check-kubectl-create");
        let (program, sent) = (dir.join("kubectl"), dir.join("sent"));
        let manifest = "y".repeat(256 * 1024);
        let answering = |then: &str| {
            boss_testing::write_exec(
                &program,
                &format!("#!/bin/sh\ncat > '{}'\n{then}\n", sent.display()),
            );
            Kubectl {
                program: program.display().to_string(),
                ..Kubectl::default()
            }
        };
        let refusal = |reason: &str| {
            answering(&format!(
                "echo 'Error from server ({reason}): jobs.batch' >&2; exit 1"
            ))
        };
        let made = create(
            &answering("echo job.batch/check-lane-7"),
            &manifest,
            "j",
            assumed(),
        )
        .await;
        made.expect("created");
        assert_eq!(std::fs::read_to_string(&sent).expect("sent"), manifest);
        let taken = create(&refusal("AlreadyExists"), &manifest, "j", assumed()).await;
        taken.expect("the name is this launch's own, so the Job is too");
        let refused = create(&refusal("Forbidden"), &manifest, "j", assumed()).await;
        let refused = refused.expect_err("refused");
        assert!(!refused.is::<NotJudged>(), "{refused:#}");
        assert!(refused.is::<CreateRefused>(), "{refused:#}");
        assert!(format!("{refused:#}").contains("nothing was created: Error from server"));
        let unsure = create(&refusal("Timeout"), &manifest, "j", assumed()).await;
        let unsure = unsure.expect_err("unknown");
        assert!(unsure.is::<NotJudged>() && !unsure.is::<CreateRefused>());
    }

    /// A kubectl that hangs is never a verdict: the lane is not read as
    /// free, a check whose Job cannot be read is not judged, and neither
    /// is one whose Job says Complete over a log that never arrives.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_hung_read_is_unknown_and_never_a_pass() {
        let (_pid, client) = hung("check-kubectl-hung-read");
        let lane = lane_jobs(&client).await.expect_err("no lane was read");
        assert!(lane.is::<NotJudged>(), "{lane:#}");
        assert!(format!("{lane:#}").contains("nothing was created"));

        let hangs = async |args: &[&str]| kubectl_out(&client, args).await;
        let complete = check_job("check-lane-7", over("Complete")).to_string();
        let hangs_on_the_log = async |args: &[&str]| match args[0] {
            "logs" => kubectl_out(&client, args).await,
            _ => Ok(complete.clone()),
        };
        for lost in [
            follow(&hangs, "check-lane-7").await,
            follow(&hangs_on_the_log, "check-lane-7").await,
        ] {
            let lost = lost.expect_err("nothing was judged");
            assert!(lost.is::<NotJudged>(), "{lost:#}");
            let said = format!("{lost:#}");
            for part in ["LOST CONTACT", "did not answer within"] {
                assert!(said.contains(part), "{part:?} missing: {said}");
            }
        }
    }

    #[tokio::test]
    async fn a_failed_check_records_the_observed_pod_interruption() {
        let mut job = check_job("check-lane-7", over("Failed"));
        job["metadata"]["uid"] = json!("job-uid");
        let job = job.to_string();
        for (reason, mut status) in [
            (
                "PREEMPTED",
                json!({"conditions": [{
                    "type": "DisruptionTarget",
                    "status": "True",
                    "reason": "PreemptionByScheduler"
                }]}),
            ),
            ("EVICTED", json!({"reason": "Evicted"})),
            (
                "OOMKILLED",
                json!({"containerStatuses": [{
                    "name": "check",
                    "state": {"terminated": {"reason": "OOMKilled"}}
                }]}),
            ),
            ("NODE LOST", json!({"reason": "NodeLost"})),
        ] {
            status["phase"] = json!("Failed");
            let pods = json!({"items": [{
                "metadata": {
                    "name": "check-lane-7-pod",
                    "uid": "failed-pod-uid",
                    "ownerReferences": [{"kind": "Job", "controller": true, "uid": "job-uid"}]
                },
                "status": status
            }]})
            .to_string();
            let read = async |args: &[&str]| match args {
                ["get", "job", ..] => Ok(job.clone()),
                ["get", "pods", ..] => Ok(pods.clone()),
                _ => Err(anyhow!("a lost pod cannot serve its log (NotFound)")),
            };
            let error = follow(&read, "check-lane-7")
                .await
                .expect_err("interrupted check is not judged");
            assert!(error.is::<NotJudged>(), "{error:#}");
            let message = format!("{error:#}");
            assert!(message.contains(reason), "{message}");
            assert!(message.contains("check-lane-7-pod"), "{message}");
            let recorded = error.downcast_ref::<InterruptedCheck>().expect("receipt");
            assert_eq!(recorded.receipt["status"], "not-judged");
            assert_eq!(recorded.receipt["cause"], reason);
            assert_eq!(recorded.receipt["exit"], NOT_JUDGED_EXIT);
            assert_eq!(recorded.receipt["job_uid"], "job-uid");
            assert_eq!(recorded.receipt["pod_uid"], "failed-pod-uid");
            assert_eq!(recorded.receipt["interruptions"][0]["cause"], reason);
        }
    }

    /// A failed check's one pod, its check container exited 101 as a red
    /// `cargo test` leaves it, with what the cluster says of its database
    /// sidecar, and the two containers' logs. The check's receipt reads
    /// `failed`: nothing in it can say the database was the cause.
    async fn red_beside(sidecar: Value, database_log: Result<&str, &str>) -> Result<FinishedCheck> {
        let mut job = check_job("check-lane-7", over("Failed"));
        job["metadata"]["uid"] = json!("job-uid");
        let mut sidecar = sidecar;
        sidecar["name"] = json!("postgres");
        let pods = json!({"items": [{
            "metadata": {"name": "red-pod", "uid": "pod-uid",
                "ownerReferences": [{"kind": "Job", "controller": true, "uid": "job-uid"}]},
            "status": {
                "phase": "Failed",
                "initContainerStatuses": [
                    {"name": "fetch", "restartCount": 0,
                     "state": {"terminated": {"reason": "Completed", "exitCode": 0}}},
                    sidecar
                ],
                "containerStatuses": [{"name": "check", "restartCount": 0,
                    "state": {"terminated": {"reason": "Error", "exitCode": 101}}}]
            }
        }]})
        .to_string();
        let (job, red) = (job.to_string(), receipt_line("abc", 101, "failed"));
        let read = async |args: &[&str]| match args {
            ["get", "job", ..] => Ok(job.clone()),
            ["get", "pods", ..] => Ok(pods.clone()),
            ["logs", "pod/red-pod", "-c", "check"] => Ok(red.clone()),
            ["logs", "pod/red-pod", "-c", "postgres"] => {
                database_log.map(str::to_owned).map_err(|e| anyhow!("{e}"))
            }
            _ => panic!("unexpected kubectl call: {args:?}"),
        };
        follow(&read, "check-lane-7").await
    }

    /// The sidecar as a pod's ordinary end leaves it: stopped, never
    /// restarted.
    fn stopped() -> Value {
        json!({"restartCount": 0, "lastState": {},
            "state": {"terminated": {"reason": "Completed", "exitCode": 0}}})
    }

    /// A DATABASE THAT DIED UNDER THE TESTS IS NO VERDICT ON THE BRANCH
    /// (review ce643188 F1). The sidecar is restartable, so a kill leaves
    /// its reason in `lastState` and a count, and the pod's own failure is
    /// the check container's exit 101.
    #[tokio::test]
    async fn a_database_that_died_under_the_tests_is_not_judged() {
        for (last, cause, reason) in [
            (
                json!({"terminated": {"reason": "OOMKilled", "exitCode": 137}}),
                "OOMKILLED",
                "OOMKilled",
            ),
            (
                json!({"terminated": {"reason": "Error", "exitCode": 1}}),
                "DATABASE RESTARTED",
                "Error",
            ),
            // The count alone, when the kubelet kept no earlier state.
            (json!({}), "DATABASE RESTARTED", "unknown"),
        ] {
            let sidecar = json!({"restartCount": 1, "lastState": last,
                "state": {"terminated": {"reason": "Completed", "exitCode": 0}}});
            let error = red_beside(sidecar, Ok(""))
                .await
                .expect_err("a dead database judges nothing");
            assert!(error.is::<NotJudged>(), "{error:#}");
            let recorded = error.downcast_ref::<InterruptedCheck>().expect("receipt");
            assert_eq!(recorded.receipt["cause"], cause);
            assert_eq!(recorded.receipt["reason"], reason);
            assert_eq!(recorded.receipt["exit"], NOT_JUDGED_EXIT);
            let message = recorded.receipt["message"].as_str().expect("a message");
            assert!(message.contains("postgres"), "{message}");
            assert_eq!(recorded.receipt["interruptions"][0]["cause"], cause);
        }
    }

    /// A FULL MEMORY VOLUME EVICTS NOTHING: the kubelet mounts it at its
    /// sizeLimit, so the write that would pass the limit fails instead, and
    /// the only place that says so is the database's own log.
    #[tokio::test]
    async fn a_database_out_of_room_is_not_judged() {
        for said in [
            "ERROR:  could not extend file \"base/16390/2663\": No space left on device",
            "PANIC:  could not write to file \"pg_wal/xlogtemp.77\": No space left on device",
            "ERROR:  could not resize shared memory segment \"/PostgreSQL.12\" to 1048576 bytes: \
             No space left on device",
            "ERROR:  could not extend file \"base/16390/2663\": wrote only 4096 of 8192 bytes at \
             block 12",
        ] {
            let log = format!(
                "2026-12-15 20:00:00.000 UTC [1] LOG:  database system is ready\n\
                 2026-12-15 20:01:00.000 UTC [77] {said}\n\
                 2026-12-15 20:01:00.000 UTC [77] HINT:  Check free disk space.\n"
            );
            let error = red_beside(stopped(), Ok(&log))
                .await
                .expect_err("a full database judges nothing");
            assert!(error.is::<NotJudged>(), "{error:#}");
            let recorded = error.downcast_ref::<InterruptedCheck>().expect("receipt");
            assert_eq!(recorded.receipt["cause"], "DATABASE FULL");
            assert_eq!(recorded.receipt["pod"], "red-pod");
            let message = recorded.receipt["message"].as_str().expect("a message");
            assert!(message.contains(said), "{message}");
            assert_eq!(
                recorded.receipt["interruptions"][0]["cause"],
                "DATABASE FULL"
            );
        }
    }

    /// The control: a red beside a database that stayed up is a red, with
    /// whatever a test made that database refuse. An unread database log
    /// is neither.
    #[tokio::test(start_paused = true)]
    async fn a_red_beside_a_sound_database_stays_a_red() {
        let log = "2026-12-15 20:01:00.000 UTC [77] ERROR:  invalid input syntax for type uuid: \
                   \"No space left on device\"\n\
                   2026-12-15 20:01:00.000 UTC [77] STATEMENT:  select 'could not extend file: \
                   No space left on device'\n";
        let finished = red_beside(stopped(), Ok(log)).await.expect("a red");
        assert!(!finished.complete && finished.interruptions.is_empty());
        let settled = settle("check-lane-7", false, &finished.why, &finished.log).expect("judged");
        assert!(!settled.passed);

        let unread = red_beside(stopped(), Err("the kubelet did not answer"))
            .await
            .expect_err("an unread database log rules nothing out");
        assert!(unread.is::<NotJudged>(), "{unread:#}");
    }

    /// A red whose pod cannot be read is not yet a red: the sidecar's
    /// restart count is on that pod. A pass needs none of it.
    #[tokio::test(start_paused = true)]
    async fn a_red_whose_pod_cannot_be_read_is_not_judged() {
        for (end, judged) in [("Failed", false), ("Complete", true)] {
            let job = check_job("check-lane-7", over(end)).to_string();
            let read = async |args: &[&str]| match args[..2] {
                ["get", "job"] => Ok(job.clone()),
                ["get", "pods"] => Err(anyhow!("the server timed out")),
                _ => Ok(receipt_line("abc", 101, "failed")),
            };
            match follow(&read, "check-lane-7").await {
                Ok(_) => assert!(judged, "{end} was judged with its pod unread"),
                Err(e) => assert!(!judged && e.is::<NotJudged>(), "{end}: {e:#}"),
            }
        }
    }

    #[test]
    fn a_disruption_intent_on_a_running_pod_is_not_a_terminal_cause() {
        let pod = json!({
            "metadata": {"name": "temporarily-marked"},
            "status": {"phase": "Running", "conditions": [{
                "type": "DisruptionTarget", "status": "True", "reason": "PreemptionByScheduler"
            }]}
        });
        assert!(pod_interruption(&pod).is_none());
    }

    /// A check that runs nothing says why, in the cluster's words, rather
    /// than waiting two silent hours (review 0079efe1 F5).
    #[test]
    fn a_check_that_runs_nothing_says_why() {
        let none = idle_because(&json!({"items": []})).expect("no pod");
        assert!(none.contains("PriorityClass"), "{none}");
        let unplaced = json!({"items": [{"status": {"phase": "Pending", "conditions": [
            {"type": "PodScheduled", "status": "False", "message": "0/7 nodes are available: 1 Insufficient cpu"}
        ]}}]});
        assert!(
            idle_because(&unplaced)
                .unwrap()
                .contains("Insufficient cpu")
        );
        let pulling = json!({"items": [{"status": {"phase": "Pending", "containerStatuses": [
            {"name": "check", "state": {"waiting": {"reason": "ImagePullBackOff"}}}]}}]});
        assert!(idle_because(&pulling).unwrap().contains("ImagePullBackOff"));
        let running = json!({"items": [{"status": {"phase": "Running", "containerStatuses": [
            {"name": "check", "state": {"running": {}}}]}}]});
        assert_eq!(idle_because(&running), None);
    }

    #[test]
    fn a_job_ends_on_its_true_condition_only() {
        assert_eq!(job_ended(&json!({"status": {"active": 1}})), None);
        assert_eq!(
            job_ended(&json!({"status": {"conditions": [{"type": "Complete", "status": "True"}]}})),
            Some((true, String::new()))
        );
        let failed = json!({"status": {"conditions": [
            {"type": "Suspended", "status": "False"},
            {"type": "Failed", "status": "True", "reason": "DeadlineExceeded", "message": "Job was active longer than specified deadline"}
        ]}});
        assert_eq!(
            job_ended(&failed),
            Some((
                false,
                "DeadlineExceeded: Job was active longer than specified deadline".into()
            ))
        );
        assert_eq!(
            job_ended(&json!({"status": {"conditions": [{"type": "Failed", "status": "False"}]}})),
            None
        );
    }

    #[tokio::test]
    async fn a_replacement_pod_supplies_the_result_and_keeps_the_prior_cause() {
        let rendered = rendered("w-4");
        assert_eq!(rendered["spec"]["backoffLimit"], 0);
        assert_eq!(
            rendered["spec"]["podFailurePolicy"]["rules"],
            json!([{"action": "Ignore", "onPodConditions": [
                {"type": "DisruptionTarget", "status": "True"}
            ]}])
        );
        let mut job = check_job("check-lane-7", over("Complete"));
        job["metadata"]["uid"] = json!("job-uid");
        let job = job.to_string();
        let owned_by_job = json!([{"kind": "Job", "controller": true, "uid": "job-uid"}]);
        let pods = json!({"items": [
            {
                "metadata": {"name": "winner", "creationTimestamp": "2026-12-14T01:01:00Z",
                    "ownerReferences": owned_by_job},
                "status": {"phase": "Succeeded"}
            },
            {
                "metadata": {"name": "previous", "creationTimestamp": "2026-12-14T01:00:00Z",
                    "ownerReferences": owned_by_job},
                "status": {"phase": "Failed", "conditions": [
                    {"type": "DisruptionTarget", "status": "True", "reason": "PreemptionByScheduler"}
                ]}
            },
            {
                "metadata": {"name": "unrelated", "creationTimestamp": "2026-12-14T01:02:00Z",
                    "ownerReferences": [{"kind": "Job", "controller": true, "uid": "other-uid"}]},
                "status": {"phase": "Failed", "reason": "Evicted"}
            }
        ]})
        .to_string();
        let read = async |args: &[&str]| match args {
            ["get", "job", ..] => Ok(job.clone()),
            ["get", "pods", ..] => Ok(pods.clone()),
            ["logs", "pod/winner", ..] => Ok("the replacement log".into()),
            _ => panic!("unexpected kubectl call: {args:?}"),
        };
        let result = follow(&read, "check-lane-7")
            .await
            .expect("replacement finished");
        assert!(result.complete);
        assert_eq!(result.log, "the replacement log");
        assert_eq!(result.interruptions.len(), 1);
        assert_eq!(result.interruptions[0].cause, "PREEMPTED");
        assert_eq!(result.interruptions[0].pod, "previous");
        assert!(
            pod_interruption(&json!({
                "metadata": {"name": "unknown"},
                "status": {"phase": "Unknown", "containerStatuses": [
                    {"name": "check", "state": {"terminated": {"reason": "ContainerStatusUnknown"}}}
                ]}
            }))
            .is_none()
        );
    }
}
