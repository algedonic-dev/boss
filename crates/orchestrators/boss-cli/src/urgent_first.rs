//! URGENT FIRST, AT THE DOOR (backlog 90bff1f3).
//!
//! THE CASE. Measured 2026-10-19/20: session B (agent-claude-b)
//! dispatched about 32 standard builds while five urgent builds assigned
//! to it sat READY with no run (c1d16aa6, ab09f1af, 493a02b6, 8cf6faf7,
//! ec1e1980), and it missed a deadlined urgent nomination (d846e0c8).
//! The only signal was prose — `conductor_order_add` keys on its
//! work-session packet — and nothing made B read it. David's rule is
//! "urgent first, always", and the lesson belongs in the verb, not in an
//! agent's instructions.
//!
//! So `boss dispatch` refuses a STANDARD step, before anything is claimed
//! or filed, while the dispatching actor holds ready urgent work it could
//! start instead, and names that work and the command that starts the
//! first of it. `--force-standard --why '<reason>'` is the way past, and
//! the why goes on the record — the standard packet's `dispatch_note`
//! and the run's `urgent_first_override` — after every other door, just
//! before the claim.
//!
//! THE ACTOR'S OWN QUEUE. The named candidates are the rows of
//! `GET /api/jobs/assignments?for=me` — the read `boss orient`'s MY WORK
//! and `dispatch --next` make, whose server expands the caller through
//! the agents registry (design ea906603 Q2), so the alias rule lives in
//! one place. It asks for the caller's own rows alone, `held=own`, and
//! refuses an answer that does not echo it (backlog fa402f71): the role
//! half holds nothing the door counts, and past 1000 rows written
//! between pages it made every dispatch refuse.
//! Ranked by the actual priority number, as in the station queue.
//! A candidate is then CONFIRMED with the reads a
//! dispatch of it would itself make — its packet, the cars that name it,
//! the open runs that name it, and its kind's row when its step carries
//! no projected block — because the queue row does not hold the facts
//! that make urgent work unstartable, and refusing an actor in favour of
//! work it cannot start would teach it to reach for the escape by habit.
//! A directly named standard dispatch also reads the actor's eligible
//! unnamed urgent station candidates (efe5454e). The Jobs selector judges
//! reach, authority and pinned eligibility; the same confirmation walk
//! checks each candidate's current packet, run, car and waits. Native
//! pulls have already asked the station selector before acquiring work.
//! A named repair and a named car review are held only by urgent work
//! named to the caller, as before that read: David's orders start a
//! sent-back or failed change by naming it (2026-12-23) and take a ready
//! review first (2026-12-17).
//!
//! A CAR IS AS URGENT AS ITS ITEM (review e22dd1c6, F1). Every car is
//! filed `standard`, so ranked on itself the review a trust-boundary hold
//! on an urgent item waits for was refused as standard work. A car is
//! ranked as the better of its own priority and its item's — the target
//! and a candidate alike — at one read, for cars only.
//!
//! WHAT DOES NOT COUNT, each named in the refusal so the reader can see
//! the door looked: a step not READY, or nominated to someone else; a
//! packet no longer open; a packet that declares a
//! wait on another (`metadata.waiting_on` — the job edge a design-review
//! block rides, cleared by the dispatcher when that packet closes); an
//! item an open car already carries — held at the dock awaiting review,
//! in flight, or landed awaiting proof (`orient::carried_items`, MY
//! WORK's own words), which the landed and in-flight doors would refuse
//! anyway; an item whose whole-answer car has already landed and closed
//! (backlog 3eb1d84d), except its delivery read-back; a step an open
//! agent-run already names; and a step declaring
//! no agent block, which nothing can dispatch. And for a car (backlog
//! 402288c2): an item that waits on another packet, and a review its
//! reviewer of record already decided at the head its hold stands at,
//! which dispatch refuses (80d1c8f5) — work that is ready on the record
//! and not startable by anyone ([`item_waits`], [`review_decided`]).
//!
//! THE EXITS (backlog 3eb1d84d; David's designs 232036e3 and 43dae74a).
//! Everything above is work some other door refuses. Two conditions are
//! not, and each pinned every build on host:w-1 overnight on 2026-11-29:
//! a build whose gate is red (8132a435) and a step only a person can move
//! (702eb491). Whether urgent-first yields past them is DATA, the `yields`
//! of one live dispatcher rule row ([`urgent_pin::RULE`]), read only when
//! a candidate carries the mark of one; the same row alarms on an urgent
//! nomination that stands unstarted past its bound, so a yield is never a
//! silent skip. What was passed is said on the admission AND recorded on
//! the run ([`PASSED_KEY`]). A condition that cannot be read never
//! yields: the item holds as before, and the refusal names the read
//! ([`exit`]).
//!
//! THE BUILDER FEED (backlog 2aa092a6). On 2026-12-14 22:23Z the reviewer
//! seat was refused two standard reviews over an urgent build on its
//! actor that no seat could start: the claim door starts no build while
//! a builder feed is unread, or full with its one urgent pass held. So an
//! urgent step whose run would be a builder's is asked the claim's own
//! question of the feed as [`FEED_PATH`] serves it
//! (`boss_jobs::urgent_first::stopped_by_the_feed`). A standard step
//! feeding the same builder constraint still waits for urgent work
//! when room opens (review 334cca65 F4). For downstream work, an urgent
//! build known stopped at the feed is read and not counted. Missing
//! runs or depth keeps the urgent step in line (F5). A confirmed urgent
//! repair needs ordinary room even when the new-build pass is free (F6).
//! Review 0895a394 drew the other edges to the claim door's own: a
//! packet declaring a tenant repo is filed as the tenant builder, whose
//! claim no feed judges, so it is never stopped (F1); the count judged is
//! the runs plus the depth, which is all the claim reads, so a held-cars
//! list that failed stops nothing (F2); and a pass the server did not
//! serve holds the build and is named, rather than passing it over (F3).
//! The native station selector yields only on a confirmed feed stop.
//! With incomplete feed facts, it keeps the urgent step in line.
//!
//! WHAT REMAINS UNREAD: a queue it cannot read whole, or a walk with no
//! confirmed candidate and a failed candidate read. Dispatch refuses
//! that result rather than treating missing evidence as a clear queue.
//! Every excluded candidate is read before Clear (backlog 02fe613e): the
//! former five-candidate cap left an unread tail even when every read
//! succeeded, permanently refusing six held reviews. One confirmed
//! candidate still holds whatever another's read did. A dispatch handed
//! to an Agent call by the PreToolUse hook is not judged here at all:
//! the hook exits 0 whatever this verb answers, so a refusal there would
//! launch the agent with no run behind it.

use boss_core::job::Priority;
use boss_dispatcher_handlers::handlers::jobs_urgent_pin_watch::{self as urgent_pin, Exit};
use boss_jobs::lent_rank::{LENT_RANKS_PATH, LentRanks};
use boss_jobs::station_feed::FeedReading;
use boss_jobs::urgent_first::rank;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// The key on the STANDARD packet's metadata that records an override:
/// who took it over which urgent work, and why.
pub(crate) const NOTE_KEY: &str = "dispatch_note";

/// The same record on the run the override filed.
pub(crate) const RUN_KEY: &str = "urgent_first_override";

/// The urgent rows an admission passed over, on the run it filed: how
/// many, and the first few with why (backlog 3eb1d84d).
pub(crate) const PASSED_KEY: &str = "urgent_first_passed";

/// The most rows [`PASSED_KEY`] names, and the most of each it keeps; the
/// count beside them is whole.
const PASSED_LISTED: usize = 10;
const PASSED_CHARS: usize = 300;

/// Where the builder feeds are served: the read `boss orient`'s FEED line
/// makes (backlog 2aa092a6).
const FEED_PATH: &str = crate::orient::feed::PATH;

/// The `kind` an override's note carries, so a reader of `dispatch_note`
/// knows which door wrote it.
pub(crate) const NOTE_KIND: &str = "urgent-first-override";

/// One urgent step the caller could start instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Urgent {
    pub(crate) packet: String,
    pub(crate) title: String,
    pub(crate) workflow: String,
    pub(crate) slug: String,
    pub(crate) priority: String,
    pub(crate) at_station: bool,
    pub(crate) opened_on: Option<chrono::NaiveDate>,
    /// The newest moment the record shows the step's packet moving — a
    /// step completing, or this step being released back to ready. A
    /// step is ready no LATER than that, so `now - ready_since` is a
    /// floor on how long it has waited, and the refusal says "at least".
    pub(crate) ready_since: Option<DateTime<Utc>>,
    /// Why the step does not yield although the record marks it as one
    /// that might ([`exit`]): an unread condition, or one read to the
    /// contrary. `None` for a step that carries no such mark.
    pub(crate) holds: Option<String>,
}

/// What the door found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Verdict {
    /// Nothing urgent is the caller's to start: admitted as before, with
    /// the urgent rows read and not counted, each with why — said on the
    /// admission ([`admitted`]), since a decided review's skip names the
    /// run, head, verdict and action owed (review 94c4bb83, N1).
    Clear { skipped: Vec<String> },
    /// The caller's startable urgent work, drain order first, and the
    /// urgent rows read but not counted, each with why.
    Holding {
        who: String,
        urgent: Vec<Urgent>,
        skipped: Vec<String>,
    },
    /// The queue, or a read that confirms it, could not be read.
    Unread(String),
}

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn id8(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// The rows of a `for=me` answer that may be the caller's urgent work
/// waiting to be started: READY, in a band that guards dispatch — or a car's
/// review, whose rank is its item's and is read in [`confirm`] (review
/// e22dd1c6 F1: every car is filed standard) — assigned or nominated to
/// one of the ids the answer was read for, and not on the packet being
/// dispatched. One row per step, in the drain order MY WORK and `--next`
/// keep: rank, then admission, then id; so the reviews come last.
fn queued<'a>(for_me: &'a Value, target: &str) -> Result<Vec<&'a Value>, String> {
    let me = crate::top_board::for_ids(for_me);
    let mut seen = std::collections::BTreeSet::new();
    let car_review = |r: &Value| {
        text(r, "/workflow") == boss_jobs::regions::CAR_KIND
            && text(r, "/step/spec_slug") == boss_jobs::car::REVIEW_SLUG
    };
    let candidates = for_me
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| text(r, "/step/status") == "ready")
        .filter(|r| me.iter().any(|m| m == text(r, "/step/assignee_id")))
        .filter(|r| text(r, "/job_id") != target);
    let mut rows = Vec::new();
    for candidate in candidates {
        if (car_review(candidate) || guarded(packet_priority(candidate))?)
            && seen.insert(text(candidate, "/step/id").to_string())
        {
            rows.push(candidate);
        }
    }
    rows.sort_by_key(|r| {
        (
            std::cmp::Reverse(packet_priority(r).number()),
            text(r, "/opened_on").to_string(),
            text(r, "/job_id").to_string(),
        )
    });
    Ok(rows)
}

/// Why a queued urgent row is not the caller's to start now, judged on
/// the packet as it stands (`job`), its kind's active row when the step
/// carries no projected block, the cars and the open runs that name it.
/// `None`: it counts.
pub(crate) fn excluded(
    row: &Value,
    job: &Value,
    kind_row: Option<&Value>,
    cars: &[Value],
    runs: &[Value],
    me: &[String],
    gates: &crate::orient::car_gate::GateReads,
) -> Option<String> {
    let packet = text(row, "/job_id");
    let slug = text(row, "/step/spec_slug");
    let status = text(job, "/status");
    if status != "open" {
        return Some(format!("its packet is {status}"));
    }
    // The job edge a design-review block rides: the dispatcher clears it
    // to "" when the packet waited on closes, so only a non-empty id
    // waits.
    // A block `boss block` recorded names the blocker's step too
    // (backlog e6416efa), and the refusal says which: `<job8>:<step>`.
    if let Some(on) = job.get("metadata").and_then(boss_jobs::block::describe) {
        return Some(format!("waits on {on} (metadata.waiting_on)"));
    }
    // The step as the packet holds it NOW — the queue row is a copy.
    let step_id = text(row, "/step/id");
    let step = crate::envelope::steps(job)
        .into_iter()
        .find(|s| text(s, "/id") == step_id);
    let Some(step) = step.filter(|s| {
        text(s, "/status") == "ready"
            && (me.iter().any(|m| m == text(s, "/assignee_id"))
                || (row["at_station"] == true && s.get("assignee_id").is_some_and(Value::is_null)))
    }) else {
        return Some("no longer ready for you on its packet".to_string());
    };
    // An unheld car's review is owed after it lands, and dispatch
    // refuses it before then (`unheld_review_refusal`).
    if crate::dispatch::unheld_review_refusal(text(job, "/kind"), slug, step).is_some() {
        return Some("its car carries no hold — its review is owed after it lands".to_string());
    }
    if let Some(state) = crate::orient::carried_items(cars, gates, me)
        .whole
        .get(packet)
    {
        return Some(state.clone());
    }
    if !crate::dispatch::is_delivery_read_back(job, step)
        && let Some(car) = crate::dispatch::landed_answer_car(packet, cars)
    {
        return Some(format!(
            "its whole-answer car {} has already landed — ordinary dispatch refuses landed work",
            id8(text(car, "/id"))
        ));
    }
    if let Some(run) = runs.iter().find(|r| {
        text(r, "/status") == "open"
            && text(r, "/metadata/packet") == packet
            && text(r, "/metadata/step") == slug
    }) {
        return Some(format!("open run {} names it", id8(text(run, "/id"))));
    }
    if crate::dispatch::settings_for(step, kind_row).is_none() {
        return Some("its step declares no agent block — nothing can dispatch it".to_string());
    }
    None
}

/// The newest moment the packet shows moving: a step's `completed_at`,
/// or this step's release back to ready (`released`, `released_unrun`).
fn ready_since(job: &Value, step: &Value) -> Option<DateTime<Utc>> {
    let parse = |t: &str| {
        DateTime::parse_from_rfc3339(t)
            .ok()
            .map(|t| t.with_timezone(&Utc))
    };
    crate::envelope::steps(job)
        .into_iter()
        .filter_map(|s| s.get("completed_at").and_then(Value::as_str))
        .chain(
            ["/metadata/released/at", "/metadata/released_unrun/at"]
                .iter()
                .filter_map(|p| step.pointer(p).and_then(Value::as_str)),
        )
        .filter_map(parse)
        .max()
}

/// The refusal: the standard step asked for, each urgent item with how
/// long it has been ready at least, the command that starts the first,
/// and the escape.
pub(crate) fn refusal(
    target: &str,
    slug: &str,
    who: &str,
    urgent: &[Urgent],
    skipped: &[String],
    now: DateTime<Utc>,
) -> String {
    let mut out = vec![format!(
        "URGENT FIRST — `{slug}` on {} is standard work, and {} urgent step(s) are ready \
         for {who} with nobody on them (backlog 90bff1f3: urgent first, always):",
        id8(target),
        urgent.len()
    )];
    for u in urgent {
        let waited = match u.ready_since {
            Some(t) => format!(
                "ready at least {}",
                crate::top_board::span((now - t).num_minutes())
            ),
            None => "ready since ? — the record shows no step completing".to_string(),
        };
        let title: String = u.title.chars().take(60).collect();
        out.push(format!(
            "    {} {} {} {} `{}` — {waited}, packet opened {}",
            u.priority,
            u.workflow,
            id8(&u.packet),
            title.trim_end(),
            u.slug,
            u.opened_on
                .map_or_else(|| "?".to_string(), |d| d.to_string())
        ));
        if let Some(why) = &u.holds {
            out.push(format!("      it is not passed over: {why}"));
        }
    }
    if !skipped.is_empty() {
        out.push(format!(
            "  Read and not counted ({}), because each is not yours to start now:",
            skipped.len()
        ));
        out.extend(skipped.iter().map(|s| format!("    {s}")));
    }
    if let Some(first) = urgent.first() {
        out.push("  Take the first:".to_string());
        out.push(if first.at_station {
            "    boss dispatch --next".to_string()
        } else {
            format!(
                "    boss dispatch {} --step {}",
                id8(&first.packet),
                first.slug
            )
        });
        let id = id8(&first.packet);
        out.push(
            "  If it has nothing to start now, say so on it, and it stops holding this back:"
                .to_string(),
        );
        out.push(format!(
            "    waiting on a packet ('<car>:merged' when its car has still to land): \
             `boss block {id} --on '<packet>' --why '<reason>'`"
        ));
        out.push(format!(
            "    waiting on a date: `boss job priority {id} high --why '<reason>'`"
        ));
    }
    out.push(
        "  Or, when this standard step genuinely must go first, say why — it is written to \
         this packet's dispatch_note and the run before the claim:"
            .to_string(),
    );
    out.push(format!(
        "    boss dispatch {} --step {slug} --force-standard --why '<reason>'",
        id8(target)
    ));
    out.push("  Nothing was claimed and no run was filed.".to_string());
    out.join("\n")
}

/// The override's record — the same object on the standard packet's
/// `dispatch_note` and the run's `urgent_first_override`. No timestamp
/// of the client's: the write's own event is dated by the server. It is
/// written after every door that can refuse but the claim, and says so:
/// a claim refused after it leaves the note with no run (review e22dd1c6).
pub(crate) fn note(slug: &str, by: &str, why: &str, verdict: &Verdict) -> Value {
    let mut n = json!({ "kind": NOTE_KIND, "step": slug, "by": by, "why": why,
                        "recorded": "before the claim — if the claim was refused, no run took it" });
    match verdict {
        Verdict::Holding { urgent, .. } => {
            n["overrode"] = urgent
                .iter()
                .map(|u| {
                    json!({ "packet": u.packet, "step": u.slug, "priority": u.priority,
                            "title": u.title })
                })
                .collect();
        }
        // Forced without a judgement: the record says the queue was
        // unread rather than claiming nothing was overridden.
        Verdict::Unread(reason) => {
            n["overrode"] = json!([]);
            n["queue_unread"] = json!(reason);
        }
        Verdict::Clear { .. } => n["overrode"] = json!([]),
    }
    n
}

/// What a CLEAR door says on the admission (review 94c4bb83, N1): the
/// urgent rows it read and did not count, each with why — or nothing,
/// when it skipped none. Every candidate excluded used to clear with no
/// data, so a skip naming the work that IS owed (a decided review's
/// release, a repair) reached nobody.
pub(crate) fn admitted(skipped: &[String]) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let mut out = vec![format!(
        "boss dispatch: urgent-first admitted this step — {} urgent step(s) read and not \
         counted, because each is not yours to start now:",
        skipped.len()
    )];
    out.extend(skipped.iter().map(|s| format!("    {s}")));
    Some(out.join("\n"))
}

/// PURE: what an admission that passed over urgent rows records on its
/// run, bounded. `None` when it passed none.
pub(crate) fn passed(skipped: &[String]) -> Option<Value> {
    (!skipped.is_empty()).then(|| {
        let named: Vec<String> = skipped
            .iter()
            .take(PASSED_LISTED)
            .map(|s| s.chars().take(PASSED_CHARS).collect())
            .collect();
        json!({ "count": skipped.len(), "passed": named })
    })
}

/// Which service of the machine door answers `path`, when it is not the
/// jobs API: the exits' row is the dispatcher's, and whether an id is an
/// employee is the people registry's. Everything else the door reads is
/// the jobs API's.
pub(crate) fn service_of(path: &str) -> Option<&'static str> {
    [
        ("/api/dispatcher/", "dispatcher"),
        ("/api/people/", "people"),
    ]
    .into_iter()
    .find_map(|(prefix, service)| path.starts_with(prefix).then_some(service))
}

pub(crate) fn packet_priority(packet: &Value) -> Priority {
    boss_core::priority::on_wire(&packet["priority"]).unwrap_or(Priority::Standard)
}

/// The station selector's question too (design 9115467d Q1): one
/// definition in boss-jobs, so the door and the pull cannot disagree.
pub(crate) fn guarded(priority: Priority) -> Result<bool, String> {
    boss_jobs::urgent_first::guarded(priority)
}

/// The item a car carries — the packet it closes, or one piece of.
fn car_item(job: &Value) -> Option<&str> {
    (text(job, "/kind") == boss_jobs::regions::CAR_KIND)
        .then(|| {
            [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
                .iter()
                .map(|k| text(job, &format!("/metadata/{k}")))
                .find(|id| !id.is_empty())
        })
        .flatten()
}

/// The rank `job` is judged at when the loans could not be read (review
/// e22dd1c6 F1). A packet's own priority, except a car, which is the
/// better of its own and its item's: every car is filed `standard`
/// (boss-jobs car.rs), so the review a trust-boundary hold on an URGENT
/// item waits for read as standard work and was refused. One read, for
/// cars only; an item that cannot be read is an error. This keeps the
/// exact priority number for the band's first-dispatch guard.
pub(crate) async fn effective_priority<F, Fut>(get: &F, job: &Value) -> Result<Priority, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let own = packet_priority(job);
    let Some(item) = car_item(job) else {
        return Ok(own);
    };
    let path = format!("/api/jobs/{item}");
    match get(path.clone()).await {
        // The station selector ranks a car by the same function
        // (design 9115467d Q1).
        Ok(Some(item)) => Ok(boss_jobs::urgent_first::rank(
            own,
            Some(packet_priority(&item)),
        )),
        Ok(None) => Err(format!("{path} answered nothing")),
        Err(e) => Err(format!("{path}: {e:#}")),
    }
}

/// The rank `job` is worked at: its own, or the one it is lent, as the
/// station pulls rank it (backlog 95c4b516). A car takes no rank from its
/// item here: an open item lends it, and one that closed or was put off
/// lends nothing (review b56ab949 F1). `lent` is `None` when the loans
/// could not be read; a car is then ranked with its item, as the door
/// ranked it before loans ([`effective_priority`]).
async fn worked_at<F, Fut>(
    get: &F,
    job: &Value,
    lent: Option<&LentRanks>,
) -> Result<Priority, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    match lent {
        Some(lent) => Ok(lent.above(text(job, "/id"), packet_priority(job))),
        None => effective_priority(get, job).await,
    }
}

/// The ranks lent by work that needs each packet (backlog 95c4b516), as
/// the station pulls take them. The caller says when they cannot be read,
/// and judges with none ([`worked_at`]).
pub(crate) async fn lent_ranks<F, Fut>(get: &F) -> Result<LentRanks, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    match get(LENT_RANKS_PATH.to_string()).await {
        Ok(Some(mut body)) => serde_json::from_value(body["lent"].take())
            .map_err(|e| format!("{LENT_RANKS_PATH}: {e}")),
        Ok(None) => Err(format!("{LENT_RANKS_PATH} answered nothing")),
        Err(e) => Err(format!("{LENT_RANKS_PATH}: {e:#}")),
    }
}

/// The rank an item gives the gate and the car that answer it, in the
/// gate line and on the dock walk: the rank it is worked at, or nothing
/// above standard once it closed or was put off, as [`worked_at`] ranks
/// a car. With the loans unread it is the item's own priority.
pub(crate) fn answered_rank(item: &Value, lent: Option<&LentRanks>) -> Priority {
    let own = packet_priority(item);
    let Some(lent) = lent else {
        return own;
    };
    let ended = matches!(text(item, "/status"), "closed" | "cancelled")
        || boss_jobs::block::deferred(
            text(item, "/kind"),
            boss_jobs::block::hurried(own),
            &item["metadata"],
        )
        .is_some();
    if ended && own.number() > Priority::Standard.number() {
        Priority::Standard
    } else if ended {
        own
    } else {
        lent.above(text(item, "/id"), own)
    }
}

/// The rank a packet named to the door is worked at, with the loans it
/// was read from for the candidates to be judged on. Work urgent by itself
/// needs no loan. Loans that cannot be read are said, and judged without.
pub(crate) async fn rank_with_loans<F, Fut>(
    get: &F,
    job: &Value,
) -> (Option<LentRanks>, Result<Priority, String>)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let mut lent = None;
    if !guarded(packet_priority(job)).unwrap_or(false) {
        match lent_ranks(get).await {
            Ok(read) => lent = Some(read),
            Err(why) => eprintln!(
                "boss dispatch: which work urgent packets need could not be read ({why}); \
                 each packet is judged at its own rank, and a car at its item's"
            ),
        }
    }
    let ranked = worked_at(get, job, lent.as_ref()).await;
    (lent, ranked)
}

/// The queue answer with each row at the rank it is worked at.
fn at_lent_ranks(mut for_me: Value, lent: Option<&LentRanks>) -> Value {
    let Some(lent) = lent else {
        return for_me;
    };
    for row in for_me["data"].as_array_mut().into_iter().flatten() {
        if let Some(loan) = lent.of(text(row, "/job_id")) {
            row["priority"] = json!(rank(packet_priority(row), Some(loan.priority)));
        }
    }
    for_me
}

/// PURE (backlog 402288c2): why a car's READY step is still not work the
/// caller can START, from the two packets around it the queue row does
/// not hold — its item, and the reviewer its review step stands on.
///
/// Measured 2026-11-25: urgent-first refused Codex's landed-review on
/// b44296f4 in favour of car b13b8de9's review. Run 5a25868e had already
/// recorded RELEASE at exactly the head the hold stands at, the hold
/// waited on native evidence another item delivers, and `boss dispatch`
/// refuses that review as decided (80d1c8f5) — so the refusal named, as
/// the first thing to take, a command the next door refuses. It was
/// cleared by hand with `waiting_on`. Two facts now say it for the door:
///
/// - the car's ITEM waits on another packet — David 2026-11-25 (design
///   3f6b579f): a sequencing wait is a block on the item, and the door
///   read `waiting_on` only on the packet it dispatches;
/// - the review is already decided at the head its hold stands at, by
///   the dispatch door's own predicate
///   ([`crate::dispatch::review_already_decided`]), so the two cannot
///   drift: what is owed there is the release or a repair, not a review.
///
/// Two functions, judged in that order by [`confirm`], because the item's
/// wait needs no reviewer: read first, a 502 on the reviewer made a car
/// the record already said nobody could start unread, and dispatch
/// refused standard work over it (review 94c4bb83, B1). And both come
/// AFTER [`excluded`], for the same reason one level up: what the car's
/// own packet says (its `waiting_on`, its status, an unheld review, an
/// open run, a step no longer ready) needs neither read (review 8e653d5c,
/// B1b).
///
/// The wait is read through the one block reader every surface shares
/// (`boss_jobs::block::describe`, backlog e6416efa), so a step-level
/// block on the item names its step as the packet's own does.
fn item_waits(car: &Value, item: &Value) -> Option<String> {
    let on = item.get("metadata").and_then(boss_jobs::block::describe)?;
    Some(format!(
        "its item {} waits on {on} (metadata.waiting_on)",
        id8(car_item(car).unwrap_or(""))
    ))
}

/// The second half of [`item_waits`]'s judgement: a review its reviewer
/// of record already decided at the head the hold stands at.
fn review_decided(car: &Value, slug: &str, reviewer: &Value) -> Option<String> {
    let decided = Some(reviewer)
        .filter(|_| slug == boss_jobs::car::REVIEW_SLUG)
        .and_then(|run| crate::dispatch::review_already_decided(car, run))?;
    let owed = match decided.verdict == boss_jobs::car_release::RELEASE {
        true => match boss_jobs::car_release::reserved_for(car) {
            Some(by) => format!("the release, reserved for {by}"),
            None => "the release".to_string(),
        },
        false => "a repair".to_string(),
    };
    Some(format!(
        "review run {} already judged {} at {}, the head its hold stands at — dispatch refuses \
         it as decided (80d1c8f5); what is owed is {owed}, not a review",
        id8(&decided.review),
        decided.verdict,
        &decided.head[..decided.head.len().min(12)]
    ))
}

/// The exits the live row opens, and the row that opened them.
#[derive(Debug, Clone, PartialEq)]
struct Exits {
    open: std::collections::BTreeSet<Exit>,
    row: String,
}

/// What one walk reads at most once: each kind's active row, the exits'
/// row, and the builder feeds.
#[derive(Default)]
struct Once {
    kind_rows: std::collections::BTreeMap<String, Option<Value>>,
    exits: Option<Result<Exits, String>>,
    feeds: Option<Result<Vec<(String, FeedReading)>, String>>,
}

/// The builder feeds as [`FEED_PATH`] serves them, station by station, or
/// why that answer could not be read (backlog 2aa092a6). A row serving no
/// feed is a station declaring no limit, and no feed at all stops nothing.
async fn read_feeds<F, Fut>(get: &F) -> Result<Vec<(String, FeedReading)>, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let body = match get(FEED_PATH.to_string()).await {
        Ok(Some(body)) => body,
        Ok(None) => return Err(format!("{FEED_PATH} answered nothing")),
        Err(e) => return Err(format!("{FEED_PATH}: {e:#}")),
    };
    body.get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{FEED_PATH} answered no list"))?
        .iter()
        .filter_map(|row| {
            let feed = row.get("feed").filter(|feed| !feed.is_null())?;
            Some((text(row, "/station"), feed))
        })
        .map(|(name, feed)| {
            serde_json::from_value(feed.clone())
                .map(|reading| (name.to_string(), reading))
                .map_err(|e| {
                    format!("the feed {FEED_PATH} serves for `{name}` cannot be read: {e}")
                })
        })
        .collect()
}

/// PURE: the exits of the rule's one active row, out of its versions as
/// the dispatcher serves them.
fn exits_of(versions: Value) -> Result<Exits, String> {
    let row =
        crate::file_early::active_row(urgent_pin::RULE, versions).map_err(|e| format!("{e:#}"))?;
    let named = format!("{} v{}", row.name, row.version);
    let declared: Vec<&String> = row
        .do_steps
        .iter()
        .filter_map(|s| s.args.get(urgent_pin::YIELDS))
        .collect();
    let [declared] = declared.as_slice() else {
        return Err(format!(
            "{named} declares `{}` {} time(s), not once",
            urgent_pin::YIELDS,
            declared.len()
        ));
    };
    let words = boss_dispatcher_handlers::handlers::cadence_roster::string_literal(declared)
        .ok_or_else(|| format!("{named}'s `{}` is not a literal string", urgent_pin::YIELDS))?;
    Ok(Exits {
        open: urgent_pin::exits(&words).map_err(|e| format!("{named}: {e}"))?,
        row: named,
    })
}

/// How a candidate every other door would admit stands to the exits.
#[derive(Debug, PartialEq)]
enum Stands {
    /// It carries no mark of one.
    Unmarked,
    /// It yields, and why.
    Yields(String),
    /// It carries a mark and holds, and why.
    Holds(String),
}

/// Does urgent-first yield past this step (backlog 3eb1d84d)? Asked last,
/// of a step every other door admits, and only off what the record says:
///
/// - `human-only`: the step is `human_only`, or its declared wait
///   ([`boss_jobs::step_wait`], the STEP `waiting_on`) names a person the
///   employee registry holds. An agent cannot end either.
/// - `red-gate`: the step was returned to ready for a red
///   ([`urgent_pin::RETURNED_FOR_RED`]), the run it names was this very
///   step's and is closed, the gate-run is that run's and closed `failed`,
///   and no newer gate stands on its branch. A repair in hand is an open
///   run, which [`excluded`] already counts. The mark is step metadata any
///   writer can merge, so it is only where to look: one naming another
///   item's red gate does not pass this one.
///
/// EVERY UNREAD FACT HOLDS: the row, the gate-run, the branch's gates or
/// the person that cannot be read leaves the item pinning as it did, with
/// the read named in the refusal. A read here never makes the candidate
/// `Unread`: nothing about the step's own startability was in doubt.
async fn exit<F, Fut>(get: &F, packet: &str, step: &Value, me: &[String], once: &mut Once) -> Stands
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let metadata = step.get("metadata").unwrap_or(&Value::Null);
    let marked = |key: &str| {
        metadata
            .get(key)
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    };
    let human = boss_jobs::human_only::declared(metadata);
    let (waits, red) = (
        marked(boss_jobs::block::WAITING_ON),
        marked(urgent_pin::RETURNED_FOR_RED),
    );
    if !human && !waits && !red {
        return Stands::Unmarked;
    }
    if once.exits.is_none() {
        let path = format!("/api/dispatcher/rules/{}/versions", urgent_pin::RULE);
        once.exits = Some(match get(path.clone()).await {
            Ok(Some(versions)) => exits_of(versions),
            Ok(None) => Err(format!("{path} answered nothing")),
            Err(e) => Err(format!("{path}: {e:#}")),
        });
    }
    let exits = match &once.exits {
        Some(Ok(exits)) => exits,
        Some(Err(why)) => {
            return Stands::Holds(format!("the exits' row could not be read: {why}"));
        }
        None => return Stands::Unmarked,
    };
    let mut holds = Vec::new();
    if human || waits {
        match exits.open.contains(&Exit::HumanOnly) {
            false => holds.push("a person's move is not an exit".to_string()),
            true if human => {
                return Stands::Yields(format!(
                    "its step is human_only, so no agent may take it (exit human-only, {})",
                    exits.row
                ));
            }
            true => match persons_move(get, metadata, me).await {
                Ok(why) => {
                    return Stands::Yields(format!("{why} (exit human-only, {})", exits.row));
                }
                Err(why) => holds.push(why),
            },
        }
    }
    if red {
        match exits.open.contains(&Exit::RedGate) {
            false => holds.push("a red gate is not an exit".to_string()),
            true => match standing_red(get, packet, step).await {
                Ok(why) => {
                    return Stands::Yields(format!("{why} (exit red-gate, {})", exits.row));
                }
                Err(why) => holds.push(why),
            },
        }
    }
    Stands::Holds(format!("{} ({})", holds.join("; "), exits.row))
}

/// The step's declared wait, when it is a person's to end; else why it is
/// not one this door can pass.
async fn persons_move<F, Fut>(get: &F, metadata: &Value, me: &[String]) -> Result<String, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    use boss_jobs::step_wait::{Declaration, Target};
    let wait = metadata
        .get(boss_jobs::block::WAITING_ON)
        .and_then(Declaration::parse)
        .ok_or("its step's waiting_on does not parse as {on, id, since, why}")?;
    if wait.on != Target::Person {
        return Err(
            "its step waits on a packet; record that with boss block, on the item".to_string(),
        );
    }
    if wait.since > boss_clock_client::wall_now() {
        return Err(format!(
            "its step's wait is dated {}, ahead of now",
            wait.since
        ));
    }
    // One path segment of a registry id, never a caller-supplied URL; and
    // never the caller, whose own move is what this door is asking for.
    let plain = wait
        .id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if !plain
        || me.contains(&wait.id)
        || boss_jobs::owner_resolution::is_automation_shaped(&wait.id)
    {
        return Err(format!(
            "its step waits on {:?}, which is not a person's id",
            wait.id
        ));
    }
    let path = format!("/api/people/{}/exists", wait.id);
    match get(path.clone()).await {
        Ok(Some(body)) => match body.get("exists").and_then(Value::as_bool) {
            Some(true) => Ok(format!(
                "its step waits on {} since {}: {}",
                wait.id,
                wait.since.format("%Y-%m-%d %H:%MZ"),
                wait.why.chars().take(120).collect::<String>()
            )),
            Some(false) => Err(format!(
                "its step waits on {}, whom the employee registry does not hold",
                wait.id
            )),
            None => Err(format!("{path} did not say whether {} exists", wait.id)),
        },
        Ok(None) => Err(format!("{path} answered nothing")),
        Err(e) => Err(format!("{path}: {e:#}")),
    }
}

/// The red the step was returned for, when it still stands on its branch;
/// else why it is not one this door can pass.
async fn standing_red<F, Fut>(get: &F, packet: &str, step: &Value) -> Result<String, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    let red = |at: &str| {
        text(
            step,
            &format!("/metadata/{}{at}", urgent_pin::RETURNED_FOR_RED),
        )
    };
    let (gate, run) = (red("/gate_run/id"), red("/from_run"));
    if [gate, run]
        .iter()
        .any(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err("the red its step was returned for names no gate-run and run".to_string());
    }
    let read = |path: String| {
        let fut = get(path.clone());
        async move {
            fut.await
                .map_err(|e| format!("{path}: {e:#}"))
                .and_then(|b| b.ok_or_else(|| format!("{path} answered nothing")))
        }
    };
    let ended = read(format!("/api/jobs/{run}")).await?;
    if text(&ended, "/id") != run
        || text(&ended, "/kind") != crate::dispatch::RUN_KIND
        || text(&ended, "/status") != "closed"
        || text(&ended, "/metadata/packet") != packet
        || text(&ended, "/metadata/step") != text(step, "/spec_slug")
    {
        return Err(format!("run {} is not a closed run of this step", id8(run)));
    }
    let judged = read(format!("/api/jobs/{gate}")).await?;
    let branch = text(&judged, "/metadata/branch");
    if text(&judged, "/id") != gate
        || text(&judged, "/kind") != "gate-run"
        || text(&judged, "/metadata/agent_run") != run
        || branch.is_empty()
    {
        return Err(format!(
            "gate-run {} is not run {}'s gate",
            id8(gate),
            id8(run)
        ));
    }
    if text(&judged, "/status") != "closed" || text(&judged, "/metadata/outcome") != "failed" {
        return Err(format!(
            "gate-run {} reads {} {:?}, not closed failed",
            id8(gate),
            text(&judged, "/status"),
            text(&judged, "/metadata/outcome")
        ));
    }
    let doc = json!({ "branch": branch }).to_string();
    let path = format!(
        "/api/jobs?kind=gate-run&metadata={}&order=newest&limit={}",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE),
        crate::gate::measurement::NEWEST
    );
    let newest = crate::train::rows(Some(read(path).await?)).map_err(|e| format!("{e:#}"))?;
    // Re-read off the row: a server that ignored `metadata=` or a denied
    // read answers a page that is not this branch's gates.
    match crate::gate::measurement::newest_word(&newest) {
        Some(row) if text(row, "/metadata/branch") == branch && text(row, "/id") == gate => {
            Ok(format!(
                "its gate {} on {branch} is red and nobody is repairing it",
                id8(gate)
            ))
        }
        Some(row) if text(row, "/metadata/branch") == branch => Err(format!(
            "gate-run {} is newer than the red {} on {branch}",
            id8(text(row, "/id")),
            id8(gate)
        )),
        _ => Err(format!("the gates of {branch} could not be read")),
    }
}

/// One candidate, read.
enum Read {
    Counts(Urgent),
    NotCounted(String),
    /// A car whose item is not urgent: not urgent work, said nowhere.
    NotUrgent,
    Unread(String),
}

/// The same read that would bind the dispatch to a specific repair.
/// A failed read must leave the urgent step in line.
async fn is_confirmed_repair<F, Fut, G>(get: &F, forge: &G, packet: &str) -> Result<bool, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
    G: Fn(&str) -> anyhow::Result<String>,
{
    use crate::dispatch::RepairRead;
    let read = crate::dispatch::read_item_cars(packet, get, forge)
        .await
        .map_err(|why| format!("{why:#}"))?;
    if let Some(why) = read.unread_partials {
        return Err(why);
    }
    match read.in_flight {
        Some((_, RepairRead::Owed(_))) => Ok(true),
        Some((_, RepairRead::Unread(why))) => Err(why),
        _ => Ok(false),
    }
}

/// Confirm one candidate with the reads a dispatch of it would make: its
/// packet, for a car its item (what it waits on), the cars that name it (not for
/// a car — no car names a car), the open runs that name it, and its
/// kind's row when the step carries no projected block, once per kind.
/// Any read that fails makes THIS candidate unread, and nothing else.
async fn confirm<F, Fut, G>(
    get: &F,
    forge: &G,
    row: &Value,
    me: &[String],
    once: &mut Once,
    target_feeds: bool,
    lent: Option<&LentRanks>,
) -> Read
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
    G: Fn(&str) -> anyhow::Result<String>,
{
    let packet = text(row, "/job_id");
    let read = |path: String| {
        let fut = get(path.clone());
        async move {
            fut.await
                .map_err(|e| format!("{path}: {e:#}"))
                .and_then(|b| b.ok_or_else(|| format!("{path} answered nothing")))
        }
    };
    let list = |path: String| {
        let fut = read(path.clone());
        async move {
            let answer = fut.await?;
            let total = answer.get("total").and_then(Value::as_u64);
            let rows = crate::train::rows(Some(answer)).map_err(|e| format!("{e:#}"))?;
            if row["at_station"] == true && total != Some(rows.len() as u64) {
                return Err(format!("{path} did not return the full list"));
            }
            Ok(rows)
        }
    };
    let job = match read(format!("/api/jobs/{packet}")).await {
        Ok(job) => job,
        Err(why) => return Read::Unread(why),
    };
    let priority = match worked_at(get, &job, lent).await {
        Ok(priority) => priority,
        Err(why) => return Read::Unread(why),
    };
    match guarded(priority) {
        Ok(true) => {}
        Ok(false) => return Read::NotUrgent,
        Err(why) => return Read::Unread(why),
    }
    // B1 (fc24ec5f): an actor's own held car is somebody else's review
    // work, even when that review was nominated to one of its aliases.
    if text(&job, "/kind") == boss_jobs::regions::CAR_KIND
        && let Some(builder) = boss_jobs::car_release::builder_run(&job)
    {
        let builder = match read(format!("/api/jobs/{builder}")).await {
            Ok(builder) => builder,
            Err(why) => return Read::Unread(why),
        };
        let actor = text(&builder, "/metadata/agent");
        if text(&builder, "/kind") != "agent-run" || actor.trim().is_empty() {
            return Read::Unread("the car's builder run names no agent".into());
        }
        if me.iter().any(|id| id == actor) {
            return Read::NotCounted(
                "you built this car — its review belongs to another actor".into(),
            );
        }
    }
    let cars = match car_item(&job) {
        Some(_) => Vec::new(),
        None => match list(crate::dispatch::cars_for_item_query(packet)).await {
            Ok(cars) => cars,
            Err(why) => return Read::Unread(why),
        },
    };
    let runs = match list(open_runs_query(packet)).await {
        Ok(runs) => runs,
        Err(why) => return Read::Unread(why),
    };
    let step = crate::envelope::steps(&job)
        .into_iter()
        .find(|s| text(s, "/id") == text(row, "/step/id"))
        .cloned()
        .unwrap_or(Value::Null);
    let kind = text(&job, "/kind").to_string();
    // F2: a row that cannot be read is not a row declaring no block —
    // the error is this candidate's, as `next_at` propagates it.
    if crate::dispatch::block_on_step(&step).is_none() && !once.kind_rows.contains_key(&kind) {
        match get(format!("/api/workflows/{kind}")).await {
            Ok(r) => {
                once.kind_rows.insert(kind.clone(), r);
            }
            Err(e) => return Read::Unread(format!("/api/workflows/{kind}: {e:#}")),
        }
    }
    let kind_row = once.kind_rows.get(&kind).and_then(Option::as_ref);
    // What a carrying car at its gate says is its newest gate-run's
    // verdict (801aa00a): only such a car costs the read, and a failed one
    // is said in the text, never this candidate's standing.
    let gates = crate::orient::car_gate::read(&cars, get).await;
    if let Some(why) = excluded(row, &job, kind_row, &cars, &runs, me, &gates) {
        return Read::NotCounted(why);
    }
    // `excluded` has refused a step with no block, so this is the block's
    // profile. The run is filed under the profile the venue door gives it,
    // applied after this door (review 0895a394 F1): a builder block on a
    // packet declaring a tenant repo is filed as the tenant builder, whose
    // claim no feed judges, or refused there, filing nothing. Neither is a
    // builder's claim, so neither is judged at the feed, and it counts as
    // before 2aa092a6. The declaration is the one fact the venue reads for
    // that choice ([`crate::dispatch::declared_tenant_repo`]).
    let profile = crate::dispatch::settings_for(&step, kind_row)
        .map(|s| s.profile)
        .filter(|_| crate::dispatch::declared_tenant_repo(&job).is_none());
    // 402288c2: a car's item, then its reviewer of record, read as a
    // dispatch of it would read them ([`item_waits`], [`review_decided`]),
    // and only for a car `excluded` left counted — what its own packet
    // says needs neither read (review 8e653d5c, B1b). The item is read a
    // second time here when the loans were unread, so it stays the
    // one dispatch shares; a failed read is this candidate's. The item's
    // wait is judged BEFORE the reviewer is read (review 94c4bb83, B1),
    // and the reviewer is read only for the review step, the one its
    // verdict can decide.
    if text(&job, "/kind") == boss_jobs::regions::CAR_KIND {
        if let Some(id) = car_item(&job) {
            match read(format!("/api/jobs/{id}")).await {
                Ok(item) => {
                    if let Some(why) = item_waits(&job, &item) {
                        return Read::NotCounted(why);
                    }
                }
                Err(why) => return Read::Unread(why),
            }
        }
        let slug = text(row, "/step/spec_slug");
        if slug == boss_jobs::car::REVIEW_SLUG
            && let Some(id) = boss_jobs::car_release::reviewer_of_record(&job)
        {
            match read(format!("/api/jobs/{id}")).await {
                Ok(run) => {
                    if let Some(why) = review_decided(&job, slug, &run) {
                        return Read::NotCounted(why);
                    }
                }
                Err(why) => return Read::Unread(why),
            }
        }
    }
    // A standard builder may win newly opened room between this walk
    // and its claim. Feed availability can yield to downstream work,
    // never to another builder (review 334cca65 F4).
    let mut feed_holds = None;
    if !target_feeds
        && let Some(profile) = profile.filter(|p| p == boss_jobs::station_feed::FEEDING_PROFILE)
    {
        if once.feeds.is_none() {
            once.feeds = Some(read_feeds(get).await);
        }
        match &once.feeds {
            Some(Ok(feeds)) => {
                use boss_jobs::urgent_first::AtTheFeed;
                let served = feeds.iter().map(|(name, feed)| (name.as_str(), feed));
                match boss_jobs::urgent_first::stopped_by_the_feed(&profile, false, served.clone())
                {
                    AtTheFeed::Starts => {}
                    AtTheFeed::Stopped(why) => return Read::NotCounted(why),
                    // A part the claim's answer turns on was not served
                    // (review 0895a394 F3): it holds, and says which.
                    AtTheFeed::Unjudged(why) => feed_holds = Some(why),
                }
                // Only pay for the exact repair read when ordinary room
                // and access to the urgent pass would differ (F6).
                if let AtTheFeed::Stopped(why) =
                    boss_jobs::urgent_first::stopped_by_the_feed(&profile, true, served)
                {
                    match is_confirmed_repair(get, forge, packet).await {
                        Ok(true) => return Read::NotCounted(why),
                        Ok(false) => {}
                        Err(why) => {
                            feed_holds = Some(format!("its repair could not be read: {why}"))
                        }
                    }
                }
            }
            Some(Err(why)) => {
                feed_holds = Some(format!("the builder feed could not be read: {why}"));
            }
            None => {}
        }
    }
    let holds = match exit(get, packet, &step, me, once).await {
        Stands::Unmarked => None,
        Stands::Yields(why) => return Read::NotCounted(why),
        Stands::Holds(why) => Some(why),
    };
    let holds = match (feed_holds, holds) {
        (Some(feed), Some(exit)) => Some(format!("{feed}; {exit}")),
        (feed, exit) => feed.or(exit),
    };
    Read::Counts(Urgent {
        packet: packet.to_string(),
        title: text(row, "/job_title").to_string(),
        workflow: text(row, "/workflow").to_string(),
        slug: text(row, "/step/spec_slug").to_string(),
        priority: priority.to_string(),
        at_station: row["at_station"] == true,
        opened_on: text(row, "/opened_on").parse().ok(),
        ready_since: ready_since(&job, &step),
        holds,
    })
}

/// Read candidates in drain order until the first confirmed urgent work
/// holds, or every candidate is judged. Clear requires a complete walk;
/// a failed read without a confirmed candidate remains Unread.
pub(crate) async fn judge_for_dispatch<F, Fut, G>(
    get: F,
    forge: G,
    target: &str,
    target_feeds: bool,
    at_stations: bool,
    lent: Option<&LentRanks>,
) -> Verdict
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
    G: Fn(&str) -> anyhow::Result<String>,
{
    // The unfiltered role population is not an eligibility answer, and
    // paging it refused every dispatch (fa402f71). Read own rows and, when
    // `at_stations`, a separately bounded native station projection.
    let for_me = match crate::top_board::read_own(&get).await {
        Ok(body) => at_lent_ranks(body, lent),
        Err(why) => return Verdict::Unread(why),
    };
    // F4 (review e22dd1c6): the server sorts the queue oldest first and
    // clamps it at its limit, so a cut drops the NEWEST rows — the
    // freshly filed urgent ones. A cut answer is unread, never clear,
    // judged by the one reader every for=me caller shares (backlog
    // 09074ada landed it on main while this car waited; one definition).
    if let Some(why) = crate::top_board::for_me_cut(&for_me) {
        return Verdict::Unread(format!("the queue answer is cut: {why}"));
    }
    let me = crate::top_board::for_ids(&for_me);
    let candidates = match queued(&for_me, target) {
        Ok(candidates) => candidates,
        Err(why) => return Verdict::Unread(why),
    };
    let mut candidates: Vec<Value> = candidates.into_iter().cloned().collect();
    if at_stations {
        match station_candidates(&get, &me, target).await {
            Ok(rows) => candidates.extend(rows),
            Err(why) => return Verdict::Unread(why),
        }
    }
    candidates.sort_by_key(|r| {
        (
            std::cmp::Reverse(packet_priority(r).number()),
            text(r, "/opened_on").to_string(),
            text(r, "/job_id").to_string(),
        )
    });
    let mut once = Once::default();
    let mut skipped = Vec::new();
    let mut unread = Vec::new();
    for row in &candidates {
        let at = format!(
            "{} {}",
            id8(text(row, "/job_id")),
            text(row, "/step/spec_slug")
        );
        match confirm(&get, &forge, row, &me, &mut once, target_feeds, lent).await {
            Read::Counts(u) => {
                return Verdict::Holding {
                    who: crate::top_board::for_whom(&for_me),
                    urgent: vec![u],
                    skipped,
                };
            }
            Read::NotCounted(why) => skipped.push(format!("{at} — {why}")),
            Read::NotUrgent => {}
            Read::Unread(why) => {
                skipped.push(format!("{at} — unread: {why}"));
                unread.push(format!("{at}: {why}"));
            }
        }
    }
    match unread.is_empty() {
        true => Verdict::Clear { skipped },
        false => Verdict::Unread(unread.join("; ")),
    }
}

async fn station_candidates<F, Fut>(
    get: &F,
    aliases: &[String],
    target: &str,
) -> Result<Vec<Value>, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    use boss_jobs::urgent_first::{STATION_CANDIDATES_LIMIT, STATION_CANDIDATES_PATH};
    let body = get(STATION_CANDIDATES_PATH.into())
        .await
        .map_err(|e| format!("reading urgent station work: {e:#}"))?
        .ok_or("the urgent station candidate read returned no body")?;
    if !aliases.iter().any(|id| id == text(&body, "/actor")) {
        return Err("the urgent station candidate read did not identify the caller".into());
    }
    let rows = body["data"]
        .as_array()
        .filter(|rows| rows.len() <= STATION_CANDIDATES_LIMIT)
        .ok_or("the urgent station candidate read returned no bounded rows")?;
    let mut seen = std::collections::BTreeSet::new();
    let mut candidates = Vec::new();
    for row in rows {
        let packet = text(row, "/job_id");
        let step = text(row, "/step/id");
        if uuid::Uuid::parse_str(packet).is_err()
            || step.is_empty()
            || text(row, "/step/spec_slug").is_empty()
            || text(row, "/step/status") != "ready"
            || !row.pointer("/step/assignee_id").is_some_and(Value::is_null)
            || !guarded(packet_priority(row))?
            || !seen.insert(step)
        {
            return Err("the urgent station candidate read returned an invalid row".into());
        }
        if packet != target {
            let mut row = row.clone();
            row["at_station"] = json!(true);
            candidates.push(row);
        }
    }
    Ok(candidates)
}

/// The open agent-runs that name `packet` — narrowed at the server by the
/// containment door, and re-read off each row by [`excluded`], since a
/// server that ignored `metadata=` would answer the unfiltered page.
fn open_runs_query(packet: &str) -> String {
    let doc = json!({ "packet": packet }).to_string();
    format!(
        "/api/jobs?kind={}&status=open&metadata={}&limit=50",
        crate::dispatch::RUN_KIND,
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn judge<F, Fut>(get: F, target: &str) -> Verdict
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
    {
        judge_for_dispatch(get, |_| Ok("1".repeat(40)), target, false, false, None).await
    }

    const TARGET: &str = "39d0b528-ff69-4cb8-ba82-408b641da66c";
    const URGENT: &str = "c1d16aa6-0000-4000-8000-000000000001";
    const OTHER: &str = "ab09f1af-0000-4000-8000-000000000002";
    const ME: [&str; 2] = ["agent-claude-b", "claude-b@algedonic.dev"];

    fn me() -> Vec<String> {
        ME.iter().map(|s| s.to_string()).collect()
    }

    /// [`super::excluded`] with no gate-run read: no fixture here stands a
    /// car at its gate but the one that reads it through [`judge`].
    fn excluded(
        row: &Value,
        job: &Value,
        kind_row: Option<&Value>,
        cars: &[Value],
        runs: &[Value],
        me: &[String],
    ) -> Option<String> {
        super::excluded(row, job, kind_row, cars, runs, me, &Default::default())
    }

    fn row(job: &str, priority: &str, status: &str, assignee: Option<&str>) -> Value {
        json!({
            "job_id": job, "job_title": "Fix the urgent thing", "workflow": "backlog-item",
            "priority": priority, "opened_on": "2026-10-18",
            "step": { "id": format!("{job}-build"), "spec_slug": "build", "status": status,
                      "assignee_id": assignee, "metadata": {} },
        })
    }

    /// The caller's OWN queue as the door reads it — `for=me&held=own`,
    /// which echoes the selector and no roles (backlog fa402f71).
    fn for_me(rows: Vec<Value>) -> Value {
        let n = rows.len();
        json!({ "data": rows, "total": n,
                "for": { "ids": ME, "roles": [], "held": "own" } })
    }

    #[tokio::test]
    async fn named_dispatch_counts_confirmed_unnamed_station_work() {
        let mut urgent = packet(URGENT, json!({}));
        urgent["steps"][1]["assignee_id"] = Value::Null;
        let (get, _) = served(vec![
            ("/api/jobs/assignments?for=me".into(), Ok(for_me(vec![]))),
            (
                boss_jobs::urgent_first::STATION_CANDIDATES_PATH.into(),
                Ok(json!({
                    "actor": ME[0],
                    "data": [row(URGENT, "urgent", "ready", None)]
                })),
            ),
            (at(URGENT), Ok(urgent)),
            ("/api/jobs?".into(), empty()),
        ]);
        match judge_for_dispatch(get, |_| Ok("1".repeat(40)), TARGET, true, true, None).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent[0].packet, URGENT);
                assert!(urgent[0].at_station);
            }
            other => panic!("expected the eligible station work to hold, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn unread_station_work_cannot_clear_named_dispatch() {
        let (get, _) = served(vec![
            ("/api/jobs/assignments?for=me".into(), Ok(for_me(vec![]))),
            (
                boss_jobs::urgent_first::STATION_CANDIDATES_PATH.into(),
                Err("the station projection is unavailable"),
            ),
        ]);
        let verdict = judge_for_dispatch(get, |_| unreachable!(), TARGET, true, true, None).await;
        assert!(matches!(verdict, Verdict::Unread(why) if why.contains("unavailable")));
    }

    #[tokio::test]
    async fn named_dispatch_rechecks_waits_whole_cars_and_reassignments() {
        let mut waiting = packet(URGENT, json!({"waiting_on": OTHER}));
        waiting["steps"][1]["assignee_id"] = Value::Null;
        let mut carried = packet(URGENT, json!({}));
        carried["steps"][1]["assignee_id"] = Value::Null;
        let mut reassigned = carried.clone();
        reassigned["steps"][1]["assignee_id"] = json!("another-agent");
        let parked = json!({
            "id": OTHER, "kind": boss_jobs::regions::CAR_KIND, "status": "open",
            "metadata": {boss_jobs::car::BACKLOG_ITEM: URGENT}
        });
        for (job, cars, why) in [
            (waiting, vec![], "waits on"),
            (carried, vec![parked], "car"),
            (reassigned, vec![], "no longer ready"),
        ] {
            let (get, _) = served(vec![
                ("/api/jobs/assignments?for=me".into(), Ok(for_me(vec![]))),
                (
                    boss_jobs::urgent_first::STATION_CANDIDATES_PATH.into(),
                    Ok(json!({"actor":ME[0], "data":[row(URGENT, "urgent", "ready", None)]})),
                ),
                (at(URGENT), Ok(job)),
                (
                    crate::dispatch::cars_for_item_query(URGENT),
                    Ok(json!({"total":cars.len(), "data":cars})),
                ),
                ("/api/jobs?".into(), empty()),
            ]);
            match judge_for_dispatch(get, |_| unreachable!(), TARGET, true, true, None).await {
                Verdict::Clear { skipped } => assert!(skipped[0].contains(why), "{skipped:?}"),
                verdict => panic!("expected {why} to leave the named dispatch clear: {verdict:?}"),
            }
        }
    }

    /// The urgent packet as the jobs API answers it: open, its build
    /// READY and nominated to the caller's alias, the block projected.
    fn packet(id: &str, metadata: Value) -> Value {
        json!({
            "id": id, "kind": "backlog-item", "title": "Fix the urgent thing",
            "status": "open", "priority": "urgent", "opened_on": "2026-10-18",
            "metadata": metadata,
            "steps": [
                { "id": format!("{id}-triage"), "spec_slug": "triage", "status": "completed",
                  "completed_at": "2026-10-20T10:00:00Z", "metadata": {} },
                { "id": format!("{id}-build"), "spec_slug": "build", "status": "ready",
                  "assignee_id": "claude-b@algedonic.dev",
                  "metadata": { "agent_profile": "builder", "agent_model": "opus-5-5",
                                "agent_budget_usd": 5.0, "agent_effort": "high" } },
            ],
        })
    }

    /// THE CANDIDATES ARE THE CALLER'S OWN READY URGENT STEPS. Measured
    /// shape: the live `for=me` answer for agent-claude on 2026-10-20
    /// held 817 rows — its own nominations, and every step its role
    /// reaches held by others or by nobody — of which seven were urgent,
    /// ready and assigned to it. Only those seven are the actor's to take.
    #[test]
    fn only_the_callers_ready_urgent_steps_are_candidates() {
        let answer = for_me(vec![
            row(URGENT, "urgent", "ready", Some("claude-b@algedonic.dev")),
            row(OTHER, "emergency", "ready", Some("agent-claude-b")),
            row("someone-else-0000", "urgent", "ready", Some("agent-claude")),
            row("role-reached-0000", "urgent", "ready", None),
            row(
                "already-active-00",
                "urgent",
                "active",
                Some("agent-claude-b"),
            ),
            row(
                "standard-work-000",
                "standard",
                "ready",
                Some("agent-claude-b"),
            ),
            row(TARGET, "urgent", "ready", Some("agent-claude-b")),
            // The same step read under both ids is one step.
            row(URGENT, "urgent", "ready", Some("claude-b@algedonic.dev")),
        ]);
        let got: Vec<&str> = queued(&answer, TARGET)
            .unwrap()
            .iter()
            .filter_map(|r| r.get("job_id").and_then(Value::as_str))
            .collect();
        // In the drain order: the emergency before the urgent one.
        assert_eq!(got, vec![OTHER, URGENT]);
    }

    /// WHAT DOES NOT COUNT, each with its reason — the shapes the item
    /// names: a step an open run carries, a packet waiting on a design,
    /// an item a held car carries; and the ones a stale queue row can
    /// show: a packet closed or a step moved on since the row was read.
    #[test]
    fn unstartable_urgent_work_is_not_counted_and_says_why() {
        let r = row(URGENT, "urgent", "ready", Some("claude-b@algedonic.dev"));
        let clean = packet(URGENT, json!({}));
        assert_eq!(
            excluded(&r, &clean, None, &[], &[], &me()),
            None,
            "it counts"
        );

        let design = "9f1d0c2a-0000-4000-8000-00000000d351";
        let waiting = packet(URGENT, json!({ "waiting_on": design }));
        let why = excluded(&r, &waiting, None, &[], &[], &me()).expect("waits");
        assert!(why.contains("waits on 9f1d0c2a"), "{why}");
        // A block on one STEP of the blocker (`boss block --on
        // <job>:<step>`, e6416efa) is skipped too, and says which step.
        let on_step = packet(
            URGENT,
            boss_jobs::block::block_patch(design, Some("merged"), "after it lands", "a", "t"),
        );
        let why = excluded(&r, &on_step, None, &[], &[], &me()).expect("waits on a step");
        assert!(why.contains("waits on 9f1d0c2a:merged"), "{why}");
        // A cleared wait is the dispatcher's empty string: it counts.
        let cleared = packet(URGENT, json!({ "waiting_on": "" }));
        assert_eq!(excluded(&r, &cleared, None, &[], &[], &me()), None);

        let run = json!({ "id": "5b1d2c3e-0000-4000-8000-000000000001", "kind": "agent-run",
                          "status": "open",
                          "metadata": { "packet": URGENT, "step": "build" } });
        let why =
            excluded(&r, &clean, None, &[], std::slice::from_ref(&run), &me()).expect("carried");
        assert!(why.contains("open run 5b1d2c3e"), "{why}");
        // A run on ANOTHER step of the packet, or a closed one, carries
        // nothing of this step.
        let mut elsewhere = run.clone();
        elsewhere["metadata"]["step"] = json!("triage");
        let mut closed = run;
        closed["status"] = json!("closed");
        assert_eq!(
            excluded(&r, &clean, None, &[], &[elsewhere, closed], &me()),
            None
        );

        // Parked HELD at the dock awaiting its review — the shape the
        // item names, read in MY WORK's words.
        let held_car = json!({
            "id": "e7f3ed8c-0000-4000-8000-0000000000ca", "kind": "ship-a-change",
            "status": "open",
            "metadata": { "backlog_item": URGENT, "branch": "fix/the-urgent-thing" },
            "steps": [{ "id": "c-review", "spec_slug": "review", "title": "Open for review",
                        "status": "ready",
                        "metadata": { "hold": "trust-boundary car: waits for its review" } }],
        });
        let why = excluded(&r, &clean, None, &[held_car], &[], &me()).expect("carried");
        assert!(why.contains("HELD at the dock"), "{why}");
        assert!(why.contains("fix/the-urgent-thing"), "{why}");

        // A component is explanatory provenance, not the closing edge:
        // remaining urgent work keeps precisely its existing eligibility.
        let partial = json!({
            "id":"11111111-0000-4000-8000-000000000000", "status":"open",
            "metadata":{"partial_item":URGENT,"branch":"fix/a-component"},
            "steps":[{"spec_slug":"review","title":"Open for review","status":"ready","metadata":{"hold":"component review"}}]
        });
        assert_eq!(excluded(&r, &clean, None, &[partial], &[], &me()), None);

        let mut shut = clean.clone();
        shut["status"] = json!("closed");
        assert!(excluded(&r, &shut, None, &[], &[], &me()).is_some());

        let mut moved = clean.clone();
        moved["steps"][1]["assignee_id"] = json!("agent-claude");
        let why = excluded(&r, &moved, None, &[], &[], &me()).expect("not mine now");
        assert!(why.contains("no longer ready for you"), "{why}");

        // No projected block, and no row to read one from: nothing can
        // dispatch it, so the caller is not refused in its favour.
        let mut bare = clean.clone();
        bare["steps"][1]["metadata"] = json!({ "authority_role": "platform-admin" });
        let why = excluded(&r, &bare, None, &[], &[], &me()).expect("undispatchable");
        assert!(why.contains("no agent block"), "{why}");
        let row_block = json!({ "kind": "backlog-item", "steps": [
            { "title": "build", "agent": { "profile": "builder", "model": "opus-5[1m]",
                                           "budget_usd": 5, "effort": "high" } } ] });
        assert_eq!(
            excluded(&r, &bare, Some(&row_block), &[], &[], &me()),
            None,
            "the active row's block makes it dispatchable"
        );
    }

    #[test]
    fn a_closed_whole_answer_car_cannot_pin_urgent_first() {
        let row = row(URGENT, "urgent", "ready", Some("claude-b@algedonic.dev"));
        let job = packet(URGENT, json!({}));
        let landed = json!({
            "id": "f47861a5-0000-4000-8000-0000000000ca",
            "kind": "ship-a-change",
            "status": "closed",
            "metadata": {
                "backlog_item": URGENT,
                "branch": "fix/the-urgent-thing",
                "outcome": "merged"
            }
        });
        let why = excluded(&row, &job, None, std::slice::from_ref(&landed), &[], &me())
            .expect("the ordinary dispatch would refuse a closed whole answer");
        assert!(why.contains("f47861a5"), "{why}");

        // A partial answer, a superseded answer, and an unrelated whole
        // answer do not prove that the ordinary dispatch would refuse.
        let mut partial = landed.clone();
        partial["metadata"] = json!({ "partial_item": URGENT, "outcome": "merged" });
        let mut superseded = landed.clone();
        superseded["metadata"][boss_jobs::car_supersede::SUPERSEDED_MARKER] = json!(true);
        let mut unrelated = landed.clone();
        unrelated["metadata"]["backlog_item"] = json!(OTHER);
        assert_eq!(
            excluded(
                &row,
                &job,
                None,
                &[partial, superseded, unrelated],
                &[],
                &me()
            ),
            None
        );

        // The delivered item's read-back is exempt from the same door.
        let mut read_back = job;
        read_back["steps"][1]["spec_slug"] = json!("prove-delivery");
        read_back["steps"].as_array_mut().unwrap().push(json!({
            "spec_slug": "build",
            "status": "completed",
            "metadata": { "disposition": "delivered" }
        }));
        let mut read_back_row = row;
        read_back_row["step"]["spec_slug"] = json!("prove-delivery");
        assert_eq!(
            excluded(&read_back_row, &read_back, None, &[landed], &[], &me()),
            None
        );
    }

    /// THE REFUSAL NAMES THE WORK, ITS WAIT, THE COMMAND AND THE ESCAPE.
    #[test]
    fn the_refusal_names_each_item_the_first_command_and_the_escape() {
        let now = "2026-10-20T16:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let urgent = vec![
            Urgent {
                packet: URGENT.into(),
                title: "Fix the urgent thing".into(),
                workflow: "backlog-item".into(),
                slug: "build".into(),
                priority: "urgent".into(),
                at_station: false,
                opened_on: "2026-10-18".parse().ok(),
                ready_since: "2026-10-20T10:00:00Z".parse().ok(),
                holds: Some("the gates of fix/x could not be read".into()),
            },
            Urgent {
                packet: OTHER.into(),
                title: "Another".into(),
                workflow: "user-feedback".into(),
                slug: "triage".into(),
                priority: "urgent".into(),
                at_station: false,
                opened_on: "2026-10-19".parse().ok(),
                ready_since: None,
                holds: None,
            },
        ];
        let skipped = vec!["d846e0c8 build — waits on 9f1d0c2a".to_string()];
        let text = refusal(TARGET, "build", "agent-claude-b", &urgent, &skipped, now);
        assert!(text.contains("URGENT FIRST"), "{text}");
        assert!(text.contains("39d0b528"), "names the standard step: {text}");
        assert!(text.contains("c1d16aa6"), "{text}");
        assert!(text.contains("ready at least 6h"), "{text}");
        assert!(text.contains("ab09f1af"), "{text}");
        assert!(
            text.contains("boss dispatch c1d16aa6 --step build"),
            "{text}"
        );
        for road in [
            "boss block c1d16aa6 --on '",
            "'<car>:merged' when its car has still to land",
            "boss job priority c1d16aa6 ",
        ] {
            assert!(text.contains(road), "an item with nothing to start: {text}");
            assert!(text.find(road) < text.find("--force-standard"), "{text}");
        }
        assert!(
            text.contains("boss dispatch 39d0b528 --step build --force-standard --why '"),
            "{text}"
        );
        assert!(
            text.contains("waits on 9f1d0c2a"),
            "what was not counted: {text}"
        );
        assert!(
            text.contains("it is not passed over: the gates of fix/x could not be read"),
            "the unread condition is named: {text}"
        );
        assert!(text.contains("Nothing was claimed"), "{text}");
    }

    /// THE DOOR END TO END, over a fake read: one urgent row, confirmed
    /// by its packet, no car, no run — holding; and an answer with no
    /// `for` block (a server older than the read) is unread, never clear.
    #[tokio::test]
    async fn the_door_reads_the_queue_then_confirms_each_candidate() {
        let answer = for_me(vec![row(
            URGENT,
            "urgent",
            "ready",
            Some("claude-b@algedonic.dev"),
        )]);
        let urgent = packet(URGENT, json!({}));
        let get = |path: String| {
            let (answer, urgent) = (answer.clone(), urgent.clone());
            async move {
                Ok(Some(match path.as_str() {
                    p if p.starts_with("/api/jobs/assignments?for=me") => answer,
                    p if p == format!("/api/jobs/{URGENT}") => urgent,
                    p if p.starts_with("/api/jobs?") => json!({ "data": [], "total": 0 }),
                    p if p == FEED_PATH => no_feed(),
                    other => panic!("unexpected read {other}"),
                }))
            }
        };
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent.len(), 1);
                assert_eq!(urgent[0].packet, URGENT);
                assert_eq!(urgent[0].slug, "build");
            }
            other => panic!("expected holding, got {other:?}"),
        }

        let old = |_path: String| async { Ok(Some(json!({ "data": [], "total": 0 }))) };
        assert!(matches!(judge(old, TARGET).await, Verdict::Unread(_)));
    }

    #[tokio::test]
    async fn the_door_counts_a_numeric_critical_and_orders_candidates_by_number() {
        let numbered_row = |id, priority| {
            let mut candidate = row(id, "urgent", "ready", Some(ME[1]));
            candidate["priority"] = json!(priority);
            candidate
        };
        let answer = for_me(vec![
            numbered_row(URGENT, 750),
            numbered_row(OTHER, 751),
            numbered_row("high-0123456789", 699),
        ]);
        let mut higher = packet(OTHER, json!({}));
        higher["priority"] = json!(751);
        let get = |path: String| {
            let (answer, higher) = (answer.clone(), higher.clone());
            async move {
                Ok(Some(match path.as_str() {
                    p if p.starts_with("/api/jobs/assignments?for=me") => answer,
                    p if p == format!("/api/jobs/{OTHER}") => higher,
                    p if p.starts_with("/api/jobs?") => json!({ "data": [], "total": 0 }),
                    p if p == FEED_PATH => no_feed(),
                    other => panic!("unexpected read {other}"),
                }))
            }
        };
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent[0].packet, OTHER);
                assert_eq!(urgent[0].priority, "751");
            }
            other => panic!("expected holding, got {other:?}"),
        }
    }

    /// A CARRYING CAR'S GATE IS SAID AS ITS VERDICT (801aa00a). The cars
    /// this door reads are slim, so a gate step has no metadata here: the
    /// verdict is the gate-run's, read for that car, and a read that fails
    /// is said in the same text and leaves the item not counted as before.
    #[tokio::test]
    async fn a_carrying_car_at_its_gate_says_its_newest_gate_runs_verdict() {
        let run = json!({ "id": "d9802187-4992-4f34-b6f1-0fde21b283fe", "kind": "gate-run",
            "status": "closed", "metadata": { "branch": "fix/red" },
            "steps": [{ "spec_slug": "record-verdict", "metadata": { "verdict": "failed" } }] });
        for (gates, said) in [
            (
                Ok(json!({ "data": [run], "total": 1 })),
                "GATE FAILED (car fix/red, gate-run d9802187)",
            ),
            (
                Err("502 the proxy"),
                "IN FLIGHT (car fix/red, gate UNREAD: 502 the proxy)",
            ),
        ] {
            let get = |path: String| {
                let gates = gates.clone();
                async move {
                    Ok(Some(match path.as_str() {
                        p if p.starts_with("/api/jobs/assignments?for=me") => {
                            for_me(vec![row(URGENT, "urgent", "ready", Some(ME[1]))])
                        }
                        p if p == format!("/api/jobs/{URGENT}") => packet(URGENT, json!({})),
                        p if p.starts_with("/api/jobs?kind=ship-a-change") => json!({ "data": [{
                            "id": CAR, "kind": "ship-a-change", "status": "open",
                            "metadata": { "branch": "fix/red", "backlog_item": URGENT },
                            "steps": [{ "spec_slug": "gate", "title": boss_jobs::car::GATE,
                                        "status": "ready", "slim": true }],
                        }], "total": 1 }),
                        p if p.starts_with("/api/jobs?kind=gate-run") => {
                            gates.map_err(anyhow::Error::msg)?
                        }
                        p if p.starts_with("/api/jobs?") => json!({ "data": [], "total": 0 }),
                        p if p == FEED_PATH => no_feed(),
                        other => panic!("unexpected read {other}"),
                    }))
                }
            };
            match judge(get, TARGET).await {
                Verdict::Clear { skipped } => {
                    assert!(skipped.join("\n").contains(said), "{skipped:?}");
                }
                other => panic!("expected clear, got {other:?}"),
            }
        }
    }

    // ---- review e22dd1c6 (CHANGES at 914c899f): F1-F4 ----------------

    const CAR: &str = "e7f3ed8c-0000-4000-8000-0000000000ca";
    const ITEM: &str = "90bff1f3-0000-4000-8000-000000000003";

    type Reads = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// A fake jobs API: each read is answered by the first route its path
    /// starts with, and logged; a path no route names is an ERROR, so a
    /// read the door was not meant to make shows as one.
    fn served(
        routes: Vec<(String, Result<Value, &'static str>)>,
    ) -> (
        impl Fn(String) -> std::future::Ready<anyhow::Result<Option<Value>>>,
        Reads,
    ) {
        let log: Reads = Default::default();
        let l = log.clone();
        let get = move |path: String| {
            l.lock().unwrap().push(path.clone());
            let hit = routes.iter().find(|(p, _)| path.starts_with(p.as_str()));
            std::future::ready(match hit {
                Some((_, Ok(v))) => Ok(Some(v.clone())),
                Some((_, Err(e))) => Err(anyhow::anyhow!("{e}")),
                None => Err(anyhow::anyhow!("unstubbed read {path}")),
            })
        };
        (get, log)
    }

    #[tokio::test]
    async fn an_urgent_assignment_beyond_one_thousand_rows_still_holds_dispatch() {
        let rows: Vec<Value> = (0..1000)
            .map(|n| {
                row(
                    &format!("standard-{n}"),
                    "standard",
                    "ready",
                    Some("agent-claude-b"),
                )
            })
            .collect();
        let mut cut = for_me(rows);
        cut["total"] = json!(1001);
        cut["truncated"] = json!(true);
        let mut first = cut.clone();
        first["offset"] = json!(0);
        first["has_more"] = json!(true);
        first["snapshot"] = json!("a".repeat(64));
        let mut last = for_me(vec![row(URGENT, "urgent", "ready", Some("agent-claude-b"))]);
        last["total"] = json!(1001);
        last["offset"] = json!(1000);
        last["has_more"] = json!(false);
        last["snapshot"] = first["snapshot"].clone();
        let path = crate::top_board::own_path();
        let (get, log) = served(vec![
            (format!("{path}&offset=1000"), Ok(last)),
            (format!("{path}&offset=0"), Ok(first)),
            (path, Ok(cut)),
            (at(URGENT), Ok(packet(URGENT, json!({})))),
            ("/api/jobs?".into(), empty()),
        ]);
        assert!(matches!(judge(get, TARGET).await, Verdict::Holding { .. }));
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|p| p.ends_with("offset=1000"))
        );
    }

    fn at(id: &str) -> String {
        format!("/api/jobs/{id}")
    }

    // ---- the exits (backlog 3eb1d84d) --------------------------------

    const GATE: &str = "f7ddb3e3-df16-4cba-9e3f-9c97b3f78529";
    const RED_RUN: &str = "03dbe8bd-5d10-4199-9ea1-8d7149cd8127";
    const RED_BRANCH: &str = "fix/route-agent-operated-role-steps";

    /// One version as `GET /api/dispatcher/rules/{name}/versions` serves
    /// it, its args as it serves them: DSL source.
    fn version(n: u32, status: &str, steps: Value) -> Value {
        json!({ "name": urgent_pin::RULE, "version": n, "status": status, "do": steps,
                "schedule": { "cadence": "hourly", "anchor_date": "2026-11-30" },
                "created_at": "2026-11-30T18:00:00Z" })
    }

    fn exits_row(yields: &str) -> Value {
        let step = json!([{ "handler": urgent_pin::HANDLER,
                            "args": { "yields": format!("\"{yields}\"") } }]);
        json!([version(2, "active", step), version(1, "retired", json!([]))])
    }

    /// 8132a435's build as it stood on 2026-11-30: ready, nominated, and
    /// returned for red gate f7ddb3e3.
    fn red_mark() -> Value {
        json!({ "returned_for_red": {
            "from_run": RED_RUN,
            "gate_run": { "id": GATE, "branch": RED_BRANCH, "outcome": "failed" } } })
    }

    fn red_gate() -> Value {
        json!({ "id": GATE, "kind": "gate-run", "status": "closed",
                "metadata": { "branch": RED_BRANCH, "outcome": "failed", "agent_run": RED_RUN } })
    }

    fn red_run() -> Value {
        json!({ "id": RED_RUN, "kind": "agent-run", "status": "closed",
                "metadata": { "packet": URGENT, "step": "build" } })
    }

    fn person_wait() -> Value {
        json!({ "waiting_on": { "on": "person", "id": "emp-david",
                                "since": "2026-11-30T03:14:39Z", "why": "his browser sign-in" } })
    }

    type Routes = Vec<(String, Result<Value, &'static str>)>;

    /// Every read the door makes of an urgent step carrying `mark`, all
    /// answered; `over` replaces a route by its prefix.
    fn marked(mark: Value, over: Routes) -> Routes {
        let mut job = packet(URGENT, json!({}));
        for (k, v) in mark.as_object().unwrap() {
            job["steps"][1]["metadata"][k] = v.clone();
        }
        let gates = json!({ "data": [red_gate()], "total": 1 });
        let mut routes = over;
        routes.extend([
            (
                "/api/jobs/assignments?".to_string(),
                Ok(for_me(vec![row(
                    URGENT,
                    "urgent",
                    "ready",
                    Some("agent-claude-b"),
                )])),
            ),
            (at(URGENT), Ok(job)),
            (at(GATE), Ok(red_gate())),
            (at(RED_RUN), Ok(red_run())),
            ("/api/jobs?kind=gate-run".into(), Ok(gates)),
            ("/api/jobs?".into(), empty()),
            (
                format!("/api/dispatcher/rules/{}/versions", urgent_pin::RULE),
                Ok(exits_row("red-gate,human-only")),
            ),
            (
                "/api/people/emp-david/exists".into(),
                Ok(json!({ "exists": true })),
            ),
            (FEED_PATH.into(), Ok(no_feed())),
        ]);
        routes
    }

    async fn yielded(mark: Value, over: Routes) -> String {
        let (get, _) = served(marked(mark, over));
        match judge(get, TARGET).await {
            Verdict::Clear { skipped } => skipped.join("\n"),
            other => panic!("expected the door to yield, got {other:?}"),
        }
    }

    async fn held(mark: Value, over: Routes) -> String {
        let (get, _) = served(marked(mark, over));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => urgent[0].holds.clone().unwrap_or_default(),
            other => panic!("expected the door to hold, got {other:?}"),
        }
    }

    /// THE DEFECT. An urgent build whose gate is red and nobody is
    /// repairing held every other build on host:w-1 for seven hours. The
    /// door yields past it, naming the item, the gate, the exit and the
    /// version of the row that opened it.
    #[tokio::test]
    async fn the_door_yields_past_a_standing_red_and_names_it() {
        let said = yielded(red_mark(), vec![]).await;
        for part in [
            "c1d16aa6 build",
            "f7ddb3e3",
            RED_BRANCH,
            "exit red-gate",
            "v2",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }

    /// A measurement taken since repairs nothing (review a364d8bb F1), so
    /// the red still stands behind it.
    #[tokio::test]
    async fn a_measurement_since_the_red_is_not_its_repair() {
        let mut measured = red_gate();
        measured["id"] = json!("99999999-df16-4cba-9e3f-9c97b3f78529");
        measured["metadata"] = crate::gate::measurement::accepted(RED_BRANCH, &"a".repeat(40));
        let rows = json!({ "data": [measured, red_gate()], "total": 2 });
        let said = yielded(
            red_mark(),
            vec![("/api/jobs?kind=gate-run".into(), Ok(rows))],
        )
        .await;
        assert!(said.contains("exit red-gate"), "{said}");
    }

    /// 702eb491: what was left was David's. A step the protocol declares
    /// human_only, and a step whose declared wait names an employee, are
    /// no agent's to start.
    #[tokio::test]
    async fn the_door_yields_past_a_step_only_a_person_can_move() {
        let said = yielded(json!({ "human_only": "true" }), vec![]).await;
        assert!(said.contains("exit human-only"), "{said}");
        let said = yielded(person_wait(), vec![]).await;
        assert!(
            said.contains("waits on emp-david") && said.contains("his browser sign-in"),
            "{said}"
        );
    }

    /// The exits are the row's: shut one, and the step it was for holds.
    #[tokio::test]
    async fn a_row_that_does_not_open_an_exit_shuts_it() {
        let row =
            |yields: &str| -> Routes { vec![("/api/dispatcher/".into(), Ok(exits_row(yields)))] };
        assert!(
            held(red_mark(), row("human-only"))
                .await
                .contains("a red gate is not an exit")
        );
        assert!(
            held(person_wait(), row("red-gate"))
                .await
                .contains("a person's move is not an exit")
        );
        assert!(
            held(json!({ "human_only": true }), row(""))
                .await
                .contains("a person's move is not an exit")
        );
    }

    /// FAIL CLOSED, AND NAMED. The row, the gate, the branch's gates or
    /// the person that cannot be read, or reads otherwise, leaves the item
    /// holding, and the refusal says which.
    #[tokio::test]
    async fn an_unread_condition_holds_and_says_which_read_failed() {
        let two = json!([
            version(1, "active", json!([])),
            version(2, "active", json!([])),
        ]);
        for (answer, said) in [
            (Err("503"), "could not be read"),
            (Ok(json!([])), "no active version"),
            (Ok(two), "2 active versions"),
            (Ok(exits_row("red-gate,redgate")), "`redgate`"),
            (Ok(json!([version(1, "active", json!([]))])), "0 time(s)"),
        ] {
            let why = held(red_mark(), vec![("/api/dispatcher/".into(), answer)]).await;
            assert!(why.contains(said), "{said}: {why}");
        }

        let gate = |edit: &dyn Fn(&mut Value)| -> Routes {
            let mut g = red_gate();
            edit(&mut g);
            vec![(at(GATE), Ok(g))]
        };
        let newest = |rows: Vec<Value>| -> Routes {
            let total = rows.len();
            vec![(
                "/api/jobs?kind=gate-run".into(),
                Ok(json!({ "data": rows, "total": total })),
            )]
        };
        let mut regated = red_gate();
        regated["id"] = json!("99999999-df16-4cba-9e3f-9c97b3f78529");
        let mut other = red_gate();
        other["metadata"]["branch"] = json!("fix/another");
        for (over, said) in [
            (vec![(at(GATE), Err("502"))], "502"),
            (gate(&|g| g["status"] = json!("open")), "not closed failed"),
            (
                gate(&|g| g["metadata"]["outcome"] = json!("lost")),
                "not closed failed",
            ),
            (
                gate(&|g| g["metadata"]["agent_run"] = json!("else")),
                "is not run",
            ),
            (gate(&|g| g["kind"] = json!("ship-a-change")), "is not run"),
            (newest(vec![regated]), "is newer than the red"),
            (newest(vec![other]), "could not be read"),
            (newest(vec![]), "could not be read"),
            (vec![("/api/jobs?kind=gate-run".into(), Err("504"))], "504"),
        ] {
            let why = held(red_mark(), over).await;
            assert!(why.contains(said), "{said}: {why}");
        }
        for (at_field, value) in [
            ("/metadata/packet", json!(OTHER)),
            ("/metadata/step", json!("triage")),
            ("/status", json!("open")),
            ("/kind", json!("work-session")),
        ] {
            let mut run = red_run();
            *run.pointer_mut(at_field).unwrap() = value;
            let why = held(red_mark(), vec![(at(RED_RUN), Ok(run))]).await;
            assert!(
                why.contains("is not a closed run of this step"),
                "{at_field}: {why}"
            );
        }
        let bare = json!({ "returned_for_red": { "gate_run": { "id": "f7ddb3e3" } } });
        assert!(held(bare, vec![]).await.contains("names no gate-run"));

        let exists = |answer| -> Routes { vec![("/api/people/".into(), answer)] };
        for (over, said) in [
            (exists(Err("500")), "500"),
            (exists(Ok(json!({ "exists": false }))), "does not hold"),
            (exists(Ok(json!({}))), "did not say"),
        ] {
            let why = held(person_wait(), over).await;
            assert!(why.contains(said), "{said}: {why}");
        }
        for (key, value, said) in [
            ("on", json!("packet"), "boss block"),
            ("id", json!("agent-claude-b"), "not a person's id"),
            ("id", json!("emp-david/exists?x"), "not a person's id"),
            ("since", json!("2999-01-01T00:00:00Z"), "ahead of now"),
            ("why", json!(" "), "does not parse"),
        ] {
            let mut wait = person_wait();
            wait["waiting_on"][key] = value;
            let why = held(wait, vec![]).await;
            assert!(why.contains(said), "{said}: {why}");
        }
    }

    /// One condition unread and the other standing: it yields on the one
    /// that was read. An unmarked step reads no row at all.
    #[tokio::test]
    async fn a_readable_exit_yields_and_an_unmarked_step_reads_no_row() {
        let mut both = red_mark();
        both["waiting_on"] = person_wait()["waiting_on"].clone();
        let dark: Routes = vec![("/api/people/".into(), Err("500"))];
        assert!(yielded(both, dark).await.contains("exit red-gate"));

        let (get, log) = served(marked(json!({}), vec![]));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => assert_eq!(urgent[0].holds, None),
            other => panic!("a startable urgent step holds: {other:?}"),
        }
        let log = log.lock().unwrap();
        assert!(
            !log.iter().any(|p| service_of(p).is_some()),
            "no exit read for an unmarked step: {log:?}"
        );
    }

    /// An open run on the red item is its repair in hand: that is what
    /// the skip says, and the exits are not asked.
    #[tokio::test]
    async fn a_red_under_repair_is_skipped_for_its_run() {
        let runs = json!({ "total": 1, "data": [{ "id": "5a25868e", "kind": "agent-run",
            "status": "open", "metadata": { "packet": URGENT, "step": "build" } }] });
        let said = yielded(
            red_mark(),
            vec![("/api/jobs?kind=agent-run".into(), Ok(runs))],
        )
        .await;
        assert!(said.contains("open run 5a25868e names it"), "{said}");
    }

    /// The run's record of what was passed is bounded, and the count whole.
    #[test]
    fn what_was_passed_is_recorded_bounded() {
        assert_eq!(passed(&[]), None);
        let many: Vec<String> = (0..40)
            .map(|n| format!("{n} {}", "x".repeat(900)))
            .collect();
        let record = passed(&many).expect("recorded");
        assert_eq!(record["count"], 40);
        assert_eq!(record["passed"].as_array().unwrap().len(), PASSED_LISTED);
        assert!(record.to_string().len() < 4096, "bounded");
    }

    /// The door's two reads that are not the jobs API's.
    #[test]
    fn each_read_goes_to_the_service_that_holds_it() {
        assert_eq!(
            service_of("/api/dispatcher/rules/x/versions"),
            Some("dispatcher")
        );
        assert_eq!(service_of("/api/people/emp-david/exists"), Some("people"));
        assert_eq!(service_of("/api/jobs/assignments?for=me"), None);
    }

    fn empty() -> Result<Value, &'static str> {
        Ok(json!({ "data": [], "total": 0 }))
    }

    /// The rank an item gives its gate and car (backlog 95c4b516): its
    /// own, or the one it is lent; nothing above standard once it closed
    /// or was put off; its own alone when the loans were not read.
    #[test]
    fn an_answered_item_ranks_as_it_is_worked() {
        let item = |status: &str, priority: u16, md: Value| {
            json!({"id": "item-1", "kind": "backlog-item", "status": status,
                   "priority": priority, "metadata": md})
        };
        let later = json!({"waiting_until": {"until": "2027-01-04T00:00Z",
            "why": "its readings are taken then", "decided_by": "agent-claude",
            "by": "agent-claude", "at": "2026-12-30T00:00:00Z"}});
        let lent: LentRanks =
            serde_json::from_value(json!({"item-1": {"priority": 800, "lent_by": "x"}})).unwrap();
        let none = LentRanks::default();
        for (item, loans, rank) in [
            (item("open", 200, json!({})), Some(&lent), 800),
            (item("open", 200, json!({})), Some(&none), 200),
            (item("open", 800, json!({})), Some(&none), 800),
            (item("closed", 800, json!({})), Some(&none), 200),
            (item("open", 500, later.clone()), Some(&none), 200),
            (item("open", 100, later.clone()), Some(&none), 100),
            (item("open", 200, json!({})), None, 200),
            (item("closed", 800, json!({})), None, 800),
        ] {
            assert_eq!(answered_rank(&item, loans).number(), rank, "{item}");
        }
    }

    /// A car of `item` (named under `key`) at its review step, READY and
    /// nominated to the caller, HELD or not — filed `standard`, as every
    /// car is (boss-jobs car.rs).
    fn car(key: &str, item: &str, held: bool) -> Value {
        let mut md = json!({ "agent_profile": "reviewer", "agent_model": "opus-5-5",
                             "agent_budget_usd": 3.0, "agent_effort": "medium" });
        if held {
            md["hold"] = json!("trust-boundary car: waits for its review");
        }
        json!({
            "id": CAR, "kind": "ship-a-change", "title": "The urgent thing's car",
            "status": "open", "priority": "standard", "opened_on": "2026-10-20",
            "metadata": { key: item, "branch": "fix/the-urgent-thing" },
            "steps": [{ "id": "car-review", "spec_slug": "review", "status": "ready",
                        "assignee_id": "agent-claude-b", "metadata": md }],
        })
    }

    fn car_row() -> Value {
        json!({
            "job_id": CAR, "job_title": "The urgent thing's car", "workflow": "ship-a-change",
            "priority": "standard", "opened_on": "2026-10-20",
            "step": { "id": "car-review", "spec_slug": "review", "status": "ready",
                      "assignee_id": "agent-claude-b", "metadata": {} },
        })
    }

    fn item(priority: &str) -> Value {
        let mut p = packet(ITEM, json!({}));
        p["priority"] = json!(priority);
        p
    }

    /// WORK URGENT WORK NEEDS COUNTS AS URGENT (backlog 95c4b516): a
    /// standard packet on the caller, lent urgent by what waits on it,
    /// holds a standard dispatch back as an urgent one does. Unlent it
    /// does not.
    #[tokio::test]
    async fn a_standard_packet_urgent_work_needs_holds_a_standard_dispatch() {
        let answer = json!({"lent": {URGENT: {"priority": 800, "lent_by": OTHER}}});
        let (get, _) = served(vec![(LENT_RANKS_PATH.into(), Ok(answer))]);
        let lent = lent_ranks(&get).await.unwrap();
        for (lent, holds) in [(lent, true), (LentRanks::default(), false)] {
            let mut standard = packet(URGENT, json!({}));
            standard["priority"] = json!("standard");
            let (get, _) = served(vec![
                (
                    "/api/jobs/assignments?for=me".into(),
                    Ok(for_me(vec![row(
                        URGENT,
                        "standard",
                        "ready",
                        Some("agent-claude-b"),
                    )])),
                ),
                (at(URGENT), Ok(standard)),
                ("/api/jobs?".into(), empty()),
            ]);
            let forge = |_: &str| Ok("1".repeat(40));
            match judge_for_dispatch(get, forge, TARGET, false, false, Some(&lent)).await {
                Verdict::Holding { urgent, .. } => {
                    assert!(holds);
                    assert_eq!(urgent[0].packet, URGENT);
                    assert_eq!(urgent[0].priority, "urgent");
                }
                Verdict::Clear { .. } => assert!(!holds),
                other => panic!("lent {holds}: {other:?}"),
            }
        }
    }

    /// A LOAN THAT ENDED ENDS HERE TOO (review b56ab949 F1). An item that
    /// is put off or closed lends its car nothing, and the pull ranks that
    /// car at its own priority; the named door kept the item's. Judged on
    /// the loans the real graph gives, for the target and for a candidate.
    #[tokio::test]
    async fn a_put_off_or_closed_item_lends_its_car_no_rank_by_name() {
        let graph = |priority: Priority, status: &str, metadata: Value| {
            let built = |id: &str, kind: &str, priority: Priority, metadata: Value| {
                let mut job = boss_core::job::Job::new(
                    kind,
                    boss_core::job::Subject::new("custom", "x"),
                    "t",
                    "emp-1",
                    priority,
                    chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
                );
                job.id = serde_json::from_value(json!(id)).unwrap();
                job.status = boss_core::job::JobStatus::Open;
                job.metadata = metadata;
                job
            };
            let mut item = built(ITEM, "backlog-item", priority, metadata);
            item.status = serde_json::from_value(json!(status)).unwrap();
            let delivers = json!({"backlog_item": ITEM});
            let kind = boss_jobs::regions::CAR_KIND;
            let car = built(CAR, kind, Priority::Standard, delivers);
            LentRanks::over([&item, &car])
        };
        let put_off = json!({"waiting_until": {
            "until": "January", "why": "w", "decided_by": "emp-1",
            "by": "emp-1", "at": "2026-12-01T00:00:00Z",
        }});
        let high = Priority::try_from(500).unwrap();
        let (urgent, standard) = (Priority::Urgent, Priority::Standard);
        for (what, of_item, lent, rank) in [
            (
                "open",
                urgent,
                Some(graph(urgent, "open", json!({}))),
                urgent,
            ),
            (
                "open and high",
                high,
                Some(graph(high, "open", json!({}))),
                high,
            ),
            (
                "put off",
                high,
                Some(graph(high, "open", put_off)),
                standard,
            ),
            (
                "closed",
                urgent,
                Some(graph(urgent, "closed", json!({}))),
                standard,
            ),
            // Loans nobody could read: the item's rank, as before them.
            ("unread", urgent, None, urgent),
        ] {
            let mut answers = item("standard");
            answers["priority"] = json!(of_item);
            let served_car = || car("backlog_item", ITEM, true);
            let loans = lent.as_ref().map(|lent| json!({"lent": lent}));
            let (get, _) = served(vec![
                (LENT_RANKS_PATH.into(), loans.ok_or("404")),
                (at(ITEM), Ok(answers.clone())),
            ]);
            let (read, target) = rank_with_loans(&get, &served_car()).await;
            assert_eq!(target, Ok(rank), "the target, item {what}");
            assert_eq!(read.is_some(), lent.is_some(), "the loans, item {what}");

            let (get, _) = served(vec![
                (
                    "/api/jobs/assignments?for=me".into(),
                    Ok(for_me(vec![car_row()])),
                ),
                (at(CAR), Ok(served_car())),
                (at(ITEM), Ok(answers)),
                ("/api/jobs?kind=agent-run".into(), empty()),
            ]);
            let forge = |_: &str| Ok("1".repeat(40));
            let said = judge_for_dispatch(get, forge, TARGET, false, false, lent.as_ref()).await;
            assert_eq!(
                matches!(said, Verdict::Holding { .. }),
                guarded(rank).unwrap(),
                "the candidate, item {what}: {said:?}"
            );
        }
    }

    /// An answer this door cannot read is an error its caller reports,
    /// never an empty list read as "nothing is lent".
    #[tokio::test]
    async fn an_unreadable_loan_answer_is_said() {
        for answer in [Ok(json!({})), Ok(json!({"lent": []})), Err("404")] {
            let (get, _) = served(vec![(LENT_RANKS_PATH.into(), answer)]);
            assert!(lent_ranks(&get).await.is_err());
        }
    }

    /// F1. A CAR IS AS URGENT AS ITS ITEM. Every car is filed standard,
    /// so the review a trust-boundary hold on an urgent item waits for
    /// read as standard work and was refused. The rank is the better of
    /// the car's own and its item's, read once, for cars only; any other
    /// packet is ranked on itself with no read at all.
    #[tokio::test]
    async fn a_car_ranks_as_the_better_of_itself_and_its_item() {
        for key in ["backlog_item", "partial_item"] {
            let (get, reads) = served(vec![(at(ITEM), Ok(item("urgent")))]);
            assert_eq!(
                effective_priority(&get, &car(key, ITEM, true)).await,
                Ok(Priority::Urgent),
                "{key}"
            );
            assert_eq!(*reads.lock().unwrap(), vec![at(ITEM)], "one read: {key}");
        }
        let (get, _) = served(vec![(at(ITEM), Ok(item("standard")))]);
        assert_eq!(
            effective_priority(&get, &car("backlog_item", ITEM, true)).await,
            Ok(Priority::Standard)
        );

        let (get, reads) = served(vec![]);
        assert_eq!(
            effective_priority(&get, &packet(URGENT, json!({}))).await,
            Ok(Priority::Urgent)
        );
        assert!(reads.lock().unwrap().is_empty(), "a non-car costs no read");

        // An item that cannot be read is no rank at all — never standard.
        let (get, _) = served(vec![(at(ITEM), Err("502 the proxy"))]);
        let why = effective_priority(&get, &car("backlog_item", ITEM, true))
            .await
            .expect_err("unread");
        assert!(why.contains("502 the proxy"), "{why}");
    }

    #[tokio::test]
    async fn a_car_inherits_a_numeric_critical_priority_from_its_item() {
        let mut numeric_item = item("standard");
        numeric_item["priority"] = json!(750);
        let (get, _) = served(vec![(at(ITEM), Ok(numeric_item))]);
        let priority = effective_priority(&get, &car("partial_item", ITEM, true))
            .await
            .unwrap();
        assert_eq!(priority.number(), 750);
        assert!(guarded(priority).unwrap());
        assert!(!guarded(Priority::try_from(699).unwrap()).unwrap());
    }

    /// F1, the other half: a held review on an urgent item's car is
    /// urgent work the caller could start, so it is a candidate — named
    /// at its item's priority; an unheld one (whose review is owed after
    /// it lands, and which dispatch refuses) is not counted, and a car of
    /// a standard item is not urgent work at all.
    #[tokio::test]
    async fn a_held_review_on_an_urgent_items_car_is_urgent_work() {
        let routes = |car: Value, item: Value| {
            vec![
                (
                    "/api/jobs/assignments?for=me".to_string(),
                    Ok(for_me(vec![car_row()])),
                ),
                (at(CAR), Ok(car)),
                (at(ITEM), Ok(item)),
                ("/api/jobs?kind=agent-run".to_string(), empty()),
            ]
        };
        let (get, reads) = served(routes(car("backlog_item", ITEM, true), item("urgent")));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent[0].packet, CAR);
                assert_eq!(urgent[0].slug, "review");
                assert_eq!(urgent[0].priority, "urgent", "its item's priority");
            }
            other => panic!("expected holding, got {other:?}"),
        }
        assert!(
            !reads
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains("kind=ship-a-change")),
            "no car names a car: the cars read is not made for one"
        );

        let (get, _) = served(routes(car("backlog_item", ITEM, false), item("urgent")));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "unheld"
        );
        let (get, _) = served(routes(car("backlog_item", ITEM, true), item("standard")));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "standard item"
        );
    }

    /// B1 (review fc24ec5f): the builder cannot review its own car,
    /// including when the nomination uses another alias of the actor.
    #[tokio::test]
    async fn your_own_cars_review_is_not_urgent_work_you_can_start() {
        for builder in ME {
            let mut own = car("backlog_item", ITEM, true);
            own["metadata"]["agent_run"] = json!("builder-run");
            let (get, _) = served(vec![
                (
                    "/api/jobs/assignments?for=me".into(),
                    Ok(for_me(vec![car_row()])),
                ),
                (at(CAR), Ok(own)),
                (at(ITEM), Ok(item("urgent"))),
                (
                    at("builder-run"),
                    Ok(json!({"kind":"agent-run", "metadata":{"agent":builder}})),
                ),
                ("/api/jobs?kind=agent-run".into(), empty()),
            ]);
            assert!(
                matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
                "{builder}"
            );
        }
    }

    #[tokio::test]
    async fn another_builders_car_counts_and_an_unread_builder_is_said() {
        for builder in [
            Ok(json!({"kind":"agent-run", "metadata":{"agent":"someone-else"}})),
            Err("502 builder unavailable"),
        ] {
            let mut held = car("backlog_item", ITEM, true);
            held["metadata"]["agent_run"] = json!("builder-run");
            let (get, _) = served(vec![
                (
                    "/api/jobs/assignments?for=me".into(),
                    Ok(for_me(vec![car_row()])),
                ),
                (at(CAR), Ok(held)),
                (at(ITEM), Ok(item("urgent"))),
                (at("builder-run"), builder.clone()),
                ("/api/jobs?kind=agent-run".into(), empty()),
            ]);
            match (builder, judge(get, TARGET).await) {
                (Ok(_), Verdict::Holding { .. }) => {}
                (Err(_), Verdict::Unread(why)) => {
                    assert!(why.contains("502 builder unavailable"), "{why}")
                }
                (_, got) => panic!("unexpected builder verdict: {got:?}"),
            }
        }
    }

    // ---- backlog 402288c2: only STARTABLE urgent work counts -----------

    const REVIEWER: &str = "5a25868e-3bba-4b06-8136-e10f7ec252fa";
    const HELD_AT: &str = "80e0a67fda719878f6222fbcffca37048d3e1d20";
    const WAITED_ON: &str = "7bfa8db1-46d2-45f2-a3d1-dddc5bcf7a54";

    /// THE 2026-11-25 FIXTURE: car b13b8de9 as the jobs API answered it at
    /// 00:30Z on 11-26 — held for review at 80e0a67f, its release reserved
    /// to agent-codex, run 5a25868e having recorded RELEASE at exactly that
    /// head. One fact differs: there the reviewer's idle claim had been
    /// freed, and a freed RELEASE is no longer decided (backlog 1f3f000d,
    /// [`freed`]), so here the step still names its run. `reviewed_sha`
    /// varies so a control can move the head.
    fn reviewed_car(reviewed_sha: &str) -> (Value, Value) {
        let mut held = car("partial_item", ITEM, true);
        let md = &mut held["steps"][0]["metadata"];
        md["hold_sha"] = json!(HELD_AT);
        md["releaser"] = json!("agent-codex");
        md["agent_run"] = json!(REVIEWER);
        let run = json!({
            "id": REVIEWER, "kind": "agent-run", "status": "closed",
            "metadata": { "packet": CAR, "step": "review", "agent": "codex@algedonic.dev",
                          "review": { "car": CAR, "verdict": "release",
                                      "reviewed_sha": reviewed_sha } },
        });
        (held, run)
    }

    /// `held` after `boss step release` on its review: the patch the verb
    /// itself sends, so the step names its run only as `released.from_run`.
    fn freed(mut held: Value) -> Value {
        let patch = crate::steps::release_patch(&held["steps"][0], "freed", None, "t1");
        for (k, v) in patch.as_object().unwrap() {
            held["steps"][0]["metadata"][k] = v.clone();
        }
        held
    }

    fn reviewed_routes(
        held: Value,
        reviewer: Result<Value, &'static str>,
        item: Value,
    ) -> Vec<(String, Result<Value, &'static str>)> {
        vec![
            (
                "/api/jobs/assignments?for=me".into(),
                Ok(for_me(vec![car_row()])),
            ),
            (at(CAR), Ok(held)),
            (at(ITEM), Ok(item)),
            (at(REVIEWER), reviewer),
            ("/api/jobs?kind=agent-run".into(), empty()),
        ]
    }

    /// A REVIEW ALREADY DECIDED AT ITS HELD HEAD IS NOT STARTABLE. On
    /// 2026-11-25 urgent-first refused Codex's landed-review on b44296f4
    /// in favour of b13b8de9's review, which `boss dispatch` itself refuses
    /// as decided (80d1c8f5): the refusal named a command the next door
    /// refuses. A moved head is a fresh review and counts; a reviewer that
    /// cannot be read is unread, never "not decided".
    #[tokio::test]
    async fn a_review_already_decided_at_its_held_head_is_not_startable() {
        let (held, run) = reviewed_car(HELD_AT);
        let why = review_decided(&held, "review", &run).expect("decided");
        for says in [
            "5a25868e",
            "release",
            "80e0a67fda71",
            "agent-codex",
            "80d1c8f5",
        ] {
            assert!(why.contains(says), "{says}: {why}");
        }
        let (get, _) = served(reviewed_routes(held, Ok(run), item("urgent")));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "decided"
        );

        let (held, run) = reviewed_car("0000000000000000000000000000000000000000");
        assert_eq!(review_decided(&held, "review", &run), None);
        let (get, _) = served(reviewed_routes(held, Ok(run), item("urgent")));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Holding { .. }),
            "a moved head is owed a review"
        );

        let (held, _) = reviewed_car(HELD_AT);
        let (get, _) = served(reviewed_routes(held, Err("502 reviewer"), item("urgent")));
        match judge(get, TARGET).await {
            Verdict::Unread(why) => assert!(why.contains("502 reviewer"), "{why}"),
            other => panic!("expected unread, got {other:?}"),
        }
    }

    /// A FREED RELEASE IS OWED A FRESH REVIEW HERE AS AT THE DISPATCH DOOR
    /// (backlog 1f3f000d): `boss dispatch` admits it, so this door counts
    /// it. A freed CHANGES stays decided (091ed832): a repair is owed, and
    /// dispatch refuses the review.
    #[tokio::test]
    async fn a_freed_release_is_startable_and_a_freed_changes_is_not() {
        let (held, run) = reviewed_car(HELD_AT);
        let held = freed(held);
        assert_eq!(review_decided(&held, "review", &run), None);
        let (get, _) = served(reviewed_routes(
            held.clone(),
            Ok(run.clone()),
            item("urgent"),
        ));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Holding { .. }),
            "a freed RELEASE is owed a review"
        );

        let mut changes = run;
        changes["metadata"]["review"]["verdict"] = json!("changes");
        let why = review_decided(&held, "review", &changes).expect("decided");
        assert!(why.contains("a repair"), "{why}");
        let (get, _) = served(reviewed_routes(held, Ok(changes), item("urgent")));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "a freed CHANGES is owed a repair"
        );
    }

    /// A CAR WHOSE ITEM WAITS IS NOT STARTABLE. David 2026-11-25: a
    /// sequencing wait is a block on the ITEM (design 3f6b579f), and the
    /// door honoured `waiting_on` only on the packet it dispatches — so a
    /// wait recorded where the rule says left the item's held car counted.
    /// A cleared wait (the dispatcher's "") counts again.
    #[tokio::test]
    async fn a_car_whose_item_waits_on_another_packet_is_not_startable() {
        let mut waiting = item("urgent");
        waiting["metadata"]["waiting_on"] = json!(WAITED_ON);
        let held = car("backlog_item", ITEM, true);
        let why = item_waits(&held, &waiting).expect("waits");
        assert!(why.contains("90bff1f3"), "{why}");
        assert!(why.contains("waits on 7bfa8db1"), "{why}");
        let (get, _) = served(reviewed_routes(held.clone(), Err("unread"), waiting));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "item waits"
        );

        let mut cleared = item("urgent");
        cleared["metadata"]["waiting_on"] = json!("");
        let (get, _) = served(reviewed_routes(held, Err("unread"), cleared));
        assert!(matches!(judge(get, TARGET).await, Verdict::Holding { .. }));
    }

    /// B1 (review 94c4bb83): A KNOWN ITEM WAIT IS JUDGED BEFORE THE
    /// REVIEWER IS READ. The 2026-11-25 car had BOTH a reviewer of record
    /// (5a25868e) and an item waiting on 7bfa8db1. The reviewer read came
    /// first, so a 502 there made the only urgent candidate unread and
    /// dispatch refused the standard work — over a car the record already
    /// said nobody could start. The wait needs no reviewer to be read.
    #[tokio::test]
    async fn a_waiting_item_is_not_startable_even_when_its_reviewer_is_unread() {
        let mut waiting = item("urgent");
        waiting["metadata"]["waiting_on"] = json!(WAITED_ON);
        let (held, _) = reviewed_car(HELD_AT);
        let (get, reads) = served(reviewed_routes(held, Err("502 reviewer"), waiting));
        assert!(
            matches!(judge(get, TARGET).await, Verdict::Clear { .. }),
            "item waits"
        );
        assert!(
            !reads.lock().unwrap().iter().any(|p| p.contains(REVIEWER)),
            "the reviewer is not read once the item's wait has decided"
        );
    }

    /// B1b (review 8e653d5c): WHAT THE CAR ITSELF SAYS IS JUDGED BEFORE
    /// THE ITEM OR THE REVIEWER IS READ. The reads 402288c2 added ran
    /// ahead of `excluded`, so a 502 on the reviewer made Unread of a car
    /// the record already excluded from its own packet — its own
    /// `waiting_on` (the hand workaround written on 2026-11-25), an unheld
    /// review, a closed packet — and dispatch refused standard work as
    /// "could not judge". origin/main reads no reviewer, so each was
    /// NotCounted there. The control is the same three cars with the
    /// reviewer READABLE: each is skipped for the reason the car gives.
    #[tokio::test]
    async fn what_the_car_itself_excludes_needs_no_reviewer_read() {
        let (mut waits, _) = reviewed_car(HELD_AT);
        waits["metadata"]["waiting_on"] = json!(WAITED_ON);
        let mut unheld = car("partial_item", ITEM, false);
        unheld["steps"][0]["metadata"]["released"] =
            json!({ "from": "agent-codex", "from_run": REVIEWER });
        let (mut closed, _) = reviewed_car(HELD_AT);
        closed["status"] = json!("closed");
        let cases = [
            ("the car's own waiting_on", waits, "waits on 7bfa8db1"),
            ("an unheld car", unheld, "its car carries no hold"),
            ("a closed car", closed, "its packet is closed"),
        ];
        let (_, moved) = reviewed_car("0000000000000000000000000000000000000000");
        for (case, held, says) in cases {
            for reviewer in [Err("502 reviewer"), Ok(moved.clone())] {
                let failed = reviewer.is_err();
                let (get, reads) = served(reviewed_routes(held.clone(), reviewer, item("urgent")));
                let verdict = judge(get, TARGET).await;
                let Verdict::Clear { skipped } = &verdict else {
                    panic!("{case} (reviewer failed: {failed}): expected clear, got {verdict:?}")
                };
                assert!(
                    skipped.iter().any(|s| s.contains(says)),
                    "{case}: {says} in {skipped:?}"
                );
                assert!(
                    !reads.lock().unwrap().iter().any(|p| p.contains(REVIEWER)),
                    "{case}: the reviewer is not read once the car excludes itself"
                );
            }
        }
    }

    /// N1 (review 94c4bb83): A CLEAR DOOR STILL SAYS WHAT IT SKIPPED. The
    /// reported case had ONE urgent candidate, the decided review, and the
    /// operator asking for standard work. Every candidate excluded made a
    /// data-free Clear and dispatch printed nothing, so the run, head,
    /// verdict and action owed that the skip reason names never reached
    /// the operator. Clear now carries the skips and `admitted` renders
    /// them; a queue with nothing skipped stays silent.
    #[tokio::test]
    async fn a_clear_door_says_the_decided_review_it_skipped() {
        let (held, run) = reviewed_car(HELD_AT);
        let (get, _) = served(reviewed_routes(held, Ok(run), item("urgent")));
        let verdict = judge(get, TARGET).await;
        let Verdict::Clear { skipped } = &verdict else {
            panic!("expected clear, got {verdict:?}")
        };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        let line = admitted(skipped).expect("a skip is said");
        for says in [
            "e7f3ed8c review",
            "5a25868e",
            "80e0a67fda71",
            "release",
            "the release, reserved for agent-codex",
        ] {
            assert!(line.contains(says), "{says}: {line}");
        }
        assert_eq!(admitted(&[]), None, "nothing skipped, nothing said");
    }

    /// F2. A Workflow row that cannot be read is not a row that declares
    /// no agent block: the candidate is unread, and with nothing else
    /// confirmed the door says so rather than clearing in silence.
    #[tokio::test]
    async fn a_failed_kind_row_read_is_unread_never_no_block() {
        let mut bare = packet(URGENT, json!({}));
        bare["steps"][1]["metadata"] = json!({ "authority_role": "platform-admin" });
        let (get, _) = served(vec![
            (
                "/api/jobs/assignments?for=me".to_string(),
                Ok(for_me(vec![row(
                    URGENT,
                    "urgent",
                    "ready",
                    Some("agent-claude-b"),
                )])),
            ),
            (at(URGENT), Ok(bare)),
            ("/api/jobs?".to_string(), empty()),
            (
                "/api/workflows/".to_string(),
                Err("500 the registry is down"),
            ),
        ]);
        match judge(get, TARGET).await {
            Verdict::Unread(why) => assert!(why.contains("500 the registry is down"), "{why}"),
            other => panic!("expected unread, got {other:?}"),
        }
    }

    /// F3. Judged per candidate: an unreadable candidate does not unread
    /// one the door confirms, before it or after it; and the walk stops
    /// at the first confirmed, so the reads after it are never made.
    #[tokio::test]
    async fn a_confirmed_candidate_holds_whatever_another_reads() {
        let answer = for_me(vec![
            row(OTHER, "emergency", "ready", Some("agent-claude-b")),
            row(URGENT, "urgent", "ready", Some("agent-claude-b")),
        ]);
        let (get, reads) = served(vec![
            (
                "/api/jobs/assignments?for=me".to_string(),
                Ok(answer.clone()),
            ),
            (at(OTHER), Ok(packet(OTHER, json!({})))),
            (at(URGENT), Err("502 a transient proxy error")),
            ("/api/jobs?".to_string(), empty()),
        ]);
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => assert_eq!(urgent[0].packet, OTHER),
            other => panic!("expected holding, got {other:?}"),
        }
        assert!(
            !reads.lock().unwrap().contains(&at(URGENT)),
            "stopped at the first confirmed"
        );

        // The unreadable one FIRST: skipped as unread, and the second
        // still holds.
        let (get, _) = served(vec![
            ("/api/jobs/assignments?for=me".to_string(), Ok(answer)),
            (at(OTHER), Err("502 a transient proxy error")),
            (at(URGENT), Ok(packet(URGENT, json!({})))),
            ("/api/jobs?".to_string(), empty()),
        ]);
        match judge(get, TARGET).await {
            Verdict::Holding {
                urgent, skipped, ..
            } => {
                assert_eq!(urgent[0].packet, URGENT);
                assert!(
                    skipped
                        .iter()
                        .any(|s| s.contains("unread") && s.contains("502")),
                    "{skipped:?}"
                );
            }
            other => panic!("expected holding, got {other:?}"),
        }
    }

    fn seven_waiting_candidates() -> (Vec<String>, Vec<(String, Result<Value, &'static str>)>) {
        let ids: Vec<String> = (0..7)
            .map(|n| format!("c1d16aa6-0000-4000-8000-{n:012}"))
            .collect();
        let rows = ids
            .iter()
            .map(|id| row(id, "urgent", "ready", Some("agent-claude-b")))
            .collect();
        let mut routes = vec![("/api/jobs/assignments?for=me".to_string(), Ok(for_me(rows)))];
        routes.extend(ids.iter().map(|id| {
            (
                at(id),
                Ok(packet(
                    id,
                    json!({ "waiting_on": "9f1d0c2a-0000-4000-8000-00000000d351" }),
                )),
            )
        }));
        routes.push(("/api/jobs?".to_string(), empty()));
        (ids, routes)
    }

    /// Six held reviews met seven candidates, none confirmed within the
    /// old five-read cap (02fe613e). Excluded work must not hide the tail.
    #[tokio::test]
    async fn all_seven_excluded_candidates_are_read_before_the_door_is_clear() {
        let (ids, routes) = seven_waiting_candidates();
        let (get, reads) = served(routes);
        assert!(matches!(judge(get, TARGET).await, Verdict::Clear { .. }));
        let packets = reads
            .lock()
            .unwrap()
            .iter()
            .filter(|p| ids.iter().any(|id| **p == at(id)))
            .count();
        assert_eq!(packets, ids.len(), "every candidate was excluded by a read");
    }

    #[tokio::test]
    async fn a_sixth_confirmed_candidate_holds_and_stops_the_walk() {
        let (ids, mut routes) = seven_waiting_candidates();
        routes[6] = (at(&ids[5]), Ok(packet(&ids[5], json!({}))));
        let (get, reads) = served(routes);
        match judge(get, TARGET).await {
            Verdict::Holding {
                urgent, skipped, ..
            } => {
                assert_eq!(urgent[0].packet, ids[5]);
                assert_eq!(skipped.len(), 5);
            }
            other => panic!("expected sixth candidate holding, got {other:?}"),
        }
        assert!(reads.lock().unwrap().contains(&at(&ids[5])));
        assert!(!reads.lock().unwrap().contains(&at(&ids[6])));
    }

    #[tokio::test]
    async fn a_genuinely_unread_sixth_candidate_never_clears_the_door() {
        let (ids, mut routes) = seven_waiting_candidates();
        routes[6] = (at(&ids[5]), Err("503 sixth candidate unavailable"));
        let (get, reads) = served(routes);
        match judge(get, TARGET).await {
            Verdict::Unread(why) => {
                assert!(why.contains("503 sixth candidate unavailable"), "{why}");
                assert!(!why.contains("past the first"), "{why}");
            }
            other => panic!("expected unread sixth candidate, got {other:?}"),
        }
        assert!(reads.lock().unwrap().contains(&at(&ids[6])));
    }

    /// F4. The server clamps the queue at the limit, oldest first, so a
    /// cut drops the NEWEST rows — the freshly filed urgent ones. A cut
    /// answer is unread, never clear: an answer holding as many rows as
    /// were asked for, or one the server marks `truncated`.
    #[tokio::test]
    async fn a_cut_queue_is_unread_never_clear() {
        let full: Vec<Value> = (0..crate::top_board::FOR_ME_LIMIT)
            .map(|n| {
                row(
                    &format!("s-{n}"),
                    "standard",
                    "ready",
                    Some("agent-claude-b"),
                )
            })
            .collect();
        let (get, _) = served(vec![(
            "/api/jobs/assignments?for=me".to_string(),
            Ok(for_me(full)),
        )]);
        match judge(get, TARGET).await {
            Verdict::Unread(why) => assert!(why.contains("1000"), "{why}"),
            other => panic!("expected unread, got {other:?}"),
        }
        let mut marked = for_me(vec![]);
        marked["truncated"] = json!(true);
        let (get, _) = served(vec![(
            "/api/jobs/assignments?for=me".to_string(),
            Ok(marked),
        )]);
        assert!(matches!(judge(get, TARGET).await, Verdict::Unread(_)));
        // A server that counts `total` before its cut (backlog 09074ada)
        // shows the cut there even when it does not say `truncated`: the
        // door judges with the reader MY WORK and --next share, not a
        // copy of it that knew only the flag and a full page.
        let mut short = for_me(vec![]);
        short["total"] = json!(3);
        short["truncated"] = json!(false);
        let (get, _) = served(vec![(
            "/api/jobs/assignments?for=me".to_string(),
            Ok(short),
        )]);
        match judge(get, TARGET).await {
            Verdict::Unread(why) => assert!(why.contains("0 of at least 3"), "{why}"),
            other => panic!("expected unread, got {other:?}"),
        }
    }

    // ---- backlog fa402f71: the door reads the caller's own rows -------

    /// One page of a queue of `total` rows read for `who`, as a paging
    /// server answers `path`, its snapshot `version` — or the unpaged cut
    /// answer when `path` names no offset. Every row is role-held and
    /// urgent: in the whole queue that is what the 930 of 1000 were.
    fn queue_page(path: &str, who: &Value, total: usize, version: u64) -> Value {
        let offset = path
            .split("&offset=")
            .nth(1)
            .and_then(|o| o.parse::<usize>().ok());
        let from = offset.unwrap_or(0);
        let to = total.min(from + crate::top_board::FOR_ME_LIMIT);
        let rows: Vec<Value> = (from..to)
            .map(|n| row(&format!("role-{n}"), "urgent", "ready", None))
            .collect();
        let mut page = json!({ "data": rows, "total": total, "for": who });
        match offset {
            None => page["truncated"] = json!(to < total),
            Some(o) => {
                page["offset"] = json!(o);
                page["has_more"] = json!(to < total);
                page["snapshot"] = json!(format!("{version:064x}"));
            }
        }
        page
    }

    /// The measured jobs API of 2026-11-21 (backlog fa402f71): the WHOLE
    /// `for=me` queue holds 1452 rows, mostly role-held, and a write
    /// lands between every two of its pages — its snapshot changes on
    /// each read. The own-only read answers `own`, or, when `own` is
    /// `None`, is itself a 1452-row queue drifting the same way. Every
    /// other read goes to `routes`; every read is logged.
    fn role_heavy(
        own: Option<Result<Value, &'static str>>,
        routes: Vec<(String, Result<Value, &'static str>)>,
    ) -> (
        impl Fn(String) -> std::future::Ready<anyhow::Result<Option<Value>>>,
        Reads,
    ) {
        let drifting_own = own.is_none();
        let mut all = Vec::new();
        if let Some(own) = own {
            all.push((crate::top_board::own_path(), own));
        }
        all.extend(routes);
        let (inner, log) = served(all);
        let l = log.clone();
        let writes = std::sync::atomic::AtomicU64::new(0);
        let get = move |path: String| {
            let version = writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if path.starts_with(&crate::top_board::for_me_path()) {
                l.lock().unwrap().push(path.clone());
                let who = json!({ "ids": ME, "roles": ["platform-admin"] });
                return std::future::ready(Ok(Some(queue_page(&path, &who, 1452, version))));
            }
            if drifting_own && path.starts_with(&crate::top_board::own_path()) {
                l.lock().unwrap().push(path.clone());
                let who = json!({ "ids": ME, "roles": [], "held": "own" });
                return std::future::ready(Ok(Some(queue_page(&path, &who, 1452, version))));
            }
            inner(path)
        };
        (get, log)
    }

    /// THE SEAT DISPATCHES WHATEVER THE ROLE QUEUE DOES (backlog
    /// fa402f71). Measured 2026-11-21T01:05Z: agent-claude-b's whole
    /// queue passed 1000 rows, the door paged it, a write landed between
    /// pages on each of three attempts, and every dispatch refused —
    /// over 930 role-held rows the door never counts. It now reads the
    /// caller's own rows alone (`for=me&held=own`): an own urgent row
    /// holds, none clears, and the whole queue is never read at all.
    #[tokio::test]
    async fn the_door_judges_the_own_queue_however_large_and_drifting_the_role_queue_is() {
        // Control: the fake really is the measured failure — the whole
        // queue cannot be read whole through the shared reader.
        let (get, _) = role_heavy(Some(Ok(for_me(vec![]))), vec![]);
        let whole = crate::top_board::read_queue(&get, crate::top_board::for_me_path(), None).await;
        assert!(
            whole.as_ref().is_err_and(|e| e.contains("3 attempts")),
            "{whole:?}"
        );

        let (get, log) = role_heavy(
            Some(Ok(for_me(vec![row(
                URGENT,
                "urgent",
                "ready",
                Some("claude-b@algedonic.dev"),
            )]))),
            vec![
                (at(URGENT), Ok(packet(URGENT, json!({})))),
                ("/api/jobs?".into(), empty()),
            ],
        );
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent.len(), 1);
                assert_eq!(urgent[0].packet, URGENT);
            }
            other => panic!("expected holding, got {other:?}"),
        }
        let reads = log.lock().unwrap().clone();
        assert!(
            !reads
                .iter()
                .any(|p| p.starts_with(&crate::top_board::for_me_path())),
            "the role queue is never read: {reads:?}"
        );

        let (get, _) = role_heavy(
            Some(Ok(for_me(vec![row(
                OTHER,
                "standard",
                "ready",
                Some("agent-claude-b"),
            )]))),
            vec![],
        );
        assert!(matches!(judge(get, TARGET).await, Verdict::Clear { .. }));
    }

    /// AND IT STILL REFUSES WHAT IT CANNOT READ (backlog fa402f71). The
    /// own-only read failing; answering without its `for` block; answering
    /// with one that does not echo `held: "own"` — an older server, which
    /// ignores the key and hands back the whole queue looking filtered;
    /// or itself cut and written between its pages on every attempt —
    /// each is Unread, and dispatch refuses an Unread verdict whatever
    /// `--force-standard` says (dispatch.rs, c4153946).
    #[tokio::test]
    async fn an_own_queue_it_cannot_read_whole_is_unread_never_clear() {
        let mut old = for_me(vec![]);
        old["for"] = json!({ "ids": ME, "roles": ["platform-admin"] });
        for (case, own, says) in [
            (
                "errors",
                Some(Err("connection refused")),
                "connection refused",
            ),
            (
                "no for block",
                Some(Ok(json!({ "data": [], "total": 0 }))),
                "`for` block",
            ),
            ("no held echo", Some(Ok(old)), "held"),
            ("cut and drifting", None, "3 attempts"),
        ] {
            let (get, _) = role_heavy(own, vec![]);
            match judge(get, TARGET).await {
                Verdict::Unread(why) => assert!(why.contains(says), "{case}: {why}"),
                other => panic!("{case}: expected unread, got {other:?}"),
            }
        }
    }

    /// THE RECORD carries who, why, the step it took, and what it took
    /// it over — enough to re-read the decision without the session.
    #[test]
    fn the_note_records_the_why_and_what_it_overrode() {
        let v = Verdict::Holding {
            who: "agent-claude-b".into(),
            urgent: vec![Urgent {
                packet: URGENT.into(),
                title: "Fix the urgent thing".into(),
                workflow: "backlog-item".into(),
                slug: "build".into(),
                priority: "urgent".into(),
                at_station: false,
                opened_on: None,
                ready_since: None,
                holds: None,
            }],
            skipped: vec![],
        };
        let n = note(
            "build",
            "agent-claude-b",
            "the deploy window closes at 17:00",
            &v,
        );
        assert_eq!(n["kind"], NOTE_KIND);
        assert_eq!(n["step"], "build");
        assert_eq!(n["by"], "agent-claude-b");
        assert_eq!(n["why"], "the deploy window closes at 17:00");
        assert_eq!(n["overrode"][0]["packet"], URGENT);
        assert_eq!(n["overrode"][0]["step"], "build");
        assert!(
            n["recorded"]
                .as_str()
                .is_some_and(|s| s.contains("before the claim")),
            "the note says where it stands: {n}"
        );
    }

    // ---- the builder feed (backlog 2aa092a6) --------------------------

    /// The run that holds the gates' one urgent pass, in the feeds below.
    const HOLDER: &str = "5d25ccd7-0000-4000-8000-0000000000aa";

    /// `GET /api/stations/load` serving no feed at all: no station declares
    /// a limit, or a server older than f8ae2894.
    fn no_feed() -> Value {
        json!({ "data": [{ "station": "build", "feed": null }] })
    }

    /// `GET /api/stations/load` serving the gates' feed, fed by the build
    /// station, in the shape `boss_jobs::station_feed::read` serves it:
    /// `count` None is unread; `pass` is `urgent_pass` as served.
    fn gates_feed(count: Option<usize>, pass: Value) -> Value {
        let unread: Vec<&str> = match count {
            Some(_) => vec![],
            None => vec!["the depth could not be read: 502 the proxy"],
        };
        json!({ "data": [
            { "station": "build", "feed": null },
            { "station": "gates", "feed": {
                "limit": 6, "count": count, "room": count.map(|n| 6usize.saturating_sub(n)),
                "may_start": count.map(|n| n < 6), "fed_by": ["build"],
                "runs": count.map(|_| json!([])), "depth": count,
                "depth_read": "GET /api/stations/gates/queue", "owed_repairs": [],
                "trains_and_main": 0, "urgent_pass": pass, "unread": unread,
                "read_at": "2026-12-14T22:23:00Z",
            }},
        ]})
    }

    /// One urgent build ready for the caller and nothing else to read but
    /// the feed, which `feed` answers.
    fn urgent_build_at(feed: Result<Value, &'static str>, profile: &str) -> Routes {
        let mut urgent = packet(URGENT, json!({}));
        urgent["steps"][1]["metadata"]["agent_profile"] = json!(profile);
        vec![
            (
                "/api/jobs/assignments?".into(),
                Ok(for_me(vec![row(URGENT, "urgent", "ready", Some(ME[1]))])),
            ),
            (at(URGENT), Ok(urgent)),
            ("/api/jobs?".into(), empty()),
            (FEED_PATH.into(), feed),
        ]
    }

    /// THE DEFECT (backlog 2aa092a6). Measured 2026-12-14 22:23Z: dispatch
    /// refused the reviewer seat two standard reviews over urgent build
    /// a053a052 on its actor. When the gates' feed is full and its one
    /// urgent pass is held, the claim door starts
    /// no build — so that build is read and not counted, and the
    /// admission says why.
    #[tokio::test]
    async fn an_urgent_build_the_feed_cannot_start_does_not_hold_standard_work() {
        let feed = gates_feed(Some(6), json!({ "held_by": HOLDER }));
        let (get, _) = served(urgent_build_at(Ok(feed), "builder"));
        match judge(get, TARGET).await {
            Verdict::Clear { skipped } => {
                let skipped = skipped.join("\n");
                assert!(skipped.contains(id8(URGENT)), "{skipped}");
                assert!(skipped.contains("`gates` is full, 6 of 6"), "{skipped}");
            }
            other => panic!("expected clear, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_incomplete_feed_keeps_the_urgent_build_in_line() {
        let feed = gates_feed(None, Value::Null);
        let (get, _) = served(urgent_build_at(Ok(feed), "builder"));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent[0].packet, URGENT);
                let holds = urgent[0].holds.as_deref().unwrap_or_default();
                assert!(holds.contains("`gates` is unread"), "{holds}");
                assert!(holds.contains("the depth could not be read"), "{holds}");
            }
            other => panic!("expected holding, got {other:?}"),
        }
    }

    /// Below the limit nothing changes; and a full feed whose one urgent
    /// pass is free admits the urgent build (09bf454d Q3), so it still
    /// holds standard work, as does a load that serves no feed.
    #[tokio::test]
    async fn an_urgent_build_the_feed_admits_still_holds_standard_work() {
        for (case, feed) in [
            ("below", gates_feed(Some(5), json!({ "held_by": HOLDER }))),
            ("pass free", gates_feed(Some(6), json!({ "held_by": null }))),
            ("no feed", no_feed()),
        ] {
            let (get, _) = served(urgent_build_at(Ok(feed), "builder"));
            match judge(get, TARGET).await {
                Verdict::Holding { urgent, .. } => {
                    assert_eq!(urgent[0].packet, URGENT, "{case}");
                    assert_eq!(urgent[0].holds, None, "{case}");
                }
                other => panic!("{case}: expected holding, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_confirmed_urgent_repair_cannot_spend_the_free_build_pass() {
        const REVIEW: &str = "f6f6f6f6-0000-4000-8000-000000000001";
        let head = "1".repeat(40);
        let car = json!({
            "id": CAR, "kind": "ship-a-change", "status": "open",
            "metadata": { "partial_item": URGENT, "branch": "fix/fixture-repair" },
            "steps": [{"spec_slug": "review", "status": "ready", "metadata": {
                "hold": "fixture review", "hold_sha": head, "agent_run": REVIEW
            }}],
        });
        let review = json!({
            "id": REVIEW, "kind": "agent-run", "status": "closed",
            "opened_at": "2026-12-14T22:00:00Z",
            "metadata": { "packet": CAR, "step": "review", "review":
                crate::review_verdict::review_record(
                    &car, &head, "changes", "A focused test is missing.", "t",
                )
            },
        });
        for (count, should_yield) in [(5, false), (6, true)] {
            let feed = gates_feed(Some(count), json!({"held_by": null}));
            let mut routes = urgent_build_at(Ok(feed), "builder");
            routes.splice(
                0..0,
                [
                    (
                        crate::prior_work::partial_cars_query(URGENT),
                        Ok(json!({"data": [car.clone()], "total": 1})),
                    ),
                    (at(CAR), Ok(car.clone())),
                    (at(REVIEW), Ok(review.clone())),
                    (
                        crate::dispatch::review_runs_query(CAR),
                        Ok(json!({"data": [review.clone()], "total": 1})),
                    ),
                ],
            );
            let (get, _) = served(routes);
            match judge(get, TARGET).await {
                Verdict::Clear { skipped } if should_yield => {
                    assert!(skipped.join("\n").contains("repair"), "{skipped:?}");
                }
                Verdict::Holding { .. } if !should_yield => {}
                other => panic!("feed count {count}: {other:?}"),
            }
        }
    }

    /// An urgent review feeds no gate: it still counts at a full feed, and
    /// the door does not read the feed for it at all.
    #[tokio::test]
    async fn an_urgent_review_still_holds_standard_work_at_a_full_feed() {
        let full = gates_feed(Some(6), json!({ "held_by": HOLDER }));
        let (get, log) = served(urgent_build_at(Ok(full), "reviewer"));
        assert!(matches!(judge(get, TARGET).await, Verdict::Holding { .. }));
        assert!(
            !log.lock().unwrap().iter().any(|p| p == FEED_PATH),
            "a review reads no feed"
        );
    }

    /// A feed the door cannot read is not a feed that stops the build: the
    /// claim door reads it again at the claim. The build holds as before,
    /// and the refusal names the read.
    #[tokio::test]
    async fn a_feed_the_door_cannot_read_holds_and_says_so() {
        for (feed, said) in [
            (Err("502 the proxy"), "502 the proxy"),
            (Ok(json!({ "total": 0 })), "answered no list"),
            (
                Ok(json!({ "data": [{ "station": "gates", "feed": { "limit": "six" } }] })),
                "cannot be read",
            ),
        ] {
            let (get, _) = served(urgent_build_at(feed, "builder"));
            match judge(get, TARGET).await {
                Verdict::Holding { urgent, .. } => {
                    let holds = urgent[0].holds.clone().unwrap_or_default();
                    assert!(
                        holds.contains("the builder feed could not be read"),
                        "{holds}"
                    );
                    assert!(holds.contains(said), "{said}: {holds}");
                }
                other => panic!("{said}: expected holding, got {other:?}"),
            }
        }
    }

    /// REVIEW 0895a394 F1. A builder block on a packet declaring a tenant
    /// repo is filed by the venue door (`dispatch::venue`) as the tenant
    /// builder, whose claim no feed judges, so a full gates feed with the
    /// pass held does not stop it: it holds standard work as it did before
    /// 2aa092a6, and the door reads no feed for it. A null declaration is
    /// the metadata PATCH's deletion, so that build is a builder's and the
    /// feed is judged.
    #[tokio::test]
    async fn an_urgent_tenant_build_is_not_judged_at_the_builder_feed() {
        let full = gates_feed(Some(6), json!({ "held_by": HOLDER }));
        let declaring = |repo: Value| {
            let mut routes = urgent_build_at(Ok(full.clone()), "builder");
            routes[1].1 = Ok(packet(URGENT, json!({ "tenant_repo": repo })));
            served(routes)
        };
        let (get, log) = declaring(json!("david/algedonic-llc"));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                assert_eq!(urgent[0].packet, URGENT);
                assert_eq!(urgent[0].holds, None);
            }
            other => panic!("expected holding, got {other:?}"),
        }
        assert!(
            !log.lock().unwrap().iter().any(|p| p == FEED_PATH),
            "a tenant build reads no feed"
        );
        let (get, _) = declaring(Value::Null);
        assert!(matches!(judge(get, TARGET).await, Verdict::Clear { .. }));
    }

    /// REVIEW 0895a394 F3. A server older than `urgent_pass` serves none,
    /// and at a full feed whether the claim door would pass the build then
    /// turns on that pass. Unknown is not a stop: the build holds standard
    /// work and the refusal names the unserved pass.
    #[tokio::test]
    async fn an_unserved_urgent_pass_holds_and_says_so() {
        let full = gates_feed(Some(6), Value::Null);
        let (get, _) = served(urgent_build_at(Ok(full), "builder"));
        match judge(get, TARGET).await {
            Verdict::Holding { urgent, .. } => {
                let holds = urgent[0].holds.clone().unwrap_or_default();
                assert!(holds.contains("`gates` is full, 6 of 6"), "{holds}");
                assert!(holds.contains("not served"), "{holds}");
            }
            other => panic!("expected holding, got {other:?}"),
        }
    }
}
