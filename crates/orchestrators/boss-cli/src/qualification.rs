//! A NONAUTHOR QUALIFIES A LANDED CAR FROM A RUN OF ITS OWN (design
//! 4943a537, David 2026-11-30, Q1 to Q3 as proposed; backlog 9df91203).
//!
//! WHY. A car's `proven` step is the probe shed's to claim (design
//! ccfe87ff) and sits on the held ship-a-change row, so no agent run can
//! be opened on it, and a claim that needs a fixture, a browser or an
//! isolated API could be proven by nobody: measured 2026-11-30 on
//! 77fb2bb2, a46757ac, b622b21a, 3aa1fc10, 5b6ed675 and 2e942f5b. The
//! other half of the same measurement is that nothing in the hand door
//! refused the AUTHOR: `boss prove` read no builder.
//!
//! WHAT IS HERE. Two doors over one judgement of who and what:
//!
//! - [`open`], behind `boss dispatch <car> --qualify`: judges the car and
//!   the caller BEFORE anything is filed, then files (or finds) the one
//!   `car-qualification` packet open for the car, whose `qualify` step
//!   `boss dispatch` hands out as it hands out any reviewer step.
//! - [`admit`] and [`Candidate::stands_at`], behind `boss prove`: on a car
//!   that carries a `proof_event` and no registered probe, a hand proof
//!   is recorded only from such a run, for everyone (Q1), and every
//!   requirement is judged before the probe is launched.
//!
//! WHAT IT TOUCHES NOTHING OF. A car with a registered probe, the
//! unattended door, `--recheck`, `--record-probe`, `--disproved` and
//! `--dry-run` outside a qualification run: each reads and writes exactly
//! what it did. `proven` is never claimed here, so the shed's capacity is not
//! drawn.
//!
//! FAILS CLOSED (builder rule 21.2). Every read that does not answer is a
//! refusal. An absent builder is not an independent one, and neither is a
//! builder no single agents row names.
//!
//! WHERE IT STOPS. These are the CLI's checks. A raw jobs-API write by a
//! platform-admin can still complete `proven`, as before; the server's
//! half is the design's second car (item c81e3004).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::steps::Wire;
use boss_jobs::car_release::{BuilderActor, ExecutorRecordReader, read_builder_actor};

use boss_jobs::car_qualification::{self as set, Ending, event_bound};
/// The protocol and its one working step, spelled where the rule that
/// ends a packet reads them too.
pub(crate) use boss_jobs::car_qualification::{KIND, STEP};

/// The key a proof recorded from a qualification run carries it under.
pub(crate) const PROOF_KEY: &str = "qualification";

const HEALTH: &str = "/api/jobs/health";

fn text<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// PURE: may a qualification of `car` be opened at all (D2)? The car's
/// `proven` is READY, not active: an active one is the probe shed's.
/// What the car can leave the set by is judged where the rule that ends
/// its packet judges it ([`set::left_the_set`]).
pub(crate) fn admissible(car: &Value) -> Result<&str> {
    if text(car, "/kind") != Some(boss_jobs::regions::CAR_KIND) {
        bail!("it is not an open {} car", boss_jobs::regions::CAR_KIND);
    }
    if let Some(left) = set::left_the_set(car) {
        bail!("{left}");
    }
    if text(car, "/metadata/merged") != Some("true") {
        bail!("the car has not merged, so there is nothing landed to qualify");
    }
    let Some(merge_ref) = crate::prove::car_merge_ref(car) else {
        bail!("the car records no readable merge_ref, so no commit can be shown to carry it");
    };
    let status = crate::prove::proven_step(car, false)?
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("?");
    if status != "ready" {
        bail!("the car's `proven` step is {status}, and only a ready one is qualified");
    }
    Ok(merge_ref)
}

/// The car's builder, and the one id the agents registry gives it. Both
/// doors ask this, so neither can read a builder the other would refuse.
struct Builder {
    actor: BuilderActor,
    id: String,
    agents: Vec<Value>,
}

async fn builder_of(wire: &Wire, car: &Value) -> Result<Builder> {
    let actor = read_builder_actor(wire, car)
        .await
        .context("the car's builder cannot be read, so nobody can be told apart from it")?;
    if actor == BuilderActor::default() {
        bail!(
            "the car records no builder (neither built_by nor a builder run), and an absent \
             builder does not count as independent"
        );
    }
    let agents = wire
        .release_actor_rows()
        .await
        .context("the agents registry cannot be read")?;
    let mut ids = agents
        .iter()
        .filter_map(|row| text(row, "/id"))
        .filter(|id| actor.ties(id));
    let id = match (ids.next(), ids.next()) {
        (Some(id), None) => id.to_string(),
        _ => bail!(
            "no single agents-registry row names the car's builder, so a caller cannot be told \
             apart from it"
        ),
    };
    Ok(Builder { actor, id, agents })
}

/// Refuse the caller the registry ties to the builder, and a caller it
/// does not name at all: "not the builder" is a fact about a known actor.
fn refuse_the_author(builder: &Builder, caller: &str) -> Result<String> {
    if builder.actor.ties(caller) {
        bail!(
            "{caller} is {} in the agents registry, and {} built this car: an author does not \
             qualify its own change, from any run, alias or seat",
            builder.id,
            builder.id
        );
    }
    let Some(me) = crate::dispatch::resolve_agent(&builder.agents, caller) else {
        bail!(
            "the agents registry gives {caller} no single row, so it cannot be told apart from \
             the car's builder {}",
            builder.id
        );
    };
    if builder.actor.ties(&me) {
        bail!("{caller} is {me}, and {me} built this car");
    }
    Ok(me)
}

/// The commit the jobs API says it runs.
async fn served_commit(wire: &Wire) -> Result<String> {
    let health = wire
        .call(reqwest::Method::GET, HEALTH, None)
        .await
        .context("the served build cannot be read")?
        .context("the served build read answered no body")?;
    text(&health, "/capabilities/commit")
        .filter(|sha| is_full_sha(sha))
        .map(str::to_string)
        .context("the jobs API's health names no full commit")
}

/// The qualification packet [`open`] leaves for the car.
#[derive(Debug)]
pub(crate) struct Opened {
    pub(crate) id: String,
    /// Whether this call filed it; `false` is the one already open.
    pub(crate) filed: bool,
}

/// Open the qualification of the car `car_id` for `caller`, or find the
/// one already open. `carries(merge_ref, commit)` answers whether the
/// commit holds the car's merge, from the checkout.
///
/// EVERY REFUSAL COMES BEFORE THE FIRST WRITE. The jobs API's own fence
/// (`open_per_subject`, the subject being the car) is what makes it one
/// open packet per car; the read here only finds the one there is. A
/// found packet whose `qualify` nobody has taken, and which names a
/// commit the jobs API no longer serves, ends `not-yet` and the next one
/// names the served commit: its run would otherwise be bound at a commit
/// no installed reading names (Q2), and end `not-yet` every time.
///
/// WHY IT ENDS AND IS NOT MOVED (backlog d5676e2d, N4). Until 2026-12-01
/// the packet's commit was rewritten in place by a plain merge, after a
/// read that found the step unclaimed. A claim in between bound its
/// worker at the old commit, and `boss prove` then refused it: one run
/// spent. No write of the packet's own metadata can be conditional on its
/// step, so the write that is ([`set::ending`]) is the one made: on the
/// status and holder read here, under the compare a claim takes.
pub(crate) async fn open(
    wire: &Wire,
    car_id: &str,
    caller: &str,
    owner: &str,
    carries: impl Fn(&str, &str) -> Result<bool>,
) -> Result<Opened> {
    use reqwest::Method;
    let refused = format!(
        "REFUSED — no qualification of car {} is opened; nothing was filed",
        short(car_id)
    );
    let car = wire
        .call(Method::GET, &format!("/api/jobs/{car_id}"), None)
        .await
        .and_then(|car| car.context("the car read returned no body"))
        .with_context(|| refused.clone())?;
    let merge_ref = admissible(&car).with_context(|| refused.clone())?;
    let builder = builder_of(wire, &car)
        .await
        .with_context(|| refused.clone())?;
    refuse_the_author(&builder, caller).with_context(|| refused.clone())?;
    let commit = served_commit(wire).await.with_context(|| refused.clone())?;
    if !carries(merge_ref, &commit).with_context(|| refused.clone())? {
        bail!(
            "{refused}: the served commit {commit} does not carry the car's merge {merge_ref}, so \
             the change is not converged there"
        );
    }
    if let Some(found) = the_one_open(wire, car_id)
        .await
        .with_context(|| refused.clone())?
    {
        let id = text(&found, "/id")
            .context("the open qualification has no id")
            .with_context(|| refused.clone())?
            .to_string();
        let named = text(&found, "/metadata/built_by").unwrap_or_default();
        if text(&found, "/metadata/car") != Some(car_id) || named != builder.id {
            bail!(
                "{refused}: packet {id} is open on this car and does not name it and its builder \
                 {} as they read now; end that packet first",
                builder.id
            );
        }
        let status = step(&found, STEP).and_then(|s| text(s, "/status"));
        let stale = text(&found, "/metadata/commit") != Some(commit.as_str());
        match set::unheld(&found).filter(|_| stale) {
            Some(waiting) => {
                if end_stale(wire, &id, waiting, &found, &commit).await? == Ending::Taken {
                    bail!(
                        "{refused}: packet {id} stands open on this car and was taken as this \
                         read it, so it keeps the commit it names"
                    );
                }
                // Said before the writes that may not follow it.
                eprintln!(
                    "boss dispatch: packet {id} ended not-yet, at a commit the jobs API no longer \
                     serves; the next is filed at {commit}"
                );
                closed(wire, &id).await?;
            }
            None if status == Some("completed") => closed(wire, &id).await?,
            None => return Ok(Opened { id, filed: false }),
        }
    }
    let title: String = format!(
        "Qualify car {}: {}",
        short(car_id),
        crate::envelope::job_title(&car).unwrap_or("(untitled)")
    )
    .chars()
    .take(200)
    .collect();
    let mut body = crate::job::envelope(
        KIND,
        &title,
        None,
        Some(car_id),
        owner,
        Some(json!({
            "car": car_id,
            boss_jobs::car::BUILT_BY: builder.id,
            "merge_ref": merge_ref,
            "commit": commit,
        })),
    );
    // The car's priority as served, word or number, carried on as it reads
    // and serialised as the door reads it: a legacy const as its word, any
    // other number as itself (design 67f17da0 D3; review c60157e0 F3: read
    // as a string, a car served 800 filed its qualification at standard).
    // A car with no readable priority keeps the envelope's standard.
    if let Some(p) = boss_core::priority::on_wire(&car["priority"]) {
        body["priority"] = json!(p);
    }
    let created = crate::job::create_if_no_open_subject(wire, KIND, car_id, body)
        .await
        .context("filing the qualification packet")?;
    let id = text(&created, "/id")
        .context("the create returned no id, so a qualification packet may stand open on this car")?
        .to_string();
    Ok(Opened { id, filed: true })
}

/// End the packet `id`, which nobody holds and which names a commit the
/// jobs API no longer serves, through its own `not-yet` terminal.
async fn end_stale(
    wire: &Wire,
    id: &str,
    waiting: &Value,
    packet: &Value,
    served: &str,
) -> Result<Ending> {
    let sid = text(waiting, "/id")
        .with_context(|| format!("packet {id}'s `{STEP}` step has no id; nothing was written"))?;
    let findings = format!(
        "No run held this packet, and the commit it names ({}) is not the one the jobs API serves \
         ({served}), so a worker bound at it could prove nothing (design 4943a537 Q2). Nothing of \
         the car was judged. Ended by `boss dispatch <car> --qualify`, which files the next packet \
         at the served commit.",
        text(packet, "/metadata/commit").unwrap_or("none")
    );
    let request = set::ending(waiting, "not-yet", &findings, uuid::Uuid::new_v4());
    let path = format!("/api/jobs/{id}/steps/{sid}/complete-if");
    let (status, bytes) = wire
        .call_answering(reqwest::Method::POST, &path, Some(request))
        .await
        .with_context(|| {
            format!("whether packet {id} was ended is not known; run the same command again")
        })?;
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    set::answer(status.as_u16(), &body).with_context(|| {
        format!(
            "packet {id} stands open on this car at a commit the jobs API no longer serves, and \
             ending it answered {status}: {}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

/// How long [`closed`] waits, and how often it asks.
const CLOSES: (u32, std::time::Duration) = if cfg!(test) {
    (3, std::time::Duration::from_millis(1))
} else {
    (40, std::time::Duration::from_millis(250))
};

/// Wait for the ended packet `id` to close: its terminal is a marker the
/// dispatcher completes (0.2 s on 3bfe8d3f, 2026-12-01), and the server's
/// one-open-packet fence stands until then.
async fn closed(wire: &Wire, id: &str) -> Result<()> {
    let (asks, every) = CLOSES;
    for _ in 0..asks {
        let packet = wire
            .call(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
            .await
            .with_context(|| format!("packet {id} has ended and cannot be read back"))?
            .with_context(|| format!("packet {id} has ended and read back empty"))?;
        if text(&packet, "/status") == Some("closed") {
            return Ok(());
        }
        tokio::time::sleep(every).await;
    }
    bail!(
        "packet {id} has ended and its close is not recorded yet, so no other can be filed on \
         this car; run the same command again"
    )
}

fn step<'a>(packet: &'a Value, slug: &str) -> Option<&'a Value> {
    crate::envelope::steps(packet)
        .into_iter()
        .find(|s| text(s, "/spec_slug") == Some(slug))
}

/// The open qualification of `car_id`, judged here as well as in the
/// query: a server that ignored the filter cannot hand back another
/// car's, and a short page is not "none".
async fn the_one_open(wire: &Wire, car_id: &str) -> Result<Option<Value>> {
    let body = wire
        .call(
            reqwest::Method::GET,
            &format!("/api/jobs?kind={KIND}&status=open&subject_id={car_id}&full=true&limit=50"),
            None,
        )
        .await
        .context("the open qualifications cannot be read")?
        .context("the open qualifications answered no body")?;
    let total = body.get("total").and_then(Value::as_u64);
    let rows = crate::train::rows(Some(body))?;
    if total != Some(rows.len() as u64) {
        bail!("the open qualifications did not read back whole");
    }
    let mut open = rows.into_iter().filter(|row| {
        text(row, "/kind") == Some(KIND)
            && text(row, "/status") == Some("open")
            && (text(row, "/subject/id") == Some(car_id)
                || text(row, "/metadata/car") == Some(car_id))
    });
    match (open.next(), open.next()) {
        (found, None) => Ok(found),
        (Some(a), Some(b)) => bail!(
            "two qualifications stand open on this car ({} and {}); end one first",
            text(&a, "/id").unwrap_or("?"),
            text(&b, "/id").unwrap_or("?")
        ),
        (None, Some(_)) => bail!("the open qualifications did not read back in order"),
    }
}

/// Where a hand proof stands: whose shell, which run it says it is, and
/// what this process and this host are. Taken once at the CLI's edge, so
/// a test states each rather than inheriting it.
pub(crate) struct Door {
    pub(crate) wire: Wire,
    pub(crate) base: String,
    pub(crate) caller: Option<String>,
    /// `BOSS_AGENT_RUN`.
    pub(crate) run: Option<String>,
    /// Whether a probe of this process runs in a dev worker.
    pub(crate) forwards: bool,
    /// What this process's own `boss --version` says, and its commit:
    /// on the pod, the installed build (Q2's second reading).
    pub(crate) version: String,
    pub(crate) built_from: String,
    /// Where the probe runs; `None` is this process's own directory.
    pub(crate) cwd: Option<std::path::PathBuf>,
}

impl Door {
    pub(crate) fn here(base: String) -> Result<Self> {
        let caller = crate::identity::caller();
        Ok(Self {
            caller: caller.as_ref().map(|c| c.id.clone()),
            wire: Wire::at(base.clone(), caller)?,
            base,
            run: std::env::var(crate::gate::AGENT_RUN_ENV)
                .ok()
                .map(|run| run.trim().to_string())
                .filter(|run| !run.is_empty()),
            forwards: crate::door_env::isolation_forwards(),
            version: crate::built_from::version().to_string(),
            built_from: crate::built_from::built_from().to_string(),
            cwd: None,
        })
    }
}

/// A hand proof of an event-bound car that the record admits: all that is
/// left to judge is the tree the probe will read ([`Self::stands_at`]).
#[derive(Debug)]
pub(crate) struct Candidate {
    commit: String,
    pod: String,
    record: Value,
}

/// What the worker answered about the tree a probe would read, asked
/// through the route the probe itself would take.
#[derive(Debug, Default)]
pub(crate) struct Tree {
    pub(crate) head: String,
    pub(crate) pod: String,
    /// `git status` of the tracked files; empty is the commit's own bytes.
    pub(crate) changed: String,
    pub(crate) unreadable: Vec<String>,
}

impl Candidate {
    /// PURE: the record the proof carries, when the probe would read this
    /// run's OWN worker at exactly the packet's commit.
    ///
    /// The pod's name is asked of the worker because the controller
    /// admits a bound tree no run owns: the run on its environment is
    /// refused another run's tree, and this closes the tree that names
    /// nobody.
    pub(crate) fn stands_at(&self, forwards: bool, tree: &Tree) -> Result<Value> {
        let why = if !forwards {
            Some("no dev worker runs a probe here, and this one would run on this host".to_string())
        } else if let Some(first) = tree.unreadable.first() {
            Some(format!("the worker's tree cannot be read ({first})"))
        } else if tree.pod != self.pod {
            Some(format!(
                "the probe would run in {:?}, and this run's worker is {}",
                tree.pod, self.pod
            ))
        } else if tree.head != self.commit {
            Some(format!(
                "the worker's tree is at {:?}, and the packet qualifies {}",
                tree.head, self.commit
            ))
        } else if !tree.changed.is_empty() {
            Some(format!(
                "the worker's tree is {} with tracked files changed:\n{}",
                self.commit, tree.changed
            ))
        } else {
            None
        };
        match why {
            Some(why) => Err(refused(&why)),
            None => Ok(self.record.clone()),
        }
    }
}

fn refused(why: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "QUALIFICATION REFUSED — {why}.\n\nNothing ran and nothing is recorded (design 4943a537 \
         D4). A refusal is an answer: end the packet's `{STEP}` step with it."
    )
}

/// The sentence a hand proof of an event-bound car gets outside a
/// qualification run: everyone's, the author's included (Q1).
fn only_from_a_run(car_id: &str, event: &str) -> String {
    format!(
        "REFUSED — car {} is EVENT-BOUND with no registered probe, so its proof is recorded only \
         from a qualification run (design 4943a537 Q1, David 2026-11-30): by an agent the \
         registry does not tie to its builder, in a worker at the converged commit. A proof by \
         hand here is refused to everyone, the author included. Nothing ran and nothing is \
         recorded.\n\n  the event: {event}\n  qualify it: boss dispatch {car_id} --qualify\n  \
         rehearse a probe: the same command with --dry-run\n  let the forge prove it: boss prove \
         {car_id} --record-probe --probe '<cmd>' --expect '<string>' --verified-file <file>",
        short(car_id)
    )
}

/// The run `run` names and its packet, when that packet is a
/// qualification; `None` for a run of any other kind of work.
async fn qualification_run(wire: &Wire, run: &str) -> Result<Option<(Value, Value)>> {
    if !boss_jobs::car_release::looks_like_uuid(run) {
        bail!("BOSS_AGENT_RUN={run:?} is not a full run id");
    }
    let get = |id: String| async move {
        wire.call(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
            .await
            .and_then(|job| job.context("the read returned no body"))
    };
    let job = get(run.to_string())
        .await
        .with_context(|| format!("run {run} cannot be read"))?;
    if text(&job, "/id") != Some(run) || text(&job, "/kind") != Some(crate::dispatch::RUN_KIND) {
        return Ok(None);
    }
    let Some(packet) = text(&job, "/metadata/packet").map(str::to_string) else {
        return Ok(None);
    };
    let packet = get(packet.clone())
        .await
        .with_context(|| format!("run {run}'s packet {packet} cannot be read"))?;
    Ok((text(&packet, "/kind") == Some(KIND)).then_some((job, packet)))
}

/// May this hand proof of `car` be recorded? `None` is the door as it
/// always was: a car outside Q1's set, or a dry run outside a
/// qualification run, which records nothing.
pub(crate) async fn admit(door: &Door, car: &Value, dry: bool) -> Result<Option<Candidate>> {
    let named = match &door.run {
        Some(run) => Some(qualification_run(&door.wire, run).await),
        None => None,
    };
    let car_id = text(car, "/id").context("the car has no id")?;
    let Some(event) = event_bound(car) else {
        // Untouched, whatever the run and whether or not it reads. Only a
        // run KNOWN to be a qualification is refused: its one subject is
        // an event-bound car, and no such run existed before this door.
        if let Some(Ok(Some(_))) = named {
            return Err(refused(
                "this car has a registered probe or records no proof_event, and a qualification \
                 run records the proof of neither",
            ));
        }
        return Ok(None);
    };
    match named {
        Some(Ok(Some((run, packet)))) => judge(door, car_id, &run, &packet).await.map(Some),
        _ if dry => {
            eprintln!(
                "boss prove: NOTE — {} is event-bound, and only a qualification run records its \
                 proof (boss dispatch {car_id} --qualify); this dry run records nothing",
                short(car_id)
            );
            Ok(None)
        }
        Some(Err(why)) => bail!(
            "{}\n\nWhether this shell is a qualification run could not be told: {why:#}",
            only_from_a_run(car_id, event)
        ),
        Some(Ok(None)) | None => bail!("{}", only_from_a_run(car_id, event)),
    }
}

/// Every requirement of D4 that the record answers, each one a refusal.
async fn judge(door: &Door, car_id: &str, run: &Value, packet: &Value) -> Result<Candidate> {
    let run_id = text(run, "/id").unwrap_or_default();
    let packet_id = text(packet, "/id").unwrap_or_default();
    let demand = |holds: bool, why: &str| if holds { Ok(()) } else { Err(refused(why)) };
    let caller = door
        .caller
        .as_deref()
        .ok_or_else(|| refused("this shell names no actor"))?;

    demand(
        text(packet, "/status") == Some("open") && text(packet, "/metadata/car") == Some(car_id),
        &format!("packet {packet_id} is not an open qualification of this car"),
    )?;
    let commit = text(packet, "/metadata/commit")
        .filter(|sha| is_full_sha(sha))
        .ok_or_else(|| refused(&format!("packet {packet_id} names no full commit")))?
        .to_string();
    let edge = format!("/metadata/{}", boss_jobs::agent_runs::EDGE_KEY);
    demand(
        step(packet, STEP).is_some_and(|s| {
            text(s, "/status") == Some("active") && text(s, &edge) == Some(run_id)
        }),
        &format!("run {run_id} does not hold packet {packet_id}'s `{STEP}` step"),
    )?;

    // THE CAR AS IT READS NOW, not as a list page read it: its builder,
    // and that it is still in Q1's set.
    let car = door
        .wire
        .call(reqwest::Method::GET, &format!("/api/jobs/{car_id}"), None)
        .await
        .and_then(|car| car.context("the read returned no body"))
        .map_err(|e| refused(&format!("the car cannot be read again ({e:#})")))?;
    demand(
        text(&car, "/metadata/merged") == Some("true") && event_bound(&car).is_some(),
        "the car as it reads now is not a merged, event-bound car without a registered probe",
    )?;
    // The packet was judged to carry the merge when it was opened; a
    // packet filed by another road was not, so it is asked again of the
    // tree this shell stands in, which holds the commit it is bound at.
    let merge_ref = crate::prove::car_merge_ref(&car)
        .ok_or_else(|| refused("the car records no readable merge_ref"))?;
    let here = door
        .cwd
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("."));
    demand(
        crate::dispatch::carries(here, merge_ref, &commit)
            .map_err(|e| refused(&format!("{e:#}")))?,
        &format!("the packet's commit {commit} does not carry the car's merge {merge_ref}"),
    )?;
    let builder = builder_of(&door.wire, &car)
        .await
        .map_err(|e| refused(&format!("{e:#}")))?;
    let me = refuse_the_author(&builder, caller).map_err(|e| refused(&format!("{e:#}")))?;
    builder
        .actor
        .independent(run)
        .map_err(|why| refused(&why))?;

    let building = step(run, crate::dispatch::BUILDING_SLUG);
    demand(
        text(run, "/status") == Some("open")
            && building.is_some_and(|s| {
                text(s, "/status") == Some("active")
                    && text(s, "/assignee_id").is_some_and(|holder| {
                        crate::dispatch::holder_is_caller(holder, caller, &builder.agents)
                    })
            }),
        &format!("run {run_id}'s building step is not active and held by {caller}"),
    )?;
    let receipt = format!("/metadata/{}/run", crate::dispatch_started::RECEIPT_KEY);
    let worker = |key: &str| {
        text(
            run,
            &format!("/metadata/{}/{key}", crate::dispatch_worker::KEY),
        )
    };
    let (Some(session), Some(node), Some(pod)) =
        (worker("session"), worker("node"), worker("native/pod"))
    else {
        return Err(refused(&format!("run {run_id} records no worker")));
    };
    demand(
        text(run, &receipt) == Some(run_id) && worker("run") == Some(run_id),
        &format!("run {run_id} records no worker receipt of its own"),
    )?;
    demand(
        worker("source_head") == Some(commit.as_str()),
        &format!("run {run_id}'s worker was not bound at the packet's commit {commit}"),
    )?;

    // Q2: the proof carries an installed build reading of the same
    // commit, the jobs API's or this pod's own `boss`. Both are read and
    // both are recorded; when neither names the commit, the claim is
    // not-yet here and the registered receipt's (design 236d6dde).
    let served = served_commit(&door.wire)
        .await
        .map_err(|e| refused(&format!("{e:#}")))?;
    demand(
        served == commit || door.built_from == commit,
        &format!(
            "not yet: neither installed reading names the packet's commit {commit} (the jobs API \
             runs {served}, this pod's boss is {})",
            door.built_from
        ),
    )?;
    Ok(Candidate {
        pod: pod.to_string(),
        record: json!({
            "packet": packet_id,
            "run": run_id,
            "agent": me,
            "commit": commit,
            "worker": { "session": session, "node": node, "pod": pod },
            "served_commit": served,
            "pod_boss": { "commit": door.built_from, "version": door.version },
        }),
        commit,
    })
}

#[cfg(test)]
mod tests;
