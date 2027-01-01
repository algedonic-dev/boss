//! Whether the check lane's host holds no more than the ACTIVE station
//! rows let on it: what `boss check` asks before it creates a Job (review
//! 3c9c026b F1, item 0ce148fc).
//!
//! WHY. Publishing a row that hands the lane cores its parent used to
//! float takes nothing back from the workers already running there. checks
//! v3 takes 5 of the builders' 10 on w-1, so up to four workers admitted
//! before it (10 vCPU, 20 GiB) may stand beside the first check; a third
//! gate, legal by its own row, then needs 35.98 vCPU and 70.57 GiB of w-1
//! and preempts the check. The rows are right and the host is not there
//! yet. So this is no cutover flag that somebody must remember to remove:
//! it holds the host to its rows at every launch, and once the old workers
//! have left it passes by itself.
//!
//! WHAT MUST HOLD ([`judge`]):
//!   1. THE LEDGER IS READ, and read under the same `checks` version the
//!      lane came from (GET /api/claims/capacity, one snapshot). An unread
//!      or partial ledger is never an empty one.
//!   2. THE ROWS HAVE STOOD for [`SETTLE`]. A claim reads the rows and
//!      then commits, and no lock holds the two together, so a claim that
//!      read the old rows can land just after the new one. Until that
//!      window has passed a ledger within its limits proves nothing.
//!   3. NO STATION ON THE LANE'S LINE DRAWS PAST WHAT IT MAY. This is the
//!      claim door's own arithmetic (`flow_resources::Level`).
//!   4. EVERY WORKER POD THERE IS A STANDING CLAIM'S OWN ([`uncounted`]).
//!      A claim is given back when its step ends and its pod can outlive
//!      it. The scheduler counts that pod and the claim door does not: the
//!      room it stands in is room the door will hand to the next claim. So
//!      it is refused whatever the rows leave, never weighed against it.
//!
//! Anything else is NOT YET, exit 75, and no check stands: a wait is
//! cheap, and a check preempted half way costs its whole run.
//!
//! AND IT HOLDS WHILE THE CHECK RUNS (reviews e6938d44 F3 and 4627c18d F4).
//! The four are read once, and one of them can come undone behind the read:
//! a claim given back mid-check leaves its pod standing while the door
//! grants its room again. So the fourth is asked a second time, where the
//! host's load grows: the published worker controller creates no worker
//! beside a check while a pod no claim accounts for stands there
//! (`judge_room`, infra/dev/dev-build.py). It asks it of every client, for a
//! `boss` of any age runs that one controller. Nothing else needs asking
//! twice: a claim drawn before the rows changed (1 to 3) can only end.
//!
//!   5. SO THE CONTROLLER MUST BE ONE THAT ASKS ([`guarded`]). The rows can
//!      be live an hour before the dev pod takes the controller that came
//!      with them. That controller marks the receipt of every worker it
//!      admits, and any client copies the receipt whole onto its run. The
//!      newest run holding a worker must carry the mark. It is read off the
//!      record, so it answers the same wherever this runs. An older one
//!      still at work then adds nothing 1 to 4 did not count: a run's claim
//!      stands before its client calls the controller.
//!
//! The mixes, on w-1 with three gates, the dev pod and every other pod a
//! manifest lets there (held by a_build_host_holds_what_its_rows_admit.rs):
//!   an old `boss check`: refuses the row, which names two hosts. No check.
//!   That is the row's doing and not this file's: a row naming w-1 alone
//!   would be launched by a `boss` built before this file, with no look. So
//!   checks v5 reserves w-2 beside w-1, as v3 did. (v4 named one host, w-2,
//!   where no worker stands and every `boss` may launch.)
//!   a new one, an old controller: 5 fails. No check, whatever the workers.
//!   a new one, the new controller, a worker asked for by a `boss` of any
//!   age: a check and two workers, 31.41 of 31.95 vCPU, 61.40 of 62.22 GiB.
//!
//! TWO READS DO NOT ORDER TWO CREATES (review 33e54743 F6). This verb and
//! the controller each read, then create, so both reads can pass before
//! either Job exists. No lock is added, for a lock outlives its holder:
//!   A WORKER UNDER NO CLAIM never stands on the lane's host, check or no
//!   check: the controller keeps its pod off it (`check_hosts`), and the
//!   scheduler holds that.
//!   A CLAIMED WORKER was announced by its claim before the controller was
//!   asked. So the check announces itself too, and only then looks: its Job
//!   is created, the host is read AGAIN, and unless that read opens the lane
//!   as the first did the Job is withdrawn by its own uid ([`launched`]). A
//!   worker whose controller read before the Job stood has its claim in this
//!   second read; one whose controller read after it sees the check. The
//!   check is always the one that yields to a worker already admitted.
//! THE CONDUCTOR'S CHECKS ARE HELD TO THE SAME (review 6921fe8e F3):
//! train/check_line.rs reads the host before it puts a create on record and
//! again before it answers that the Job stands.
//! WHAT A KILLED LAUNCHER LEAVES. Before the create, nothing. Between it and
//! the second read, or when the create's answer was lost, one check that was
//! judged once: a claim that changed hands in those seconds is not seen, and
//! the most it costs is that check's own room. It ends inside its 2 h
//! deadline, and the lane is free again with nobody's help. A killed
//! controller leaves no more than it did: nothing here is held for it.
//!
//! WHAT IT COSTS. Of 159 runs with a worker that closed in the week to
//! 2026-12-25, 145 gave the worker up within 67 s of the claim, and 5 left
//! it for the hourly reclaim, 14 minutes and more. So the lane waits
//! seconds behind an ordinary hand-off and up to an hour behind a worker
//! whose run died; a builder waits only beside a running check, 90 s at
//! most before it is told.
//!
//! WHAT IT DOES NOT HOLD. A station row published while a check runs is
//! read by neither side, so a row that takes the lane's cores back waits
//! for the check to end. And 5 reads the past: an operator who puts an older
//! controller back opens that gap until the next worker's receipt says so.

use std::collections::BTreeSet;

use anyhow::{Context, Result, anyhow, bail};
use boss_jobs::flow_resources::{Amount, Level};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::check::{Lane, NAMESPACE, STATION, cpu_millis, not_judged};
use crate::train::Kubectl;

/// How long every row holding a share of the host must have stood. A claim
/// is one HTTP call the dispatcher or `boss` waits seconds for; this is
/// far past any of them, and it is a bound chosen, not one the ledger
/// enforces.
const SETTLE: Duration = Duration::minutes(10);
/// The label every isolated worker's pod carries (infra/dev/dev-build.py).
const WORKER_PODS: &str = "boss.dev/purpose=isolated-build";
/// The label the Job controller puts on a Job's pod: that Job's uid.
const JOB_UID: &str = "batch.kubernetes.io/controller-uid";
/// What the controller that asks 4 again writes in a worker's receipt
/// (`BESIDE_A_CHECK`, infra/dev/dev-build.py), under the run's
/// [`crate::dispatch_worker::KEY`].
const MARK: (&str, &str) = ("beside_a_check", "claimed-workers-only");
/// The newest runs read for one holding a worker's receipt. Most runs hold
/// one; if none of these does, the controller is unread.
const RUNS_READ: usize = 50;

/// The host was read and holds no more than its rows let on it. Only
/// [`settled`] makes one, and the create takes it, so no launch can skip
/// the read.
#[derive(Debug)]
pub(crate) struct Settled(());

#[cfg(test)]
impl Settled {
    pub(crate) fn assumed() -> Self {
        Self(())
    }
}

/// What stands on `node`: the claim ledger, the worker pods, and the
/// worker Jobs of the runs whose claims draw on it.
async fn standing(
    http: &crate::machine_http::MachineClient,
    client: &Kubectl,
    node: &str,
) -> Result<(Value, Value, BTreeSet<String>)> {
    let ledger = get(http, &format!("/api/claims/capacity?station={STATION}")).await?;
    let pods = list(client, "pods", WORKER_PODS).await?;
    let mut workers = BTreeSet::new();
    for run in drawing_runs(&ledger, node)? {
        let packet = get(http, &format!("/api/jobs/{run}")).await?;
        workers.extend(worker_job(packet.get("data").unwrap_or(&packet)));
    }
    Ok((ledger, pods, workers))
}

async fn get(http: &crate::machine_http::MachineClient, path: &str) -> Result<Value> {
    crate::sor_client::api(http, reqwest::Method::GET, path, None)
        .await
        .with_context(|| format!("GET {path}"))?
        .with_context(|| format!("GET {path} answered no body"))
}

async fn list(client: &Kubectl, kind: &str, label: &str) -> Result<Value> {
    let args = ["get", kind, "-l", label, "-o", "json"];
    serde_json::from_slice(&client.read(NAMESPACE, &args).await?)
        .with_context(|| format!("reading the {kind} labelled {label}"))
}

/// Read what stands on the lane's host, and judge it.
pub(crate) async fn settled(
    http: &crate::machine_http::MachineClient,
    client: &Kubectl,
    lane: &Lane,
) -> Result<Settled> {
    let picks = format!("{0}.session,{0}.{1}", crate::dispatch_worker::KEY, MARK.0);
    let runs = format!("/api/jobs?kind=agent-run&limit={RUNS_READ}&pick={picks}");
    let runs = get(http, &runs)
        .await
        .map_err(|e| anyhow!("which worker controller is at work could not be read: {e:#}"))?;
    guarded(&runs).map_err(|e| {
        anyhow!(
            "not yet: the worker controller is not shown to keep a check's room on {}: {e:#}",
            lane.node
        )
    })?;
    let (ledger, pods, workers) = standing(http, client, &lane.node)
        .await
        .map_err(|e| anyhow!("what still runs on {} could not be read: {e:#}", lane.node))?;
    judge(lane, &ledger, &pods, &workers).map_err(|e| {
        anyhow!(
            "not yet: {} is not shown to hold only what its station rows let on it, so a gate \
             could take this check's room: {e:#}",
            lane.node
        )
    })?;
    Ok(Settled(()))
}

/// Read the host, create the check, and read the host AGAIN now that every
/// worker controller can see it; withdraw it unless both reads open the lane
/// (review 33e54743 F6). A second read that failed opens nothing either, and
/// says that it failed.
pub(crate) async fn launched(
    client: &Kubectl,
    manifest: &str,
    job: &str,
    look: impl AsyncFn() -> Result<Settled>,
) -> Result<()> {
    let host = look()
        .await
        .map_err(|e| not_judged(format!("nothing was created: {e:#}")))?;
    crate::check::create(client, manifest, job, host).await?;
    let Err(why) = look().await else {
        return Ok(());
    };
    Err(not_judged(match withdraw(client, job, |_| Ok(())).await {
        Ok(uid) => format!(
            "check Job {job} (uid {uid}) was withdrawn: read again once it stood, its host no \
             longer opened to it: {why:#}"
        ),
        Err(e) => format!(
            "check Job {job} may still stand, and is not to be trusted with its room: read again \
             once it stood, its host no longer opened to it ({why:#}), and withdrawing it failed: \
             {e:#}. It ends inside its own deadline; `boss check --job {job}` reads what it left"
        ),
    }))
}

/// Delete `job` under the uid it stands as, once `own` says that what is
/// read under the name is the caller's to delete. A name [`launched`] made
/// up is its own for good; one a request chose is not.
pub(crate) async fn withdraw(
    client: &Kubectl,
    job: &str,
    own: impl Fn(&Value) -> Result<()>,
) -> Result<String> {
    let read = client
        .read(NAMESPACE, &["get", "job", job, "-o", "json"])
        .await?;
    let stands: Value = serde_json::from_slice(&read).context("reading the Job back")?;
    own(&stands)?;
    let field = |key: &str| {
        let value = stands.get("metadata").and_then(|m| m.get(key));
        value.and_then(Value::as_str).filter(|v| !v.is_empty())
    };
    let (Some(uid), Some(true)) = (field("uid"), field("name").map(|name| name == job)) else {
        bail!("Job {job} read back with no uid of its own");
    };
    let raw = format!("--raw=/apis/batch/v1/namespaces/{NAMESPACE}/jobs/{job}");
    let options = serde_json::json!({
        "apiVersion": "v1", "kind": "DeleteOptions",
        "preconditions": {"uid": uid}, "propagationPolicy": "Foreground",
    });
    let args = ["delete", &raw, "-f", "-"];
    let out = client
        .output(NAMESPACE, &args, Some(options.to_string().as_bytes()))
        .await?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(uid.to_owned())
}

/// PURE: whether the newest run holding a worker got it from a controller
/// that lets no worker join a check beside an ended claim's pod.
fn guarded(runs: &Value) -> Result<()> {
    let rows = runs
        .get("data")
        .and_then(Value::as_array)
        .context("the agent runs did not list")?;
    let picked = |run: &Value, key: &str| {
        run.get("picked")
            .and_then(|p| p.get(format!("{}.{key}", crate::dispatch_worker::KEY)))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut newest: Option<(DateTime<Utc>, &Value)> = None;
    for run in rows.iter().filter(|r| picked(r, "session").is_some()) {
        let opened = instant(run, "opened_at")?;
        if newest.is_none_or(|(at, _)| opened > at) {
            newest = Some((opened, run));
        }
    }
    let Some((_, run)) = newest else {
        bail!(
            "none of the newest {} runs records a worker, so which controller admits them is \
             unread",
            rows.len()
        );
    };
    let said = picked(run, MARK.0);
    if said.as_deref() != Some(MARK.1) {
        bail!(
            "run {} is the newest with a worker, and its receipt says {} is {said:?}, not {:?}: \
             the published dev-build is older than this lane, or was then. The next worker it \
             admits says so again",
            run.get("id").and_then(Value::as_str).unwrap_or("?"),
            MARK.0,
            MARK.1
        );
    }
    Ok(())
}

/// PURE: the runs whose claims draw on `node`'s pool now.
fn drawing_runs(ledger: &Value, node: &str) -> Result<BTreeSet<String>> {
    let pool = format!("host:{node}");
    let mut runs = BTreeSet::new();
    for holder in rows(ledger, "claims", "total_claims")? {
        let draws = holder
            .pointer("/claim/allocations")
            .and_then(Value::as_array)
            .context("a claim on the ledger carries no allocations")?
            .iter()
            .any(|a| a.get("pool").and_then(Value::as_str) == Some(pool.as_str()));
        // A holder naming no run accounts for no pod: its draw is counted,
        // and so is whatever worker it has.
        if let Some(run) = holder.get("run").and_then(Value::as_str)
            && draws
        {
            let id = uuid::Uuid::try_parse(run).context("a claim names a run by no full id")?;
            runs.insert(id.to_string());
        }
    }
    Ok(runs)
}

/// PURE: the uid of the worker Job a run is bound to, off its own receipt.
fn worker_job(run: &Value) -> Option<String> {
    run.pointer(&format!(
        "/metadata/{}/native/job_uid",
        crate::dispatch_worker::KEY
    ))
    .and_then(Value::as_str)
    .map(str::to_owned)
}

fn rows<'a>(ledger: &'a Value, key: &str, total: &str) -> Result<&'a Vec<Value>> {
    let rows = ledger
        .get(key)
        .and_then(Value::as_array)
        .with_context(|| format!("the claim ledger carries no {key}"))?;
    let total = ledger.get(total).and_then(Value::as_u64);
    if total != u64::try_from(rows.len()).ok() {
        bail!(
            "the claim ledger says {total:?} {key} and carries {}",
            rows.len()
        );
    }
    Ok(rows)
}

fn instant(row: &Value, key: &str) -> Result<DateTime<Utc>> {
    row.get(key)
        .and_then(Value::as_str)
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc))
        .with_context(|| format!("what was read carries no readable {key}"))
}

/// PURE: whether the host holds no more than the active rows let on it.
/// `workers` are the worker Jobs of the runs whose claims draw on it.
fn judge(lane: &Lane, ledger: &Value, pods: &Value, workers: &BTreeSet<String>) -> Result<()> {
    let pool = format!("host:{}", lane.node);
    let text = |key: &str| ledger.get(key).and_then(Value::as_str);
    if text("basis") != Some("current-reservation-ledger")
        || ledger.get("complete") != Some(&Value::Bool(true))
        || text("station") != Some(STATION)
    {
        bail!("the claim ledger did not answer whole for `{STATION}`");
    }
    rows(ledger, "claims", "total_claims")?;
    let stations = ledger
        .get("station_rows")
        .and_then(Value::as_array)
        .context("the claim ledger carries no station rows")?;
    let version = stations
        .iter()
        .find(|s| s.get("name").and_then(Value::as_str) == Some(STATION))
        .and_then(|s| s.get("version"))
        .and_then(Value::as_i64);
    if version != Some(lane.version) {
        bail!(
            "the claim ledger was read under `{STATION}` {version:?}, not the v{} this lane is",
            lane.version
        );
    }

    let read_at = instant(ledger, "read_finished_at")?;
    for station in stations.iter().filter(|s| {
        s.pointer("/allocation")
            .is_some_and(|a| a.get(&pool).is_some())
    }) {
        let stood = read_at - instant(station, "created_at")?;
        if stood < SETTLE {
            bail!(
                "the `{}` row that shares out {pool} has stood {}s of the {}s in which a claim \
                 that read the row before it may still land",
                station.get("name").and_then(Value::as_str).unwrap_or("?"),
                stood.num_seconds(),
                SETTLE.num_seconds()
            );
        }
    }

    let held = rows(ledger, "pools", "total_pools")?
        .iter()
        .find(|p| p.get("pool_key").and_then(Value::as_str) == Some(pool.as_str()))
        .with_context(|| format!("the claim ledger has no {pool}"))?;
    if !held.get("unavailable").is_some_and(Value::is_null) {
        bail!("the claim ledger cannot answer for {pool}: {held}");
    }
    let line: Vec<Level> = serde_json::from_value(held.get("line").cloned().unwrap_or_default())
        .with_context(|| format!("reading the books of {pool}"))?;
    let Some(own) = line.first().filter(|own| {
        // The lane's own reservation is on the books, or they are not the
        // books of the row this lane was read off.
        own.station == STATION && line.len() > 1
    }) else {
        bail!("the claim ledger's books of {pool} do not start at `{STATION}`");
    };
    if cpu_millis(&own.holds.to_string()) != Some(lane.millis) {
        bail!(
            "the claim ledger's `{STATION}` holds {} of {pool}, not the lane's {}m",
            own.holds,
            lane.millis
        );
    }
    let said = |e: String| anyhow::anyhow!("the books of {pool}: {e}");
    for (at, level) in line.iter().enumerate() {
        let limit = if at + 1 == line.len() {
            Some(Amount::zero())
        } else {
            level.borrow_limit.clone()
        };
        let borrowed = level.borrowed().map_err(said)?;
        if limit.is_some_and(|limit| borrowed > limit) {
            bail!(
                "claims admitted before the active rows still draw {} of the {} that `{}` floats \
                 on {pool}",
                level.drawn,
                level.floating().map_err(said)?,
                level.station
            );
        }
    }

    each_claimed(&lane.node, pods, workers)
}

/// PURE: the worker pods that hold, or may yet take, room on `node` under
/// no claim that stands there. `workers` are the worker Jobs of the runs
/// whose claims draw on it.
fn uncounted<'a>(pods: &'a Value, workers: &BTreeSet<String>, node: &str) -> Result<Vec<&'a str>> {
    Ok(pods
        .get("items")
        .and_then(Value::as_array)
        .context("the worker pods did not list")?
        .iter()
        .filter(|pod| stands_on(pod, node))
        .filter(|pod| {
            !pod.pointer("/metadata/labels")
                .and_then(|l| l.get(JOB_UID))
                .and_then(Value::as_str)
                .is_some_and(|uid| workers.contains(uid))
        })
        .map(|pod| {
            pod.pointer("/metadata/name")
                .and_then(Value::as_str)
                .unwrap_or("(unnamed)")
        })
        .collect())
}

/// PURE: the refusal [`uncounted`] pods are, naming them.
fn each_claimed(node: &str, pods: &Value, workers: &BTreeSet<String>) -> Result<()> {
    let left = uncounted(pods, workers, node)?;
    if !left.is_empty() {
        bail!(
            "worker pod(s) {} stand on {node} under no claim recorded as theirs, and the claim \
             door may grant the room they hold again",
            left.join(", ")
        );
    }
    Ok(())
}

/// PURE: whether a worker pod holds, or may yet take, room on `node`. A
/// terminating pod still holds it. A pod not placed yet is on the host its
/// required affinity names; one naming none may land there, so it counts.
fn stands_on(pod: &Value, node: &str) -> bool {
    let phase = pod.pointer("/status/phase").and_then(Value::as_str);
    if matches!(phase, Some("Succeeded" | "Failed")) {
        return false;
    }
    if let Some(at) = pod.pointer("/spec/nodeName").and_then(Value::as_str) {
        return at == node;
    }
    let terms = host_terms(pod);
    // Terms are alternatives: elsewhere only when every one names hosts
    // and none of them is this one, or keeps the pod off this one.
    let elsewhere = |term: &Value| {
        term.get("matchExpressions")
            .and_then(Value::as_array)
            .is_some_and(|all| {
                all.iter().any(|e| {
                    e.get("key").and_then(Value::as_str) == Some("kubernetes.io/hostname")
                        && e.get("values").and_then(Value::as_array).is_some_and(|v| {
                            let named = v.iter().any(|v| v.as_str() == Some(node));
                            match e.get("operator").and_then(Value::as_str) {
                                Some("In") => !named,
                                Some("NotIn") => named,
                                _ => false,
                            }
                        })
                })
            })
    };
    !terms.is_some_and(|t| !t.is_empty() && t.iter().all(elsewhere))
}

/// The alternatives a pod, or a Job's pod template, requires of its host.
fn host_terms(pod: &Value) -> Option<&Vec<Value>> {
    pod.pointer(
        "/spec/affinity/nodeAffinity/requiredDuringSchedulingIgnoredDuringExecution/\
         nodeSelectorTerms",
    )?
    .as_array()
}

/// PURE: whether `job`'s pod can stand on `node` and nowhere else, which is
/// what a look at `node` says anything about. One that names no host is not
/// shown to be there.
pub(crate) fn pinned_to(job: &Value, node: &str) -> bool {
    let here = |term: &Value| {
        let all = term.get("matchExpressions").and_then(Value::as_array);
        all.is_some_and(|all| {
            all.iter().any(|e| {
                e["key"] == "kubernetes.io/hostname"
                    && e["operator"] == "In"
                    && e["values"] == serde_json::json!([node])
            })
        })
    };
    job.pointer("/spec/template")
        .and_then(host_terms)
        .is_some_and(|terms| !terms.is_empty() && terms.iter().all(here))
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::StationSpec;
    use boss_jobs::flow_resources::{Draw, line_levels};
    use boss_jobs::resources::Quantity;
    use serde_json::json;

    /// Preserve the v5 two-host row for tests of the guard on a lane that
    /// shares a host with workers. Checks v6 seats the live lane on w-2.
    fn rows_with_check_beside_builders() -> Vec<StationSpec> {
        let mut rows = boss_jobs::seed_loader::load_stations(
            boss_jobs::station_seed::platform_stations_path(),
        )
        .expect("the platform stations parse");
        let checks = rows
            .iter_mut()
            .find(|row| row.name == STATION)
            .expect("checks");
        let budget = std::mem::take(&mut checks.host_budgets)
            .into_values()
            .next()
            .expect("the lane's budget");
        checks.host_budgets.insert("host:w-1".into(), budget);
        checks
            .allocation
            .insert("host:w-1".into(), Quantity::from(5));
        checks
            .borrow_limit
            .insert("host:w-1".into(), Quantity::from(0));
        rows
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_766_000_000, 0).expect("fixed instant")
            + Duration::minutes(minutes)
    }

    /// The lane as `boss check` reads it when seated with workers.
    fn lane() -> Lane {
        let row = rows_with_check_beside_builders()
            .into_iter()
            .find(|s| s.name == STATION)
            .expect("a checks row");
        crate::check::lane_from(&json!({"data": [row]})).expect("the fixture states a lane")
    }

    fn run(n: usize) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    /// GET /api/claims/capacity?station=checks on the w-1 fixture,
    /// published at minute 0 and read at `minute`, with `n` worker claims
    /// standing at the build station on w-1: the books are the claim
    /// door's own arithmetic, never typed here.
    fn ledger(minute: i64, n: usize) -> Value {
        let mut rows = rows_with_check_beside_builders();
        for row in &mut rows {
            row.created_at = at(0);
        }
        let checks = rows.iter().find(|s| s.name == STATION).expect("checks");
        let draws: Vec<Draw> = (0..n)
            .map(|_| (Some("build".into()), Amount::parse("2.5").unwrap()))
            .collect();
        let line = line_levels(
            &rows,
            checks.id.as_deref(),
            "host:w-1",
            &Quantity::from(32).amount().unwrap(),
            &draws,
        )
        .expect("the books of w-1");
        let claims: Vec<Value> = (0..n)
            .map(|i| {
                json!({"run": run(i), "claim": {"allocations": [
                    {"pool": "account:anthropic:claude-b", "amount": "1"},
                    {"pool": "host:w-1", "amount": "2.5"},
                ]}})
            })
            .collect();
        json!({
            "basis": "current-reservation-ledger", "complete": true, "station": STATION,
            "read_finished_at": at(minute), "station_rows": rows,
            "total_claims": n, "claims": claims,
            "total_pools": 1,
            "pools": [{"pool_key": "host:w-1", "unavailable": null, "line": line}],
        })
    }

    /// The worker pods of runs `of`, as dev-build.py's Job makes them.
    fn pods(of: std::ops::Range<usize>) -> Value {
        json!({"items": of.map(|i| json!({
            "metadata": {
                "name": format!("dev-build-{i}"),
                "labels": {"batch.kubernetes.io/controller-uid": format!("job-{i}")},
            },
            "spec": {"nodeName": "w-1", "containers": [
                {"resources": {"requests": {"cpu": "2"}}},
                {"resources": {"requests": {"cpu": "500m"}}},
            ]},
            "status": {"phase": "Running"},
        })).collect::<Vec<_>>()})
    }

    fn bound(of: std::ops::Range<usize>) -> BTreeSet<String> {
        of.map(|i| format!("job-{i}")).collect()
    }

    fn refusal(ledger: &Value, pods: &Value, workers: &BTreeSet<String>) -> String {
        match judge(&lane(), ledger, pods, workers) {
            Ok(()) => "OPEN".into(),
            Err(e) => format!("{e:#}"),
        }
    }

    /// THE CUTOVER, minute by minute (review 3c9c026b F1): four workers
    /// admitted under the old float of 10 still stand when checks v3
    /// publishes. The lane opens only when what they hold is back within
    /// the new float of 5, on the ledger AND on the host.
    #[test]
    fn the_lane_stays_shut_until_the_old_workers_have_left_its_host() {
        // Just published, and nothing drawn: a claim that read the old
        // rows may still commit.
        for minute in [0, 9] {
            let why = refusal(&ledger(minute, 0), &pods(0..0), &bound(0..0));
            assert!(why.contains("has stood"), "minute {minute}: {why}");
        }
        // Settled. Four claims, then three: past the float either way.
        for n in [4, 3] {
            let why = refusal(&ledger(20, n), &pods(0..n), &bound(0..n));
            assert!(
                why.contains("claims admitted before") && why.contains("`engineering`"),
                "{n} claims: {why}"
            );
        }
        // Two claims left, and the pods of the two that ended still run.
        let why = refusal(&ledger(30, 2), &pods(0..4), &bound(0..2));
        assert!(why.contains("dev-build-2, dev-build-3 stand on"), "{why}");
        // No claim at all and three pods.
        let why = refusal(&ledger(30, 0), &pods(0..3), &bound(0..0));
        assert!(why.contains("dev-build-0"), "{why}");
        // One worker is claimed and one lingers: 5 of the 5 the rows float.
        // It opened here until review e6938d44 F3, on the 2.5 no claim
        // drew, which the next claim may.
        let why = refusal(&ledger(35, 1), &pods(0..2), &bound(0..1));
        assert!(why.contains("dev-build-1 stand on w-1"), "{why}");
        // The host as its rows describe it, and it stays open.
        assert_eq!(refusal(&ledger(40, 2), &pods(0..2), &bound(0..2)), "OPEN");
        assert_eq!(refusal(&ledger(40, 0), &pods(0..0), &bound(0..0)), "OPEN");
    }

    /// A CLAIM THAT ARRIVES AFTER THE LAUNCH DECISION (review e6938d44 F3).
    /// The rows float two workers beside a check. The door admits a third
    /// worker's claim as soon as one of the two gives its own back, whether
    /// or not that worker's pod has gone.
    #[test]
    fn a_later_claim_puts_no_third_worker_beside_a_running_check() {
        // The reviewer's order: one worker claimed and one lingering when
        // the check asks. The claim after it is legal, and with it three
        // workers would stand there, so the check does not start.
        assert_ne!(refusal(&ledger(40, 1), &pods(0..2), &bound(0..1)), "OPEN");

        // The same excess reached from a host the check may start on. Two
        // claimed workers, and the check launches.
        assert_eq!(refusal(&ledger(40, 2), &pods(0..2), &bound(0..2)), "OPEN");
        // Worker 1 gives its claim back and its pod lingers. The books say
        // a new claim is within the rows, so the door grants run 2 one...
        let books = ledger(50, 2);
        let line: Vec<Level> = serde_json::from_value(books["pools"][0]["line"].clone()).unwrap();
        assert!(
            line.iter().all(|l| l.borrowed().unwrap() == Amount::zero()),
            "two claims are within the rows: {line:?}"
        );
        // ...and pod 1, which no claim accounts for, still stands there:
        // what the controller refuses to add run 2's worker beside
        // (test_an_old_client_adds_no_third_worker_beside_a_check).
        assert_eq!(
            uncounted(&pods(0..2), &bound(0..1), "w-1").unwrap(),
            ["dev-build-1"]
        );
    }

    /// A cluster that takes one Job, answers it back under `uid`, and
    /// deletes it or not. Every call and its input land in the file.
    fn cluster(name: &str, uid: &str, delete: &str) -> (std::path::PathBuf, Kubectl) {
        let dir = boss_testing::scratch_dir(name);
        let (program, said) = (dir.join("kubectl"), dir.join("said"));
        boss_testing::write_exec(
            &program,
            &format!(
                "#!/bin/sh\nshift 2\necho \"$*\" >> '{0}'\ncase \"$1\" in\n\
                 create) cat > /dev/null;;\n\
                 get) echo '{{\"metadata\":{{\"name\":\"check-lane-7\",\"uid\":\"{uid}\"}}}}';;\n\
                 delete) cat >> '{0}'; echo >> '{0}'; {delete};;\nesac\n",
                said.display()
            ),
        );
        let client = Kubectl {
            program: program.display().to_string(),
            ..Kubectl::default()
        };
        (said, client)
    }

    /// What [`settled`] makes of one read of the host.
    fn looked(ledger: &Value, pods: &Value, workers: &BTreeSet<String>) -> Result<Settled> {
        judge(&lane(), ledger, pods, workers).map(|()| Settled(()))
    }

    /// F6 (review 33e54743), the claimed half, in both orders. Two claimed
    /// workers stand when the check first looks. Worker 1 gives its claim
    /// back, its pod lingers, and run 2 is granted that room.
    #[tokio::test]
    async fn a_check_and_a_worker_that_both_read_first_are_never_both_kept() {
        let before = || looked(&ledger(40, 2), &pods(0..2), &bound(0..2));
        let after = || looked(&ledger(41, 2), &pods(0..2), &bound(0..1));
        assert!(before().is_ok() && after().is_err());

        // THE WORKER'S READ CAME FIRST: run 2's controller saw no check, so
        // its worker comes. The claim changed hands before the Job stood,
        // and the read after the create sees it.
        let (said, client) = cluster("check-host-worker-first", "uid-7", "exit 0");
        let looks = std::cell::Cell::new(0);
        let look = async || {
            looks.set(looks.get() + 1);
            // The Job stands before the second read, never after it.
            let made = std::fs::read_to_string(&said).unwrap_or_default();
            assert_eq!(made.contains("create"), looks.get() == 2, "{made}");
            if looks.get() == 1 { before() } else { after() }
        };
        let error = launched(&client, "m", "check-lane-7", look).await;
        let error = error.expect_err("the check yields");
        assert!(error.is::<crate::check::NotJudged>(), "{error:#}");
        let told = format!("{error:#}");
        for part in ["(uid uid-7) was withdrawn", "dev-build-1 stand on w-1"] {
            assert!(told.contains(part), "{part:?} missing: {told}");
        }
        assert!(!told.contains("nothing was created"), "{told}");
        // It withdrew the Job it created, under that Job's own uid.
        let calls = std::fs::read_to_string(&said).unwrap();
        let mut lines = calls.lines().skip_while(|l| !l.starts_with("delete"));
        assert_eq!(
            lines.next(),
            Some("delete --raw=/apis/batch/v1/namespaces/boss-dev/jobs/check-lane-7 -f -")
        );
        let options: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(options["preconditions"], json!({"uid": "uid-7"}));

        // THE CHECK CAME FIRST: both of its reads were over before the claim
        // changed hands. It is kept, and the controller, which now sees it,
        // refuses run 2 (test_an_old_client_adds_no_third_worker_beside_a_check).
        let (said, client) = cluster("check-host-check-first", "uid-7", "exit 0");
        let kept = launched(&client, "m", "check-lane-7", async || before()).await;
        kept.expect("kept");
        assert!(!std::fs::read_to_string(&said).unwrap().contains("delete"));
    }

    /// Only the lane read open twice keeps a check, and each other end says
    /// which it was.
    #[tokio::test]
    async fn a_check_whose_second_read_fails_is_withdrawn_or_said_to_stand() {
        let unread = || Err(anyhow!("what still runs on w-1 could not be read"));
        let ends = async |name: &str, uid: &str, delete: &str, first: bool| {
            let (said, client) = cluster(name, uid, delete);
            let looks = std::cell::Cell::new(0);
            let look = async || {
                looks.set(looks.get() + 1);
                if first && looks.get() == 1 {
                    Ok(Settled(()))
                } else {
                    unread()
                }
            };
            let end = launched(&client, "m", "check-lane-7", look).await;
            let told = format!("{:#}", end.expect_err("no check is kept"));
            assert!(told.contains("could not be read"), "{told}");
            (told, std::fs::read_to_string(&said).unwrap_or_default())
        };
        let (told, calls) = ends("check-host-unread-first", "u", "exit 0", false).await;
        assert!(
            told.contains("nothing was created") && calls.is_empty(),
            "{told} {calls}"
        );
        let (told, _) = ends("check-host-unread-again", "u", "exit 0", true).await;
        assert!(told.contains("was withdrawn"), "{told}");
        // The withdrawal refused, or a Job with no uid read back: it stands.
        let (told, _) = ends("check-host-kept", "u", "echo Conflict >&2; exit 1", true).await;
        assert!(
            told.contains("may still stand") && told.contains("Conflict"),
            "{told}"
        );
        let (told, calls) = ends("check-host-no-uid", "", "exit 0", true).await;
        assert!(
            told.contains("may still stand") && !calls.contains("delete"),
            "{told} {calls}"
        );
    }

    /// The Job `boss check` renders is on its lane's host, and any that may
    /// stand elsewhere, or does not say, is not shown to be.
    #[test]
    fn a_job_is_on_a_host_only_when_it_can_be_on_no_other() {
        let on = |values: Value, operator: &str| {
            json!({"matchExpressions": [{"key": "kubernetes.io/hostname",
                "operator": operator, "values": values}]})
        };
        let job = |terms: Value| {
            json!({"spec": {"template": {"spec": {"affinity": {"nodeAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution":
                    {"nodeSelectorTerms": terms}}}}}}})
        };
        let ask = crate::check::Ask {
            check: boss_jobs::check_request::Check::Tests,
            branch: "feat/x",
            crates: &["boss-jobs".to_string()],
            run: None,
        };
        let (template, scripts) = (crate::check::TEMPLATE, &crate::check::SCRIPTS);
        let rendered = crate::check::render(
            template,
            scripts,
            &ask,
            &lane(),
            &crate::check::gate_image().unwrap(),
        );
        let rendered: Value = yaml_serde::from_str(&rendered.expect("renders")).unwrap();
        assert!(pinned_to(&rendered, "w-1") && !pinned_to(&rendered, "w-4"));
        assert!(pinned_to(&job(json!([on(json!(["w-1"]), "In")])), "w-1"));
        for elsewhere in [
            json!({}),
            job(json!([])),
            job(json!([on(json!(["w-1", "w-4"]), "In")])),
            job(json!([on(json!(["w-1"]), "NotIn")])),
            job(json!([on(json!(["w-1"]), "In"), on(json!(["w-4"]), "In")])),
        ] {
            assert!(!pinned_to(&elsewhere, "w-1"), "{elsewhere}");
        }
    }

    /// The runs as the list answers `pick`, each `(opened, holds, mark)`.
    fn runs(of: &[(i64, bool, Option<&str>)]) -> Value {
        json!({"data": of.iter().map(|(opened, holds, mark)| {
            let mut picked = json!({});
            if *holds {
                picked["worker_session.session"] = json!("dev-build-0123456789abcdef");
            }
            if let Some(mark) = mark {
                picked["worker_session.beside_a_check"] = json!(mark);
            }
            json!({"id": run(1), "opened_at": at(*opened), "picked": picked})
        }).collect::<Vec<_>>()})
    }

    /// CLIENTS AND CONTROLLERS OF MIXED AGE (review 4627c18d F4). A check
    /// starts only on the record of a controller that asks 4 again of every
    /// worker, whichever client brought it.
    #[test]
    fn no_check_starts_on_a_controller_that_lets_any_worker_join_it() {
        let kept = Some(MARK.1);
        let why = |of: &[_]| guarded(&runs(of)).err().map(|e| format!("{e:#}"));
        // The rows are live, and the dev pod still runs the older one.
        let old = why(&[(2, true, None), (1, true, None)]).expect("shut");
        assert!(old.contains("older than this lane"), "{old}");
        // The first worker the new one admits opens the lane by itself, and
        // a run with no worker says nothing either way.
        assert_eq!(
            why(&[(3, false, None), (2, true, kept), (1, true, None)]),
            None
        );
        // The newest, not the first listed, and not any.
        assert!(why(&[(1, true, kept), (2, true, None)]).is_some());
        assert!(why(&[(2, true, Some("something else"))]).is_some());
        // Nothing read is no answer.
        for unread in [runs(&[]), runs(&[(1, false, None)]), json!({})] {
            assert!(guarded(&unread).is_err(), "{unread}");
        }
    }

    /// The mark is spelled in the controller too: held equal, and written
    /// in the receipt every client copies.
    #[test]
    fn the_mark_is_the_one_the_published_controller_writes() {
        // Read when the test runs: the image compiles this crate without it.
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let source = std::fs::read_to_string(repo.join("infra/dev/dev-build.py")).unwrap();
        assert!(source.contains(&format!("BESIDE_A_CHECK = \"{}\"\n", MARK.1)));
        assert!(source.contains(&format!("{{\"{}\": BESIDE_A_CHECK}}", MARK.0)));
        assert!(source.contains(&format!("CHECK_STATION = \"{STATION}\"\n")));
        assert!(source.contains(&format!("WORKER_PODS = \"{WORKER_PODS}\"\n")));
        assert!(source.contains(&format!("CHECK_JOBS = \"{}\"\n", crate::check::JOB_APP)));
    }

    /// An unread ledger is never an empty one.
    #[test]
    fn a_ledger_not_read_whole_keeps_the_lane_shut() {
        let whole = ledger(40, 0);
        assert_eq!(refusal(&whole, &pods(0..0), &bound(0..0)), "OPEN");
        let mut broken: Vec<(&str, Value)> = vec![("no body", json!({}))];
        for (key, value) in [
            ("complete", json!(false)),
            ("basis", json!("projection")),
            ("station", json!("gates")),
            ("total_claims", json!(1)),
            ("total_pools", json!(2)),
            ("claims", json!(null)),
            ("pools", json!([])),
            ("station_rows", json!([])),
            ("read_finished_at", json!(null)),
        ] {
            let mut l = whole.clone();
            l[key] = value;
            broken.push((key, l));
        }
        for (what, value) in [
            ("unavailable", json!("capacity-unknown")),
            ("line", json!([])),
            ("line", json!(null)),
        ] {
            let mut l = whole.clone();
            l["pools"][0][what] = value;
            broken.push((what, l));
        }
        for (what, l) in broken {
            assert_ne!(refusal(&l, &pods(0..0), &bound(0..0)), "OPEN", "{what}");
        }
        assert_ne!(refusal(&whole, &json!({}), &bound(0..0)), "OPEN");
    }

    /// The lane and the ledger must be of one `checks` row.
    #[test]
    fn a_ledger_read_under_another_checks_row_keeps_the_lane_shut() {
        let other = Lane {
            version: lane().version + 1,
            ..lane()
        };
        let why = judge(&other, &ledger(40, 0), &pods(0..0), &bound(0..0)).unwrap_err();
        assert!(why.to_string().contains("was read under"), "{why}");
        let other = Lane {
            millis: 3000,
            ..lane()
        };
        assert!(judge(&other, &ledger(40, 0), &pods(0..0), &bound(0..0)).is_err());
    }

    #[test]
    fn a_pod_counts_wherever_it_may_still_stand() {
        let mut pod = pods(0..1)["items"][0].clone();
        assert!(stands_on(&pod, "w-1") && !stands_on(&pod, "w-4"));
        // Terminating is a timestamp, not a phase: it still holds its room.
        pod["metadata"]["deletionTimestamp"] = json!("2026-12-25T00:00:00Z");
        assert!(stands_on(&pod, "w-1"));
        for ended in ["Succeeded", "Failed"] {
            let mut pod = pod.clone();
            pod["status"]["phase"] = json!(ended);
            assert!(!stands_on(&pod, "w-1"), "{ended}");
        }
        // Not placed yet: the host its claim put it on, or any at all.
        pod["spec"]["nodeName"] = Value::Null;
        assert!(stands_on(&pod, "w-1"));
        let to = |node: &str| {
            json!({"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {
                "nodeSelectorTerms": [{"matchExpressions": [
                    {"key": "kubernetes.io/hostname", "operator": "In", "values": [node]},
                ]}],
            }}})
        };
        pod["spec"]["affinity"] = to("w-4");
        assert!(!stands_on(&pod, "w-1"));
        pod["spec"]["affinity"] = to("w-1");
        assert!(stands_on(&pod, "w-1"));
        // What the controller gives a worker no claim places (`check_hosts`).
        let named = "/nodeAffinity/requiredDuringSchedulingIgnoredDuringExecution/\
                     nodeSelectorTerms/0/matchExpressions/0/operator";
        *pod["spec"]["affinity"].pointer_mut(named).unwrap() = json!("NotIn");
        assert!(!stands_on(&pod, "w-1") && stands_on(&pod, "w-4"));
    }

    /// Which pods a claim accounts for comes off the claim's own run.
    #[test]
    fn a_claims_worker_is_read_off_its_run() {
        let mut l = ledger(40, 2);
        assert_eq!(
            drawing_runs(&l, "w-1").unwrap(),
            BTreeSet::from([run(0), run(1)])
        );
        assert!(drawing_runs(&l, "w-4").unwrap().is_empty());
        l["claims"][1]["run"] = Value::Null;
        assert_eq!(drawing_runs(&l, "w-1").unwrap(), BTreeSet::from([run(0)]));
        l["claims"][0]["run"] = json!("../stations");
        assert!(drawing_runs(&l, "w-1").is_err());
        let packet = json!({"metadata": {"worker_session": {"native": {"job_uid": "job-0"}}}});
        assert_eq!(worker_job(&packet), Some("job-0".into()));
        assert_eq!(worker_job(&json!({"metadata": {}})), None);
    }
}
