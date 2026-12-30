//! The one move of a waiting gate request to a host with room
//! (design ba7d80d1, backlog 7fe00359): the writer of the records
//! [`gate_move`] reads. A request is never rebound. The original is
//! withdrawn, and its successor carries the original's own request, made
//! over for the new host, and stands at the original's place.
//!
//! IDLE WHILE THE GATES ROW DECLARES NO `gate_move_after_minutes`: the pass
//! then writes nothing and reads nothing it did not read before. A move begun under a bound since taken away waits, in
//! sight, until a bound is declared again.
//!
//! THE WRITES, IN THIS ORDER, each skipped when the record shows it made:
//! 1. the original's guarded negative claim, naming the move. It and a
//!    launch each expect the other absent, so a request that may have been
//!    sent is never moved, and from here the original never launches;
//! 2. the successor's packet, under the id derived from the original's, so
//!    a later pass finds it rather than filing a second;
//! 3. the successor's submission, which is what the line launches. The
//!    packet of write 2 carries no run, hold or park intent; all of them
//!    arrive here, in one write;
//! 4. for a change whose car is already filed, the car's gate step, given
//!    to the successor, and then the successor's own edge to that step
//!    ([`give_car`]). A successor that has ended is given no car;
//! 5. the original's `withdrawn` verdict, last: while the original is open
//!    its claim says what is still owed, and the next pass resumes there. A
//!    withdrawn gate-run hands back the gate step it holds, and by now the
//!    original holds none, unless its successor ended first.
//!
//! WRITE 5 LETS THE SUCCESSOR GO. The line neither launches nor settles it
//! before that verdict is on the record ([`gate_move::handed_over`]), so no
//! verdict of its own can come before it holds its car.
//!
//! A BEGUN MOVE THAT CANNOT BE FINISHED IS ENDED ([`why_ended`]), so it
//! holds back no other: its run or the run's parent ended, the new host is
//! no gate host any more, or its successor was closed unsubmitted. A
//! successor already filed is withdrawn first, by a guarded claim that
//! expects no submission as a submission expects no claim, so only one of
//! the two is ever made. Then the original's verdict says that none was
//! submitted ([`gate_move::NOT_SUBMITTED`]), which ends its open run.
//!
//! NEVER FATAL. It runs after the line was decided and written down, and
//! an error is on the report; the next pass takes the move up again.
use super::*;
use crate::car_retire::{Judged, patch_step_metadata_expecting, read_via};
use crate::gate::node_binding::{self, GateHost};
use boss_jobs::car;
use boss_jobs::gate_move::{self, HostMove, Room, Waiting};
use supervisor::Report;

const CLAIM: &str = "gate_orphan_claim";
/// What proved [`gate_move::NOT_SUBMITTED`], beside it.
const NOT_SUBMITTED_EVIDENCE: &str = "successor_not_submitted_evidence";
/// Why the original's withdrawal hands its car's gate step back, where its
/// successor did not take it: in the original's verdict receipt.
pub(super) const CAR_NOT_GIVEN: &str = "car_not_given_to_successor";
/// How long a pass may spend on its move. Cut off, the move is one that
/// died between two writes, which the next pass finishes.
const MOVE_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The source keys a successor can carry beside its park intent
/// ([`ParkIntent::clear_patch`]) and what it makes afresh
/// ([`source_claim::MADE_AFRESH`]).
const CARRIED: [&str; 15] = [
    "branch",
    "sha",
    "runner",
    "worktree",
    "delivery_channel",
    "software_tier",
    "software_tiers",
    "agent_run",
    "hold",
    "mode",
    "base",
    "base_main_head",
    "base_standing",
    "gate_queue_selection",
    crate::gate::workflow_scope::OBSERVATION_KEY,
];
/// How many of [`CARRIED`] the successor's packet is filed with, as `boss
/// gate` files one: what names the change, and nothing another rule acts on.
const FILED: usize = 7;
/// The line's own records of a request that has not launched. An attempt
/// is not among them: a request once sent, even to no effect, stays.
const LINE: [&str; 9] = [
    model::KEY,
    model::SUBMISSION,
    "queued_at",
    "queue_heartbeat_at",
    boss_jobs::metadata_immutability::KEY,
    boss_jobs::metadata_immutability::GUARDED_KEY,
    crate::gate::QUEUE_RETAINED,
    boss_jobs::yard::QUEUE_PLACE,
    boss_jobs::fulfils::KEY,
];
/// The selections `boss gate` makes. The dock's, a train's and a lost
/// gate's relaunch are each named by another packet.
const SELECTIONS: [&str; 2] = ["resident-default", "explicit-submit"];

/// What a pass's line leaves for the move after it.
#[derive(Default)]
pub(super) struct Line {
    /// The gates row the pass read; none when it had no request to judge.
    pub(super) station: Option<Value>,
    /// The requests refused at the send for want of room alone, in the
    /// line's order: capacity, the trains and the dock had let each
    /// through. With the acceptance each one's place is read from.
    pub(super) full: Vec<(String, chrono::DateTime<chrono::Utc>)>,
}

/// PURE: why the waiting gate-run `row` stays on its host, `None` when it
/// may go. A list of what a move CAN carry, so a key added later, a train
/// gate's or a trial arm's stays without being named here.
fn stays(row: &Value) -> Option<String> {
    let Some(metadata) = row.get("metadata").and_then(Value::as_object) else {
        return Some("its metadata is unreadable".into());
    };
    let Some(source) = metadata
        .get(model::SUBMISSION)
        .and_then(|accepted| accepted.get("source"))
        .and_then(Value::as_object)
    else {
        return Some("it has no durable submission".into());
    };
    if source.contains_key(gate_move::KEY) {
        return Some("it has already moved, and a request moves once".into());
    }
    if source.get("branch").and_then(Value::as_str) == Some(boss_jobs::full_gate_on_main::BRANCH) {
        return Some("it is main's own gate".into());
    }
    let park = ParkIntent::clear_patch();
    let carried = |key: &str| {
        CARRIED.contains(&key)
            || source_claim::MADE_AFRESH.contains(&key)
            || park.get(key).is_some()
    };
    if let Some(key) = source.keys().find(|key| !carried(key)).or_else(|| {
        metadata
            .keys()
            .find(|key| !carried(key) && !LINE.contains(&key.as_str()))
    }) {
        return Some(format!("it carries `{key}`, which a move does not know"));
    }
    let selection = source.get("gate_queue_selection").and_then(Value::as_str);
    if !selection.is_some_and(|selection| SELECTIONS.contains(&selection)) {
        return Some(format!("it was queued as {selection:?}"));
    }
    if verdict_step(row).is_none() {
        return Some("it has no verdict step, so its move could not end".into());
    }
    if boss_jobs::testing_frame::edge_of(&row["metadata"]).is_some() {
        return Some("it answers a car's Testing frame, which a move does not know".into());
    }
    boss_jobs::fulfils::of(&row["metadata"]).err()
}

/// PURE: the open car that keeps the waiting gate-run `row` on its host,
/// `None` when it may go. `boss gate` hands a car to its gate-run in
/// several writes, the gate-run's own edge last, and a move reads what it
/// takes along off that edge. So a car that names the gate-run, or stands
/// on its branch with its gate unfinished, keeps it until the edge is
/// there and names that car's gate step, held and active.
fn kept_by_a_car<'a>(row: &Value, cars: &'a [Value]) -> Option<&'a str> {
    let packet = row["id"].as_str()?;
    let branch = row.pointer("/metadata/branch").and_then(Value::as_str);
    let edge = boss_jobs::fulfils::of(&row["metadata"]).ok().flatten();
    let handed_over = |held: &Value| {
        car::car_in_gate_run(std::slice::from_ref(held), packet).is_some()
            && car::gate_edge(held, packet) == edge
    };
    cars.iter()
        .find(|car| {
            let on_branch = car.pointer("/metadata/branch").and_then(Value::as_str) == branch;
            let at_its_gate = on_branch
                && !crate::train::step_done(crate::train::find_step(
                    car,
                    car::GATE_SLUG,
                    car::GATE,
                ));
            (at_its_gate || car.to_string().contains(packet)) && !(on_branch && handed_over(car))
        })
        .and_then(|car| car["id"].as_str())
}

/// PURE: the request `moved.from` was accepted with, as `moved.to` makes
/// it on `host`: the same Job under the successor's identity and name,
/// with the host's node, claim, disk kind and floor.
fn rehost(bytes: &[u8], moved: &HostMove, host: &GateHost, namespace: &str) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes)?;
    let from = moved.from.to_string();
    if !text.contains(&from) {
        bail!("the retained request does not name its own packet {from}");
    }
    let mut job: Value = serde_json::from_str(&text.replace(&from, &moved.to.to_string()))?;
    node_binding::unbind(&mut job);
    node_binding::bind(&mut job, host)?;
    finish_request(&mut job, &job_name(&moved.to.to_string())?, namespace)?;
    Ok(serde_json::to_vec(&job)?)
}

fn verdict_step(row: &Value) -> Option<&Value> {
    crate::train::find_step(row, "record-verdict", "Record the receipt")
}

/// The moves this namespace's supervisor began and did not finish: open
/// originals whose claim names a successor and whose verdict is owed.
fn begun<'a>(gates: &'a [Value], namespace: &str) -> Vec<&'a str> {
    gates
        .iter()
        .filter(|row| {
            let claim = &row["metadata"][CLAIM];
            claim["verdict_receipt"].get(gate_move::MOVED_TO).is_some()
                && claim["namespace"] == namespace
                && !crate::train::step_done(verdict_step(row))
        })
        .filter_map(|row| row["id"].as_str())
        .collect()
}

/// PURE: the gates row's bound, `None` when it declares none.
fn bound_of(row: &Value) -> Result<Option<chrono::Duration>> {
    match row.get("gate_move_after_minutes").filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|minutes| *minutes > 0)
            .and_then(|minutes| i64::try_from(minutes).ok())
            .and_then(chrono::Duration::try_minutes)
            .map(Some)
            .with_context(|| format!("the gates row's gate_move_after_minutes is {value}")),
    }
}

/// One pass's move, after its line: finish what was begun, else begin one.
/// `gates` is what the pass read before its line.
pub(super) async fn pass(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    gates: &[Value],
    line: Line,
    report: &mut Report,
) {
    let limited = tokio::time::timeout(
        MOVE_LIMIT,
        move_one(http, namespace, now, gates, line, report),
    )
    .await;
    let failed = match limited {
        Ok(Ok(())) => return,
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => format!("the move did not end in {} s", MOVE_LIMIT.as_secs()),
    };
    report.moved.push(json!({ "error": failed }));
}

async fn move_one(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    gates: &[Value],
    line: Line,
    report: &mut Report,
) -> Result<()> {
    let begun = begun(gates, namespace);
    let row = match line.station {
        Some(row) => row,
        // Every request before the line was a moved one, so the pass had
        // none to judge and read no row.
        None if !begun.is_empty() => staging::gates_on(http).await?,
        None => return Ok(()),
    };
    let Some(bound) = bound_of(&row)? else {
        return Ok(());
    };
    let max = crate::gate::bays_of(&row).context("current gates capacity is invalid")?;
    let hosts = capacity::shipped_hosts(&row, max)?;
    if !begun.is_empty() {
        for packet in begun {
            finish(http, namespace, now, &hosts, packet, report)
                .await
                .with_context(|| format!("finishing the move of gate-run {packet}"))?;
        }
        return Ok(());
    }
    let waited: Vec<_> = line
        .full
        .into_iter()
        .filter(|(_, since)| now - *since >= bound)
        .collect();
    if waited.is_empty() {
        return Ok(());
    }
    let Some((packet, to)) =
        choose(http, namespace, max, now, &hosts, &waited, bound, report).await?
    else {
        return Ok(());
    };
    begin(http, namespace, now, &hosts, &packet, &to)
        .await
        .with_context(|| format!("moving gate-run {packet} to {}", to.node))?;
    finish(http, namespace, now, &hosts, &packet, report)
        .await
        .with_context(|| format!("finishing the move of gate-run {packet}"))
}

/// The request to move and the host it goes to, read again now: the pass
/// may have launched others since it read the line.
#[allow(clippy::too_many_arguments)]
pub(super) async fn choose(
    http: &Doors<'_>,
    namespace: &str,
    max: usize,
    now: chrono::DateTime<chrono::Utc>,
    hosts: &[GateHost],
    waited: &[(String, chrono::DateTime<chrono::Utc>)],
    bound: chrono::Duration,
    report: &mut Report,
) -> Result<Option<(String, GateHost)>> {
    let offered = capacity::offered_on(http, hosts.to_vec(), now).await?;
    if offered.len() < 2 {
        return Ok(None);
    }
    let cars = supervisor::pages(http, "kind=ship-a-change&status=open", report).await?;
    // The open gate-runs before the census, as `capacity::choose_on` reads them.
    let open = supervisor::pages(http, "kind=gate-run&status=open", report).await?;
    let census = capacity::census_on(http, namespace, now).await?;
    if capacity::occupants(&census, now).len() >= max {
        return Ok(None);
    }
    let mut bound_to = std::collections::HashMap::new();
    for request in host_queue::waiting(http, namespace, "", &open, &census.packets()).await? {
        let packet = capacity::packet_of(&request).context("a waiting request names no packet")?;
        let host = capacity::request_host(&request, hosts)?;
        bound_to.insert(packet.to_owned(), host.map(|host| host.node.clone()));
    }
    let rooms: Vec<Room> = offered
        .iter()
        .map(|host| Room {
            node: host.node.clone(),
            free: capacity::free_on(&census, host, now),
            bound: bound_to
                .values()
                .filter(|node| node.as_ref() == Some(&host.node))
                .count(),
        })
        .collect();
    let mut line = Vec::new();
    for (packet, since) in waited {
        // Only a request both reads still show waiting.
        let (Some(node), Some(row)) = (
            bound_to.get(packet),
            open.iter().find(|row| row["id"] == packet.as_str()),
        ) else {
            continue;
        };
        if stays(row).is_none() && kept_by_a_car(row, &cars).is_none() {
            line.push(Waiting {
                packet: Uuid::parse_str(packet)?,
                node: node.clone(),
                since: *since,
                moved: false,
            });
        }
    }
    let chosen = gate_move::next_move(&line, &rooms, now, Some(bound));
    Ok(chosen.and_then(|(packet, node)| {
        let host = offered.into_iter().find(|host| host.node == node)?;
        Some((packet.to_string(), host))
    }))
}

/// Write 1. All a later write needs from the original is read and made
/// first, and the claim lands only on the packet as it was judged here.
pub(super) async fn begin(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    hosts: &[GateHost],
    packet: &str,
    to: &GateHost,
) -> Result<()> {
    let (submission, receipt, row) = submission::accepted_on(http, packet).await?;
    if let Some(why) = stays(&row) {
        bail!("it stays: {why}");
    }
    source_claim::verify_on(http, &submission, &mut Vec::new()).await?;
    let bytes = request_bytes(http, &submission.intent).await?;
    let from = capacity::request_host(&serde_json::from_slice(&bytes)?, hosts)?
        .context("the request is bound to no gate host")?;
    let original: boss_core::job::Job = serde_json::from_value(row.clone())?;
    let moved =
        HostMove::of(&original, &receipt, &from.node, &to.node).map_err(anyhow::Error::msg)?;
    rehost(&bytes, &moved, to, namespace)?;
    let mut verdict = withdrawal_receipt(
        &format!(
            "every gate place on {} was in use and {} had one free, so this request moved there \
             once as gate-run {}, which keeps its place in line",
            moved.from_node, moved.to_node, moved.to
        ),
        None,
    );
    verdict["settled_by"] = json!(supervisor::SETTLED_BY);
    verdict[gate_move::MOVED_TO] = json!(moved);
    // `boss gate` writes a car's edge after the acceptance: one that
    // appeared since the read refuses the claim, as one that changed does.
    let edge = [boss_jobs::fulfils::KEY];
    let absent = match row["metadata"].get(edge[0]) {
        None => &edge[..],
        Some(_) => &[],
    };
    settlement::claim_row_on(http, packet, namespace, &row, &verdict, now, absent).await
}

/// Writes 2 to 5, each made only if the record does not show it made.
async fn finish(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    hosts: &[GateHost],
    packet: &str,
    report: &mut Report,
) -> Result<()> {
    let (submission, receipt, row) = submission::accepted_on(http, packet).await?;
    let original: boss_core::job::Job = serde_json::from_value(row.clone())?;
    let moved = gate_move::departed(&original)
        .map_err(anyhow::Error::msg)?
        .context("its claim names no successor")?;
    let claim = &row["metadata"][CLAIM];
    if claim["actor"] != gate_move::SUPERVISOR || moved.accepted_at != receipt.applied_at {
        bail!("its claim is not this supervisor's move of this acceptance");
    }
    let mut verdict = claim["verdict_receipt"].clone();
    let to = moved.to.to_string();
    let next = read_if_filed(http, &to).await?;
    let submitted = next.as_ref().is_some_and(is_submitted);
    let ended = if submitted {
        None
    } else if let Some(recorded) = next.as_ref().and_then(|next| recorded_end(&to, next)) {
        Some(recorded)
    } else {
        let filed = next.is_some();
        match succeed(
            http,
            namespace,
            now,
            hosts,
            &row,
            &submission,
            &moved,
            filed,
        )
        .await
        {
            Ok(()) => None,
            Err(error) => Some(why_ended(http, &submission, &moved, error).await?),
        }
    };
    if let Some(ended) = &ended {
        // Read again, after the fact that ended the move, so a filing
        // already in progress is not inferred from the earlier read.
        if let Some(filed) = read_if_filed(http, &to).await? {
            withdraw_filed(http, namespace, now, &submission, &moved, &filed, ended).await?;
        }
        verdict["withdrawn_because"] = json!(ended.because(&moved));
        ended.record(&mut verdict);
    } else {
        let (accepted, _) = submission::original_on(http, &to).await?;
        let arrived = gate_move::arrived(&accepted).map_err(anyhow::Error::msg)?;
        if arrived.as_ref() != Some(&moved) {
            bail!("gate-run {to} was not submitted by this move");
        }
        let kept = give_car(http, now, &row, &moved)
            .await
            .context("giving the car's gate step to the successor")?;
        if let Some(why) = kept {
            verdict[CAR_NOT_GIVEN] = json!(why);
        }
    }
    write_verdict(http, packet, &row, &verdict).await?;
    report.moved.push(json!({"packet": packet, "to": to,
        "from_node": moved.from_node, "to_node": moved.to_node,
        gate_move::NOT_SUBMITTED: ended.map(|ended| ended.why)}));
    Ok(())
}

/// Write 4: the gate step the original's edge names goes to the successor,
/// as a relaunch takes over its lost run's ([`car::relaunch_takeover`]),
/// judged on the original still holding it; then the successor carries the
/// edge, read back off the car. Nothing for a change with no car, and for
/// a car a newer launch or an ending has taken since.
///
/// NEVER TO A SUCCESSOR THAT HAS ENDED: its verdict may have been handled
/// already, and nobody would hand the step back again. The line settles
/// none before this move is whole, but a person can withdraw one. So the
/// successor is read before the step goes and again after: an ending before
/// that second read gives the step back to the original, whose own
/// withdrawal then hands it back, and a later one finds the successor
/// holding it. Answers why the original kept its car, `None` when it did
/// not have to.
async fn give_car(
    http: &Doors<'_>,
    now: chrono::DateTime<chrono::Utc>,
    row: &Value,
    moved: &HostMove,
) -> Result<Option<String>> {
    let Some(edge) = boss_jobs::fulfils::of(&row["metadata"]).map_err(anyhow::Error::msg)? else {
        return Ok(None);
    };
    let (from, to) = (moved.from.to_string(), moved.to.to_string());
    let sha = row["metadata"]["sha"].as_str();
    let sha = sha.context("the original names no head")?;
    if !is_settled(&read_on(http, &to).await?) {
        let held = read_via(http, &edge.job).await?;
        pass_hold(http, now, &held, &from, &to, sha).await?;
        if !is_settled(&read_on(http, &to).await?) {
            crate::car::fulfils_from_read_back(http, &edge.job, &to).await?;
            return Ok(None);
        }
    }
    let held = read_via(http, &edge.job).await?;
    // Handed back already, the step is no longer active, and stays so.
    if car::car_in_gate_run(std::slice::from_ref(&held), &to).is_some() {
        pass_hold(http, now, &held, &to, &from, sha).await?;
    }
    Ok(Some(format!(
        "gate-run {to} ended before the car's gate step was its own"
    )))
}

/// The gate step of the car `held`, from one gate-run to the other, judged
/// on the first still holding it. Nothing when it does not.
async fn pass_hold(
    http: &Doors<'_>,
    now: chrono::DateTime<chrono::Utc>,
    held: &Value,
    from: &str,
    to: &str,
    sha: &str,
) -> Result<()> {
    let Some(plan) =
        car::relaunch_takeover(held, from, to, sha, now).map_err(anyhow::Error::msg)?
    else {
        return Ok(());
    };
    let car = held["id"].as_str().context("the car has no id")?;
    // Only the holder changes. The original was not lost, and the
    // successor's own submission names it.
    let holder = json!({ car::GATE_RUN: to });
    if patch_step_metadata_expecting(http, car, &plan.gate_step, holder, &plan.fence).await?
        == Judged::Moved
    {
        bail!("car {car}'s gate step changed hands after it was read");
    }
    Ok(())
}

/// Why a begun move ends with no request in its successor's name, and what
/// was read to prove it.
#[derive(Debug, PartialEq)]
struct Ended {
    why: String,
    evidence: Value,
}

impl Ended {
    fn because(&self, moved: &HostMove) -> String {
        format!(
            "the move to {} ended before gate-run {} was submitted: {}",
            moved.to_node, moved.to, self.why
        )
    }

    fn record(&self, receipt: &mut Value) {
        receipt[gate_move::NOT_SUBMITTED] = json!(self.why);
        receipt[NOT_SUBMITTED_EVIDENCE] = self.evidence.clone();
    }
}

fn is_submitted(row: &Value) -> bool {
    row["metadata"].get(model::SUBMISSION).is_some()
}

/// Closed, or about to be: the verdict lands a moment before the packet
/// closes, and from then on nothing may be submitted on it.
fn is_settled(row: &Value) -> bool {
    matches!(row["status"].as_str(), Some("closed" | "cancelled"))
        || crate::train::step_done(verdict_step(row))
}

/// PURE: the receipt of the bound negative claim this supervisor made on
/// `row`, `None` when it made none.
fn own_claim(row: &Value) -> Option<&Value> {
    let claim = row["metadata"].get(CLAIM)?;
    let bound = row["metadata"][boss_jobs::metadata_immutability::KEY].get(CLAIM);
    (bound == Some(claim) && claim["actor"] == gate_move::SUPERVISOR)
        .then(|| &claim["verdict_receipt"])
}

/// PURE: the end the unsubmitted successor `next` itself records. The
/// claim an earlier pass withdrew it with is the decision of record,
/// whatever has changed since. One settled by anyone else, as an abandoned
/// place is, can never be submitted either. `None` when it is still owed
/// its submission.
fn recorded_end(to: &str, next: &Value) -> Option<Ended> {
    if let Some(receipt) = own_claim(next)
        && let Some(why) = receipt[gate_move::NOT_SUBMITTED].as_str()
    {
        return Some(Ended {
            why: why.into(),
            evidence: receipt[NOT_SUBMITTED_EVIDENCE].clone(),
        });
    }
    is_settled(next).then(|| Ended {
        why: "it was settled and had never been submitted".into(),
        evidence: json!({"packet": to, "status": next["status"],
            "verdict": verdict_step(next).map(|step| &step["metadata"]["verdict"])}),
    })
}

/// Why `error`, met on the way to the successor's submission, means that
/// none can ever be made. Any other error, and every read that does not
/// answer, comes back as it is: the move stays owed.
async fn why_ended(
    http: &Doors<'_>,
    submission: &model::Submission,
    moved: &HostMove,
    error: anyhow::Error,
) -> Result<Ended> {
    // Neither a run nor its parent reopens once it ended.
    if let Some(ended) = error.downcast_ref::<source_claim::SourceRunEnded>() {
        return Ok(Ended {
            why: ended.to_string(),
            evidence: json!({"run": ended.run, "status": ended.status, "read": ended.read}),
        });
    }
    if let Some(ended) = error.downcast_ref::<source_claim::SourceParentEnded>() {
        let bound = submission
            .source
            .get("gate_source_claim")
            .is_some_and(|claim| claim["packet"] == ended.packet && claim["run"] == ended.run);
        if bound {
            return Ok(Ended {
                why: format!(
                    "original source parent {} is {}",
                    ended.packet, ended.status
                ),
                evidence: json!({"run": ended.run, "packet": ended.packet,
                    "status": ended.status, "read": ended.read}),
            });
        }
    }
    if error.is::<capacity::NotAGateHost>() {
        // The pass read its hosts before its line, so they are read again;
        // a row that names none at all says nothing of this one.
        let (_, hosts) = capacity::bound_on(http).await?;
        let nodes: Vec<_> = hosts.iter().map(|host| host.node.as_str()).collect();
        if !nodes.is_empty() && !nodes.contains(&moved.to_node.as_str()) {
            return Ok(Ended {
                why: format!("{} is no longer a gate host", moved.to_node),
                evidence: json!({"node": moved.to_node, "gate_hosts": nodes}),
            });
        }
    }
    Err(error)
}

/// Close the packet write 2 filed and nothing submitted, as withdrawn. The
/// guarded claim lands only on the packet as it was read, so a submission
/// that arrives first keeps it, and the next pass finishes that move.
async fn withdraw_filed(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    submission: &model::Submission,
    moved: &HostMove,
    filed: &Value,
    ended: &Ended,
) -> Result<()> {
    let to = moved.to.to_string();
    if is_submitted(filed) {
        bail!("gate-run {to} was submitted while its move was being ended");
    }
    if is_settled(filed) {
        return Ok(());
    }
    if let Some(key) = CARRIED[..FILED]
        .iter()
        .find(|key| filed["metadata"].get(**key) != submission.source.get(**key))
    {
        bail!("gate-run {to} is not the packet this move filed: `{key}` differs");
    }
    let mut receipt = withdrawal_receipt(&ended.because(moved), None);
    receipt["settled_by"] = json!(supervisor::SETTLED_BY);
    ended.record(&mut receipt);
    // An earlier pass may have died after its claim, which stands.
    if own_claim(filed) != Some(&receipt) {
        settlement::claim_row_on(http, &to, namespace, filed, &receipt, now, &[]).await?;
    }
    write_verdict(http, &to, filed, &receipt).await
}

/// The withdrawn verdict of the gate-run `packet`, read as `row`.
async fn write_verdict(http: &Doors<'_>, packet: &str, row: &Value, receipt: &Value) -> Result<()> {
    let step = verdict_step(row)
        .and_then(|step| step["id"].as_str())
        .context("gate-run has no verdict step")?;
    for (method, path, body) in verdict_writes(packet, step, receipt)? {
        api(http, method, &path, Some(body)).await?;
    }
    Ok(())
}

/// Writes 2 and 3, the first skipped when it is `filed`. The successor is
/// filed even for a host that is gone: under its one derived id, a claim
/// and a submission arbitrate, where nothing could between two passes that
/// found no packet.
#[allow(clippy::too_many_arguments)]
async fn succeed(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    hosts: &[GateHost],
    row: &Value,
    submission: &model::Submission,
    moved: &HostMove,
    filed: bool,
) -> Result<()> {
    let source = successor_source(submission, moved);
    may_succeed(http, submission, &moved.to.to_string(), &source).await?;
    if !filed {
        let body = filing(row, submission, moved)?;
        api(http, reqwest::Method::POST, "/api/jobs", Some(body)).await?;
    }
    submit(http, namespace, now, hosts, submission, moved, &source).await
}

/// The successor's packet, `None` when the jobs API itself answers that
/// it has none. Any other refusal is an error, never "not filed".
async fn read_if_filed(http: &Doors<'_>, packet: &str) -> Result<Option<Value>> {
    let method = reqwest::Method::GET;
    let path = format!("/api/jobs/{packet}");
    let signature = identity::signature_for(&method, &path, http.caller.clone());
    let service = crate::sor_client::service_at(&http.jobs_base);
    let (status, body) = crate::sor_client::api_response_at_signed_with(
        http.http,
        &http.jobs_base,
        method.clone(),
        &path,
        None,
        signature,
        &[],
    )
    .await?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(crate::sor_client::http_refusal(
            &service, &method, &path, status, &body,
        ));
    }
    let body = std::str::from_utf8(&body).context("successor response was not UTF-8")?;
    let row = crate::sor_client::success_answer(&service, &method, &path, status, body)?
        .context("successor read returned no body")?;
    if row["id"] != packet || row["kind"] != "gate-run" {
        bail!("successor read did not return the exact gate-run {packet}");
    }
    Ok(Some(row))
}

/// PURE: the source the successor is submitted with: the original's, key
/// for key, less what every submission makes afresh, and the move.
fn successor_source(
    original: &model::Submission,
    moved: &HostMove,
) -> serde_json::Map<String, Value> {
    let mut source = original.source.clone();
    source.retain(|key, _| !source_claim::MADE_AFRESH.contains(&key.as_str()));
    source.insert(gate_move::KEY.into(), json!(moved));
    source
}

/// Whether the successor would be accepted and launched, judged before it
/// is filed: one refused at the send would keep a place and never launch
/// (review df01ef90 A2), and one that names no run is judged nowhere else
/// before then.
async fn may_succeed(
    http: &Doors<'_>,
    original: &model::Submission,
    to: &str,
    source: &serde_json::Map<String, Value>,
) -> Result<()> {
    let next = model::Submission {
        submitted_by: gate_move::SUPERVISOR.into(),
        intent: LaunchIntent {
            packet: to.into(),
            ..original.intent.clone()
        },
        source: source.clone(),
        ..original.clone()
    };
    source_claim::carried(http, &next, &mut Vec::new())
        .await
        .map(|_| ())
}

/// PURE: the body that files the successor, under its derived id.
fn filing(original: &Value, submission: &model::Submission, moved: &HostMove) -> Result<Value> {
    let metadata: serde_json::Map<String, Value> = CARRIED[..FILED]
        .iter()
        .filter_map(|key| Some(((*key).into(), submission.source.get(*key)?.clone())))
        .collect();
    let mut body = json!({"id": moved.to, "kind": "gate-run", "status": "open",
        "metadata": metadata});
    for key in ["title", "subject", "owner_id", "priority", "tags"] {
        body[key] = original
            .get(key)
            .cloned()
            .with_context(|| format!("gate-run {} has no {key}", moved.from))?;
    }
    Ok(body)
}

/// Write 3: the successor's one durable submission, signed by the
/// supervisor and carrying the move as the source of its place.
async fn submit(
    http: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
    hosts: &[GateHost],
    original: &model::Submission,
    moved: &HostMove,
    source: &serde_json::Map<String, Value>,
) -> Result<()> {
    let to = moved.to.to_string();
    let host = hosts
        .iter()
        .find(|host| host.node == moved.to_node)
        .ok_or_else(|| capacity::NotAGateHost {
            node: moved.to_node.clone(),
        })?;
    let bytes = request_bytes(http, &original.intent).await?;
    let bytes = rehost(&bytes, moved, host, namespace)?;
    let generation = renew_on(http, &to, now).await?;
    let artifact = retain(http, &to, &bytes).await?;
    let intent = LaunchIntent {
        packet: to.clone(),
        name: job_name(&to)?,
        transition_generation: Some(generation),
        file_id: artifact.file_id,
        sha256: artifact.sha256,
        size_bytes: artifact.size_bytes,
        ..original.intent.clone()
    };
    submission::submit_on(http, &intent, &Value::Object(source.clone())).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A waiting car request as the jobs API holds one, with `extra` on
    /// its metadata and in its accepted source.
    fn waiting(extra: Value, source: Value) -> Value {
        let mut accepted = json!({"branch": "feat/x", "sha": "a", "agent_run": "r",
            "hold": "waits", "park_summary": "s", "gate_queue_selection": "resident-default"});
        let mut metadata = accepted.clone();
        metadata["queued_at"] = json!("2026-12-26T00:00:00Z");
        for (key, value) in source.as_object().unwrap() {
            accepted[key] = value.clone();
        }
        for (key, value) in extra.as_object().unwrap() {
            metadata[key] = value.clone();
        }
        metadata[model::SUBMISSION] = json!({ "source": accepted });
        json!({"id": "gate", "metadata": metadata,
            "steps": [{"spec_slug": "record-verdict", "status": "ready"}]})
    }

    #[test]
    fn only_a_waiting_car_request_whose_every_key_is_known_may_move() {
        assert_eq!(stays(&waiting(json!({}), json!({}))), None);
        for (extra, source, why) in [
            (json!({}), json!({gate_move::KEY: {}}), "already moved"),
            (json!({}), json!({"branch": "main"}), "main's own gate"),
            (json!({}), json!({"later": 1}), "`later`"),
            (json!({"later": 1}), json!({}), "`later`"),
            (json!({}), json!({"train_gate": true}), "`train_gate`"),
            (json!({"train": "t"}), json!({}), "`train`"),
            (json!({"gate_launch_attempt": {}}), json!({}), "attempt"),
            (json!({CLAIM: {}}), json!({}), CLAIM),
            (json!({boss_jobs::fulfils::KEY: {}}), json!({}), "fulfils"),
            (json!({}), json!({"gate_queue_selection": "train"}), "train"),
            (
                json!({}),
                json!({"gate_queue_selection": "lost-relaunch"}),
                "lost-relaunch",
            ),
        ] {
            let kept = stays(&waiting(extra, source)).expect(why);
            assert!(kept.contains(why), "{kept} for {why}");
        }
        assert!(stays(&json!({"id": "gate", "metadata": {}})).is_some());
        let mut unending = waiting(json!({}), json!({}));
        unending["steps"] = json!([]);
        assert!(stays(&unending).unwrap().contains("no verdict step"));
    }

    #[test]
    fn a_begun_move_is_this_namespaces_claim_whose_verdict_is_owed() {
        let gate = |claim: Value, status: &str| {
            let step = json!({"spec_slug": "record-verdict", "status": status});
            json!({"id": "gate", "metadata": {CLAIM: claim}, "steps": [step]})
        };
        let moved = json!({"namespace": "boss",
            "verdict_receipt": {gate_move::MOVED_TO: {}}});
        assert_eq!(begun(&[gate(moved.clone(), "ready")], "boss"), ["gate"]);
        let plain = json!({"namespace": "boss", "verdict_receipt": {}});
        let none: [&str; 0] = [];
        assert_eq!(begun(&[gate(plain, "ready")], "boss"), none);
        assert_eq!(begun(&[gate(moved.clone(), "ready")], "other"), none);
        assert_eq!(begun(&[gate(moved, "completed")], "boss"), none);
    }

    /// Only this supervisor's bound claim is a decision to resume.
    #[test]
    fn a_successors_recorded_end_is_its_own_claims_or_its_settlement() {
        let row = |actor: &str, bound: bool, status: &str| {
            let claim = json!({"actor": actor, "verdict_receipt":
                {gate_move::NOT_SUBMITTED: "why", NOT_SUBMITTED_EVIDENCE: {"packet": "p"}}});
            let kept = if bound { claim.clone() } else { json!({}) };
            json!({"status": status, "metadata": {CLAIM: claim,
                boss_jobs::metadata_immutability::KEY: {CLAIM: kept}}})
        };
        let why = |row: Value| recorded_end("to", &row).map(|ended| ended.why);
        let ours = gate_move::SUPERVISOR;
        assert_eq!(why(row(ours, true, "open")).as_deref(), Some("why"));
        assert_eq!(why(row(ours, true, "closed")).as_deref(), Some("why"));
        assert_eq!(why(row(ours, false, "open")), None);
        assert_eq!(why(row("agent-test", true, "open")), None);
        let settled = why(row("agent-test", true, "cancelled")).unwrap();
        assert!(settled.contains("never been submitted"), "{settled}");
        assert_eq!(why(json!({"status": "open", "metadata": {}})), None);
    }

    #[test]
    fn a_bound_is_a_positive_number_of_minutes_or_none() {
        for none in [json!({}), json!({"gate_move_after_minutes": null})] {
            assert_eq!(bound_of(&none).unwrap(), None);
        }
        let ten = bound_of(&json!({"gate_move_after_minutes": 10})).unwrap();
        assert_eq!(ten, Some(chrono::Duration::minutes(10)));
        for bad in [json!(0), json!(-1), json!("10"), json!(u64::MAX)] {
            assert!(bound_of(&json!({"gate_move_after_minutes": bad})).is_err());
        }
    }
}
