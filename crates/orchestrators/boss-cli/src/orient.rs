//! `boss orient` — a session's first verb: the approach, in one read.
//!
//! THE CASE (acedf981, and CLAUDE.md §Engineering Session Startup). A
//! new session starts blind, and the queue does not un-blind it: on
//! 2026-09-01 the durable pod session rebuilt a landed fix from a stale
//! base, closed five already-fixed "open" packets one by one, and
//! duplicated a branch that sat green-gated and unparked — every one of
//! those visible at startup, spread across five separate queries nobody
//! ran. This verb is those queries, assembled: trains in transit, gates
//! running, greens that never became cars (the stranded — reusing the
//! census cross-ref, not a second definition), the dock, and the task
//! queue, with the startup checklist's load-bearing lines at the end.
//!
//! Read-only. Inherits `crate::sor_client::api`'s no-default `BOSS_JOBS_URL` rule —
//! fitting, since orienting against the wrong instance is the exact
//! defect class the rule exists for (aa783636).

use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::gate::{AbandonedPlace, abandoned_places, queue_order};
use crate::sor_client::api;
use crate::train::dock_regate::ReplayStampAttribution;
// The one rows helper: a read that is not a list refuses rather than
// printing an empty yard (backlog 7b7e0529).
use crate::train::rows;

pub(crate) mod car_gate;
pub(crate) mod feed;
mod outcome_claims;

fn md_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get("metadata")
        .and_then(|m| m.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// The step a packet is currently at: first ready/active title.
fn at_step(v: &Value) -> String {
    v.get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| {
            matches!(
                s.get("status").and_then(Value::as_str),
                Some("ready") | Some("active")
            )
        })
        .and_then(|s| s.get("title").and_then(Value::as_str))
        .unwrap_or("—")
        .to_string()
}

/// Whether an open train belongs IN TRANSIT: the map's own predicate,
/// `boss_jobs::yard::in_transit` — merged, on the track — asked of the
/// train's steps as the API returned them. ONE definition with the map's
/// track region (backlog 3eddffc4: on 2026-10-01 this list named a train
/// at its CI verdict IN TRANSIT while the track, which holds it at the
/// gates by car R1, read "no train in transit"). Steps that will not read
/// as steps keep the train listed: a train hidden for a parse is the
/// silence this list exists to end.
fn in_transit(t: &Value) -> bool {
    t.get("steps")
        .cloned()
        .and_then(|s| serde_json::from_value::<Vec<boss_core::job::Step>>(s).ok())
        .is_none_or(|steps| boss_jobs::yard::in_transit(&steps))
}

/// One IN TRANSIT line: the train, and the step it stands at with that
/// step's status beside the title. `at_step` alone printed
/// `at: In transit — cluster converged` for a READY step and was read as
/// done (648a68a9); the phrase is the server's (`yard::standing_at`),
/// so this line and the yard cannot disagree. `at_step` itself stays the
/// bare title — the shed and the residue sweep compare it to one.
///
/// AT THE MERGE the line is spelled from the completed `ci` step and its
/// verdict (`yard::awaiting_merge`) — the live one on the train when
/// the conductor noticed it move — because "DEPARTED — merged into main
/// (ready, not yet done)" still read as departed for red trains that
/// would never merge (f7bd1e9d, 02801b05; a2d4d842).
fn in_transit_line(t: &Value) -> String {
    let title = t.get("title").and_then(Value::as_str).unwrap_or("?");
    let steps: Vec<&Value> = t
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let slug_of = |s: &Value| {
        s.get("spec_slug")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let ci = steps
        .iter()
        .find(|s| slug_of(s).as_deref() == Some("ci"))
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("completed"));
    let at = steps
        .iter()
        .find_map(|s| {
            let status = s.get("status").and_then(Value::as_str)?;
            if !matches!(status, "ready" | "active") {
                return None;
            }
            if slug_of(s).as_deref() == Some("merged")
                && let Some(ci) = ci
            {
                let ci_md = |k: &str| {
                    ci.get("metadata")
                        .and_then(|m| m.get(k))
                        .and_then(Value::as_str)
                };
                let verdict = md_str(t, "ci_verdict_latest");
                let verdict = if verdict.is_empty() {
                    ci_md("result").unwrap_or("unknown")
                } else {
                    verdict
                };
                return Some(boss_jobs::yard::awaiting_merge(
                    verdict,
                    ci_md("checks"),
                    ci_md("train_gate"),
                ));
            }
            let step = s.get("title").and_then(Value::as_str).unwrap_or("?");
            Some(boss_jobs::yard::standing_at(step, status))
        })
        .unwrap_or_else(|| "—".to_string());
    format!("    {title}  at: {at}")
}

/// One BEFORE THE TRACK line: the `in_transit_line`, and for a train
/// stuck before its PR past the conductor's orphan bound, TROUBLED with
/// the recovery (backlog 238d70c3). pr-train d1a8b140 stood at `collect`
/// for 28 minutes on 2026-10-09, orphaned by a conductor restart, and
/// read here exactly like a board in progress. The predicate is the
/// conductor's own (`train::orphaned_before_pr`), so this line and the
/// reconcile that cancels the orphan cannot disagree about which train
/// is stuck; the cancel verb is named for the case where auto-cancel is
/// off or the cancel keeps failing.
fn before_the_track_line(t: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    let line = in_transit_line(t);
    let bound = crate::train::PRE_PR_ORPHAN_MINUTES;
    match crate::train::orphaned_before_pr(t, now, bound) {
        Some(age) => {
            let id8: String = t
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .chars()
                .take(8)
                .collect();
            format!(
                "{line} — TROUBLED: stuck before its PR for {age}m (bound {bound}m); the \
                 conductor's reconcile cancels it — if it stands, boss train cancel {id8} \
                 --reason '<why>'"
            )
        }
        None => line,
    }
}

/// One GATING line for a running gate-run. A car's run is its branch. A
/// TRAIN's run (`metadata.train_gate`, filed by the conductor for the
/// train branch — design 128b5496) is the train being tested, not a car
/// being gated, and the lane has to say so: on 2026-09-14 it listed
/// `train/20260914-1641` beside a car branch as two indistinguishable
/// runs, and David asked three times why a PR train was in the gates
/// (b96a878f). The predicate is `boss_jobs::stranded::is_train_gate` —
/// the ONE definition, never the branch name (§9a). The title is read
/// off the trains IN TRANSIT already fetched; a train not among them is
/// named by id alone rather than by a second read or an invented title.
fn gating_line(run: &Value, trains: &[Value]) -> String {
    let branch = md_str(run, "branch");
    let metadata = run.get("metadata").unwrap_or(&Value::Null);
    if !boss_jobs::stranded::is_train_gate(metadata) {
        return branch.to_string();
    }
    let train_id = md_str(run, "train");
    let id8: String = train_id.chars().take(8).collect();
    let title = trains
        .iter()
        .find(|t| t.get("id").and_then(Value::as_str) == Some(train_id))
        .and_then(|t| t.get("title").and_then(Value::as_str))
        .filter(|t| !t.is_empty());
    match title {
        Some(title) => format!("{branch}  (train gate — testing train {id8}, {title})"),
        None => format!("{branch}  (train gate — testing train {id8})"),
    }
}

/// One QUEUED FOR A SLOT line for a gate-run holding a place in line:
/// the same words as [`gating_line`] — the ONE definition of how a
/// train's gate is named (§9a) — with the run's `queued_at` stamp kept
/// as it was. Until 90ee6fcd (2026-09-14) this lane printed the bare
/// branch, so a train gate waiting for a bay was indistinguishable from
/// a queued car the same afternoon GATING learned to name it (#365).
fn queued_lane_line(run: &Value, trains: &[Value]) -> String {
    format!(
        "{}  since {}",
        gating_line(run, trains),
        md_str(run, boss_jobs::yard::QUEUED_AT)
    )
}

/// A GATING line's two ages and the median beside them (backlog
/// 4d088a7e): how long the run waited in line, how long its Job has run,
/// and the measured median running time — read off the yard's own
/// reading of the bay (`GET /api/yard/status`, `gates`), so the verb and
/// the floor judge a bay with one definition. Until 2026-09-28 the
/// packet's age was the only one any surface had, and a gate queued 46
/// minutes and running 14 read as "going for an hour". Empty when the
/// yard does not list the run (it settled between the two reads); an
/// unread yard is said, never dropped.
fn gate_times(packet: &str, gates: &Result<boss_jobs::yard::Gates, String>) -> String {
    use boss_jobs::region_states::{RUN_PAST_MEDIAN_TIMES, duration_text};
    let gates = match gates {
        Ok(g) => g,
        Err(why) => return format!("  (times unavailable: {why})"),
    };
    let Some(bay) = gates.active.iter().find(|a| a.packet_id == packet) else {
        return String::new();
    };
    let minutes = |s: i64| duration_text(s / 60);
    let queued = bay.queued_seconds.map_or_else(
        || "wait unrecorded".to_string(),
        |s| format!("queued {}", minutes(s)),
    );
    let running = bay.running_seconds.map_or_else(
        || "running ?".to_string(),
        |s| format!("running {}", minutes(s)),
    );
    let median = gates.typical_seconds.map_or_else(
        || "no median measured".to_string(),
        |s| format!("median {}", minutes(s)),
    );
    let mark = if bay.stale {
        " — STALE: past the gate deadline, a corpse holding a bay".to_string()
    } else if bay.troubled {
        format!(" — TROUBLED: running past {RUN_PAST_MEDIAN_TIMES}× the median")
    } else {
        String::new()
    };
    format!("  {queued} · {running} · {median}{mark}")
}

/// How long a queued run has stood in line: its `queued_at` against the
/// clock. Empty when the stamp is absent or does not parse.
fn queued_for(run: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    chrono::DateTime::parse_from_rfc3339(md_str(run, boss_jobs::yard::QUEUED_AT))
        .map(|t| {
            let waited = (now - t.with_timezone(&chrono::Utc)).num_minutes().max(0);
            format!(
                "  (waiting {})",
                boss_jobs::region_states::duration_text(waited)
            )
        })
        .unwrap_or_default()
}

/// Whether a queued run has waited past the delivery policy's car-gate
/// age bound, and so goes before the dock's re-gates (backlog 7c2ad89b).
/// Empty under the bound, with no stamp, or when the policy was not read
/// (`bound_mins` is `None`) — a mark this lane cannot vouch for is not
/// printed.
fn past_bound_for(
    run: &Value,
    now: chrono::DateTime<chrono::Utc>,
    bound_mins: Option<i64>,
) -> String {
    let Some(bound) = bound_mins else {
        return String::new();
    };
    // A train's gate goes first whatever its age; the bound is a car's.
    if run
        .get("metadata")
        .is_some_and(boss_jobs::stranded::is_train_gate)
    {
        return String::new();
    }
    chrono::DateTime::parse_from_rfc3339(md_str(run, boss_jobs::yard::QUEUED_AT))
        .ok()
        .filter(|t| crate::gate::past_the_bound(t.with_timezone(&chrono::Utc), now, bound))
        .map(|_| format!(" — PAST the {bound}-minute bound: goes before the dock's re-gates"))
        .unwrap_or_default()
}

/// Why the resident supervisor keeps this run in line, as the supervisor
/// wrote it on the packet (backlog 9f510bcf): on 2026-11-08 four gates
/// waited 1.7-2.7 h behind a free bay while this lane printed only how
/// long. Empty when the packet carries no reason.
fn retained_for(run: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    run.get("metadata")
        .and_then(|md| crate::gate::retained_line(md, now))
        .map(|line| format!(" — {line}"))
        .unwrap_or_default()
}

fn gate_queue_pressure_line(reading: crate::gate::GateQueueAge<'_>) -> String {
    use crate::gate::GateQueueAge;
    let detail = match reading {
        GateQueueAge::Empty => "no queued gate-runs".to_string(),
        GateQueueAge::Unread => "oldest wait or policy bound unread".to_string(),
        GateQueueAge::Measured {
            packet,
            seconds,
            bound_mins,
            at_or_past_bound,
        } => {
            let standing = if at_or_past_bound {
                "AT OR PAST"
            } else {
                "under"
            };
            format!(
                "oldest waiter {packet} at {seconds}s · {standing} the {bound_mins}-minute bound"
            )
        }
    };
    format!("  GATE QUEUE PRESSURE — {detail}")
}

fn whole_gate_queue(yard: &Value) -> bool {
    yard.get(boss_jobs::yard::READ_SCOPE_KEY)
        .and_then(Value::as_str)
        == Some(boss_jobs::yard::READ_SCOPE_ALL)
        && yard.pointer("/gates/queued").is_some_and(Value::is_array)
}

/// THE QUEUED FOR A SLOT LANE LISTS GATE-RUN PACKETS, NOT PROCESSES
/// (backlog e1943ef0). It used to read "N place(s) held by a live
/// process" and list only places a `--wait` loop was still beating for,
/// while packet-owned requests sat in a second RESIDENT lane — so the
/// queue's own surface said the place belonged to a process, the defect
/// the item names. Since delivery policy v10 every new `boss gate` is a
/// packet the conductor's supervisor launches, and a waiter is only a
/// reader any process can re-attach. One lane, one line per packet, in
/// the line's own order: the yard's positions (`boss_jobs::yard::
/// queued_gates`, the one definition both kinds already share), a run the
/// yard did not place last. A legacy place still in line (the drain after
/// the cutover) says so on its line; one nobody beats any more is not in
/// line at all — it is the ABANDONED lane's, as before. A packet-owned
/// request whose position the yard could not state says that, never
/// a guessed number.
fn queued_lane(
    waiting: &[&Value],
    in_line: &[String],
    yard: Option<&[boss_jobs::yard::QueuedGate]>,
    trains: &[Value],
    now: chrono::DateTime<chrono::Utc>,
    bound_mins: Option<i64>,
    whole_yard: bool,
) -> Vec<String> {
    let id = |g: &Value| {
        g.get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let durable = |g: &Value| {
        g.get("metadata")
            .is_some_and(boss_jobs::gate_reservation::durable_presence)
    };
    let mut rows: Vec<(&Value, Option<&boss_jobs::yard::QueuedGate>)> = waiting
        .iter()
        .copied()
        .filter(|g| durable(g) || in_line.contains(&id(g)))
        .map(|g| {
            let packet = id(g);
            (
                g,
                yard.and_then(|line| line.iter().find(|q| q.packet_id == packet)),
            )
        })
        .collect();
    let placed = |q: Option<&boss_jobs::yard::QueuedGate>| {
        q.map(|q| q.position).filter(|position| *position > 0)
    };
    rows.sort_by_key(|(g, q)| {
        (
            placed(*q).unwrap_or(i32::MAX),
            in_line
                .iter()
                .position(|held| *held == id(g))
                .unwrap_or(usize::MAX),
        )
    });
    // The all-open gate and yard reads can straddle a queue move. Classify
    // only when every live row has a yard age and every yard row has an
    // open gate to account for. The excluded legacy places are the same
    // abandoned places that the lane already leaves out.
    let age_queue = yard
        .filter(|yard| {
            whole_yard
                && yard.iter().all(|q| {
                    waiting.iter().any(|gate| {
                        gate.get("id").and_then(Value::as_str) == Some(q.packet_id.as_str())
                    })
                })
        })
        .and_then(|_| {
            rows.iter()
                .map(|(g, place)| {
                    let tie = boss_jobs::gate_move::tie_breaker(&id(g), &g["metadata"]);
                    place.map(|place| (place, tie))
                })
                .collect::<Option<Vec<_>>>()
        });
    let mut out = vec![gate_queue_pressure_line(crate::gate::gate_queue_age(
        age_queue.as_deref(),
        bound_mins,
    ))];
    if rows.is_empty() {
        return out;
    }
    out.push(format!(
        "\n  QUEUED FOR A SLOT — {} gate-run packet(s), in line order; a waiter only reads: \
         re-attach any of them with `boss gate <packet> --wait`",
        rows.len()
    ));
    for (g, q) in rows {
        let place = placed(q).map_or_else(|| "#?".to_string(), |p| format!("#{p}"));
        let owner = match (durable(g), placed(q)) {
            (true, Some(_)) => "",
            (true, None) => {
                " — position UNKNOWN: its original acceptance receipt or source is unreadable"
            }
            (false, _) => " — legacy place: its --wait process holds it until it launches",
        };
        out.push(format!(
            "    {place}  {}  packet {}{}{}{owner}{}",
            queued_lane_line(g, trains),
            id(g),
            queued_for(g, now),
            past_bound_for(g, now, bound_mins),
            retained_for(g, now)
        ));
    }
    out
}

/// Branches whose base has fallen behind `origin/main`. Each pair is
/// (branch, exit code of `git merge-base --is-ancestor origin/main
/// origin/<branch>`), read through the ONE definition of that code
/// (`freshness::base_from_is_ancestor_code`): 0 = main is an ancestor
/// (fresh), 1 = not an ancestor (behind), anything else = a bad or
/// missing ref, which we do NOT flag (a deleted branch is not a stale
/// one). `boss gate` refuses a behind base on that same reading, and the
/// two must not disagree about what "behind" means (§9a). A parked car
/// on a stale base merges clean and reverts the train
/// ([[a-clean-merge-is-not-a-correct-merge]]), so the conductor must
/// re-gate it before boarding — L2 of the orientation protocol
/// (acedf981): measure current reality before building or boarding.
/// Open car packets that are residue: their forge branch is GONE, yet
/// they are not in the one state where a vanished branch is normal —
/// `Proven in prod`, the landed-awaiting-proof step whose branch the
/// train already swept. Everything else with a gone branch is a packet
/// that landed via a twin, was abandoned, or stuck while its branch
/// disappeared — the inflated-open-count residue L3 exists to surface
/// (acedf981; [[a-left-behind-car-may-be-a-landed-twin]]). Each pair is
/// (branch, current-step title). A missing/empty branch is not residue:
/// a car that never pushed has nothing gone.
///
/// The landed review is the second such state since option A (backlog
/// bd331d38, c851ed24): a car proven but still owing its review stands
/// at `Reviewed after landing`, its branch swept like any landed car's,
/// and reading it as residue would send an operator to close the one
/// packet holding its review owed.
fn residue_cars<'a>(
    open_cars: &'a [(String, String)],
    forge_heads: &std::collections::BTreeSet<String>,
) -> Vec<&'a str> {
    open_cars
        .iter()
        .filter(|(branch, step)| {
            !branch.is_empty()
                && !forge_heads.contains(branch)
                && step != "Proven in prod"
                && step != boss_jobs::car::LANDED_REVIEW
        })
        .map(|(branch, _)| branch.as_str())
        .collect()
}

fn unanswered_bundle_line(job: &Value, id: &str) -> String {
    use boss_jobs::item_bundle::PARENT_CLOSED_UNANSWERED;
    let marker = &job["picked"][PARENT_CLOSED_UNANSWERED];
    let parent = marker["parent"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok());
    let title = job["title"].as_str().unwrap_or("Untitled backlog item");
    let Some(parent) = parent else {
        return format!("    {id} {title} — bundle closure record is unreadable");
    };
    let unverified = marker.get("coverage").is_some();
    let closing = match marker.get("car") {
        Some(Value::String(car)) if uuid::Uuid::parse_str(car).is_ok() => {
            format!("closed by car {car}")
        }
        Some(Value::Null) if unverified => "closed".to_string(),
        Some(Value::Null) => "closed with no car recorded".to_string(),
        _ => "closed with unreadable car evidence".to_string(),
    };
    let at = marker["at"].as_str().unwrap_or("unknown time");
    let coverage = match marker.get("coverage") {
        None => "no delivery edge recorded at close".to_string(),
        Some(state) if state == "unverified" => {
            let why = marker["why"].as_str().unwrap_or("reason unavailable");
            format!("coverage unread — {why}")
        }
        Some(_) => "coverage record is unreadable".to_string(),
    };
    format!("    {id} {title} — parent {parent} {closing} at {at} · {coverage}")
}

async fn unanswered_bundle_members(
    fetch: impl AsyncFn(&str) -> Result<Option<Value>>,
) -> Result<Vec<String>> {
    use boss_jobs::item_bundle::PARENT_CLOSED_UNANSWERED;
    let mut lines = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected = None;
    loop {
        let offset = lines.len();
        let limit = crate::train::PAGE_LIMIT;
        let body = fetch(&format!("/api/jobs?kind=backlog-item&status=open&metadata_has={PARENT_CLOSED_UNANSWERED}&pick={PARENT_CLOSED_UNANSWERED}&limit={limit}&offset={offset}"))
        .await?
        .ok_or_else(|| anyhow::anyhow!("unanswered bundle member listing returned no body"))?;
        let total = crate::train::list_total(&body)?;
        let page = rows(Some(body))?;
        if expected.is_some_and(|expected| expected != total)
            || total
                .checked_sub(offset)
                .map(|remaining| remaining.min(limit))
                != Some(page.len())
        {
            anyhow::bail!("unanswered bundle member listing changed or was truncated");
        }
        expected = Some(total);
        for row in &page {
            let id = row["id"]
                .as_str()
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .ok_or_else(|| anyhow::anyhow!("unanswered bundle member row has no valid id"))?;
            let valid = row["kind"] == "backlog-item"
                && row["status"] == "open"
                && row["picked"].get(PARENT_CLOSED_UNANSWERED).is_some()
                && ids.insert(id.to_owned());
            if !valid {
                anyhow::bail!(
                    "unanswered bundle member listing returned a repeated or unfiltered row"
                );
            }
            lines.push(unanswered_bundle_line(row, id));
        }
        if lines.len() == total {
            return Ok(lines);
        }
    }
}

/// Cars HELD on the dock, each with the reason an operator wrote —
/// `(branch, reason)`, branch-sorted.
///
/// A held car is parked at the dock and cannot board: `metadata.hold` on
/// its review step says "this is gated green and still must not ride
/// yet". The loading-dock station row knows that now (36c3d4ca), which
/// means the queue lens stops LISTING it — so the DOCK section below,
/// which reads that lens, would show a shrinking dock and name nothing
/// about the cars still standing on it. `boss orient` is the verb a
/// session runs before it does anything else; a car that disappears from
/// it is a car the next session rebuilds blind.
///
/// TWO SHARED DEFINITIONS, no third. "Still at the dock" is
/// `boss_jobs::car::is_parked` — the predicate `boss park`, the auto-park
/// handler and the conductor's own dock count already share — plus the
/// `status=open` filter that predicate deliberately leaves to its callers.
/// "Is there a hold" is `boss_jobs::stranded::marked`, where `null`,
/// `false` and `""` are NO marker: a released hold boards again, and a
/// `truthy`/`is_some` reading of it would strand the car here forever.
/// Read off the car packets orient has already fetched — no second read.
///
/// AND A RED DOCK RE-GATE (backlog 2fccbfd6). On 2026-09-27 this verb
/// printed "every car on the dock can board" while three cars had stood
/// for hours on red re-gates the conductor held them on. The red rides
/// the car's re-gate stamp now, and is read here through the one reader
/// the yard uses too (`boss_jobs::dock_red`); an operator's hold wins the
/// line when both are true, as it does in the yard.
fn held_dock_cars(
    cars: &[Value],
    release_phase: &[boss_jobs::yard::DockReleaseRow],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = cars
        .iter()
        .flat_map(|c| {
            let hold = dock_hold(c);
            // A phased car can carry both reasons. During version skew, keep
            // each fallback until the shared row shows that same reason.
            let red = hold.as_ref().and_then(|hold| {
                boss_jobs::car_release::release_phase(c)?;
                dock_regate_red(c).filter(|red| red != hold)
            });
            hold.into_iter().chain(red).filter_map(move |reason| {
                let shown_on_release = release_phase.iter().any(|row| {
                    c["id"].as_str() == Some(row.car.id.as_str()) && row.reasons.contains(&reason)
                });
                (!shown_on_release).then(|| (md_str(c, "branch").to_string(), reason))
            })
        })
        .collect();
    out.sort();
    out
}

/// Why one car is held on the dock, or `None` when it is not on the dock
/// or nothing holds it — the reading [`held_dock_cars`] lists and
/// [`carried_items`] names an item's car by (backlog e7f3ed8c), one
/// predicate for both.
fn dock_hold(c: &Value) -> Option<String> {
    if c.get("status").and_then(Value::as_str) != Some("open") || !boss_jobs::car::is_parked(c) {
        return None;
    }
    boss_jobs::yard::dock_review_hold(c).or_else(|| dock_regate_red(c))
}

fn dock_regate_red(c: &Value) -> Option<String> {
    c.get("metadata")
        .and_then(boss_jobs::dock_red::regate_red)
        .map(|r| r.reason())
}

/// How many consecutive boardings must have refused a car before this
/// verb calls it troubled.
///
/// A SKIP IS ROUTINE AND MUST NOT PRINT (backlog 94896e74). Measured
/// 2026-09-22: 52 of 132 trains (39%) carried a skipped branch and
/// departed anyway, and one branch was skipped 23 consecutive times and
/// landed fine. A line on every skip is a line on a normal occurrence,
/// which is how a surface becomes noise and then becomes unread. Five
/// consecutive refusals is hours of a car not landing while trains keep
/// leaving without it — the repetition the packet is about, not the
/// event.
const TROUBLED_SKIPS: u64 = 5;

/// Cars standing on the dock that boarding has refused over and over —
/// branch, how many consecutive windows refused it, and the reason the
/// last one gave.
///
/// The conductor has always recorded both facts ON the car
/// (`skip_reason`, and `skips` since 94896e74) and cleared them the
/// moment it boards, so this is a read of the packets orient has
/// already fetched — no second call, no copy of the conductor's
/// judgement. Deepest first: the car nobody can land is the one the
/// operator is deciding about.
fn troubled_dock_cars(cars: &[Value]) -> Vec<(String, u64, String)> {
    let mut out: Vec<(String, u64, String)> = cars
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|c| boss_jobs::car::is_parked(c))
        .filter_map(|c| {
            let skips = c
                .get("metadata")
                .and_then(|m| m.get(boss_jobs::car::SKIPS))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            (skips >= TROUBLED_SKIPS).then(|| {
                let reason = md_str(c, "skip_reason");
                let reason = if reason.is_empty() {
                    "no reason recorded".to_string()
                } else {
                    reason.to_string()
                };
                (md_str(c, "branch").to_string(), skips, reason)
            })
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Cars the DOCK has held through train after train — branch, how many
/// consecutive departures left it, and the reason the last hold gave.
///
/// A SECOND COUNTER, A SECOND THRESHOLD, AND ONE DEFINITION OF IT (backlog
/// 7919fdcc, item 10). `skips` counts assembly's conflicts, which 39% of
/// trains carry, so [`TROUBLED_SKIPS`] is five; `left_behind_trains`
/// counts the dock's own holds — a red or in-flight re-gate, a stale
/// receipt, a missing branch — and the conductor files an urgent alarm at
/// `LEFT_BEHIND_ALARM_TRAINS`. They are two facts, so two numbers; what
/// must not be two is the second one. Until 2026-09-28 no read an
/// operator runs carried that streak at all, so a car could have its
/// alarm open while this verb said nothing about it. The threshold is the
/// conductor's own constant, and a test holds this list to its alarm
/// predicate (`left_behind_alarm_due`).
fn left_behind_dock_cars(cars: &[Value]) -> Vec<(String, u64, String)> {
    let mut out: Vec<(String, u64, String)> = cars
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|c| boss_jobs::car::is_parked(c))
        .filter_map(|c| {
            let trains = c
                .pointer(&format!("/metadata/{}", boss_jobs::car::LEFT_BEHIND_TRAINS))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            (trains >= crate::train::LEFT_BEHIND_ALARM_TRAINS).then(|| {
                let reason = md_str(c, "skip_reason");
                let reason = if reason.is_empty() {
                    "no reason recorded".to_string()
                } else {
                    reason.to_string()
                };
                (md_str(c, "branch").to_string(), trains, reason)
            })
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Pairs of dock cars that cannot BOTH board — `(branch, branch, files)`,
/// each pair once, branch-sorted.
///
/// THE CHECK EXISTED; THE READER DID NOT (backlog 5c567c27). On
/// 2026-09-20 three cars, each told to stay additive and each green
/// alone, could not board together — two touched WorldMap.svelte — and
/// the pipeline stopped for nine and a half hours with a full dock. The
/// packet asked for a dock-time check naming the pair when the second car
/// parks. The conductor has computed exactly that on every reconcile tick
/// since 12a25f3e (`preview_dock`: pairwise `git merge-tree` across the
/// parked set, onto each car's `metadata.merge_preview.conflicts_with`)
/// and nothing read it. A check nobody reads is a check that is not
/// running, so this is the read — of the packets orient has already
/// fetched, no second call and no copy of the conductor's judgement.
///
/// ONE TICK, BOTH AT THE DOCK. The preview is rewritten only for cars
/// still parked-ready, so a car that boarded or is held keeps the
/// preview of the dock it last saw (measured 2026-09-23: five cars
/// stamped 09:50 still named a branch whose 10:10 preview no longer named
/// them). Two previews pair only when both cars are open and parked
/// (`boss_jobs::car::is_parked`, the dock's shared predicate) and both
/// were measured over the SAME `anchored.parked_set` — one measurement,
/// stale-not-wrong the moment either input moves — and each against the
/// head its car still carries ([`preview_heads`], backlog 43a7fc47: the
/// set moves only when the conductor next measures, so a rerailed car
/// passed the set check for up to a tick).
fn unboardable_pairs(cars: &[Value]) -> Vec<(String, String, Vec<String>)> {
    let set_of = |c: &Value| {
        c.pointer("/metadata/merge_preview/anchored/parked_set")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let dock: std::collections::BTreeMap<String, (String, &Value)> = cars
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|c| boss_jobs::car::is_parked(c))
        .filter(|c| preview_heads(c).2)
        .filter_map(|c| Some((md_str(c, "branch").to_string(), (set_of(c)?, c))))
        .collect();
    let mut out: Vec<(String, String, Vec<String>)> = dock
        .iter()
        .flat_map(|(branch, (set, c))| {
            c.pointer("/metadata/merge_preview/conflicts_with")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(move |e| {
                    let other = e.get("branch").and_then(Value::as_str)?;
                    let files: Vec<String> = e
                        .get("files")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    (branch.as_str() < other).then(|| (branch.clone(), other.to_string(), files))
                })
                .filter(|(_, other, _)| dock.get(other).is_some_and(|(s, _)| s == set))
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out
}

/// The head a dock car's preview was measured against, the head the
/// car's receipt vouches for now, and whether they are the same head —
/// `(measured, carries, same)`, both heads in full.
///
/// A VERDICT IS ABOUT A HEAD (backlog 43a7fc47). `boss rerail --finish`
/// repoints a car to a new head at once; the conductor rewrites its
/// preview only on its next tick. Measured 2026-09-27: a car repointed at
/// ~20:51Z to a head that merges clean was named under CONFLICTS WITH
/// MAIN at 20:57Z off a preview computed at 20:50:27Z against the head it
/// had left, and the operator re-planned around it; at 22:58Z a second
/// car cost a needless rerail the same way. The parked-set anchor could
/// not catch it — every car still carried the previous tick's set — so
/// the preview now names the head it measured (`anchored.head`,
/// `dock_preview::preview_payload`) and a reader compares it with the
/// receipt's. A preview naming no head (written before that) or a car
/// whose receipt names none cannot be matched, and is not the same.
fn preview_heads(c: &Value) -> (Option<String>, Option<String>, bool) {
    let measured = c
        .pointer("/metadata/merge_preview/anchored/head")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let carries = crate::receipt::select_receipt(c)
        .as_ref()
        .and_then(|r| r.get("head"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let same = match (&measured, &carries) {
        // Either side may be abbreviated; seven characters is git's own
        // floor for an unambiguous short sha.
        (Some(m), Some(h)) => m.len().min(h.len()) >= 7 && (m.starts_with(h) || h.starts_with(m)),
        _ => false,
    };
    (measured, carries, same)
}

/// One dock car whose preview says it no longer merges onto main.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MainConflict {
    pub branch: String,
    /// The conflicted paths, as merge-tree named them.
    pub files: Vec<String>,
    /// The main the verdict was measured against, short.
    pub main: String,
    /// The forge main observed by this orient read, short.
    pub observed_main: Option<String>,
    /// The car head the verdict was measured against, short; `None`
    /// when the preview names none.
    pub measured: Option<String>,
    /// The head the car's receipt vouches for now, short.
    pub carries: Option<String>,
    /// When the conductor measured it, as stamped.
    pub checked_at: String,
    /// Both the car head and forge main still match the measurement.
    pub current: bool,
}

/// `checked_at` as an age at `now` — "N min ago" — or the stamp itself
/// when it does not parse (an age cannot be invented).
fn minutes_ago(checked_at: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    match chrono::DateTime::parse_from_rfc3339(checked_at) {
        Ok(t) => format!(
            "{} min ago",
            (now - t.with_timezone(&chrono::Utc)).num_minutes().max(0)
        ),
        Err(_) => format!("at {checked_at}"),
    }
}

/// The row CONFLICTS WITH MAIN prints for one car: the verdict with the
/// head, main and age it was measured at. A stale row shows the measured
/// and observed heads without offering its old file list for a repair.
pub(crate) fn main_conflict_line(c: &MainConflict, now: chrono::DateTime<chrono::Utc>) -> String {
    let age = minutes_ago(&c.checked_at, now);
    let head = |h: &Option<String>, none: &str| h.clone().unwrap_or_else(|| none.to_string());
    if c.current {
        format!(
            "    {}  —  {}  (head {} onto main@{}, checked {age})",
            c.branch,
            c.files.join(", "),
            head(&c.measured, "?"),
            c.main,
        )
    } else {
        format!(
            "    {}  —  preview stale (computed against {} onto main@{}, {age}; \
             the car now carries {}, observed main {}) — await a current preview",
            c.branch,
            head(&c.measured, "a head it did not record"),
            c.main,
            head(&c.carries, "a head its receipt does not name"),
            c.observed_main
                .as_ref()
                .map(|main| format!("main@{main}"))
                .unwrap_or_else(|| "unavailable".to_string()),
        )
    }
}

/// Dock cars that no longer merge onto main, branch-sorted — each with
/// the head, main and time the verdict was measured at. Current repair
/// evidence requires both the car's carried head and the observed forge
/// main to match their measurement anchors.
///
/// THE OTHER HALF OF THE SAME PREVIEW (backlog 20d0d717). `preview_dock`
/// writes `merge_preview.vs_main` beside `conflicts_with` on every tick,
/// and after 5c567c27 gave the pairs a reader this half still had none:
/// on 2026-09-23 car 5fba0bda carried `vs_main.clean=false` while this
/// verb called it only FRESHNESS-stale — behind main, which a re-gate
/// answers, rather than conflicting with it, which only a rerail does.
///
/// THE PAIRS' DISCIPLINE, FOR ONE CAR. A verdict is read only off an
/// open, parked car whose preview was measured over the dock's CURRENT
/// parked set — the set of the newest preview on the dock, because a
/// change of set rewrites every parked-ready car's preview in one tick.
/// A car carrying an older set was not in the last measurement (held,
/// or left and back), so its verdict is stale, not wrong, and unread.
fn conflicts_with_main(cars: &[Value], current_main: Option<&str>) -> Vec<MainConflict> {
    let preview = |c: &Value, key: &str| {
        c.pointer(&format!("/metadata/merge_preview/{key}"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let dock: Vec<&Value> = cars
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|c| boss_jobs::car::is_parked(c))
        .collect();
    let Some(current) = dock
        .iter()
        .filter_map(|c| {
            Some((
                preview(c, "checked_at")?,
                preview(c, "anchored/parked_set")?,
            ))
        })
        .max()
        .map(|(_, set)| set)
    else {
        return Vec::new();
    };
    let short = |s: String| s.chars().take(8).collect::<String>();
    let mut out: Vec<MainConflict> = dock
        .iter()
        .filter(|c| preview(c, "anchored/parked_set").as_ref() == Some(&current))
        .filter(|c| {
            c.pointer("/metadata/merge_preview/vs_main/clean")
                .and_then(Value::as_bool)
                == Some(false)
        })
        .map(|c| {
            let files = c
                .pointer("/metadata/merge_preview/vs_main/files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            let (measured, carries, same) = preview_heads(c);
            let measured_main = preview(c, "anchored/main");
            let main_matches = current_main
                .zip(measured_main.as_deref())
                .is_some_and(|(observed, measured)| observed == measured);
            MainConflict {
                branch: md_str(c, "branch").to_string(),
                files,
                main: short(measured_main.unwrap_or_else(|| "?".to_string())),
                observed_main: current_main.map(str::to_string).map(short),
                measured: measured.map(short),
                carries: carries.map(short),
                checked_at: preview(c, "checked_at").unwrap_or_default(),
                current: same && main_matches,
            }
        })
        .collect();
    out.sort_by(|a, b| a.branch.cmp(&b.branch));
    out
}

fn witnessed_dock_replay_conflicts<'a>(
    cars: &'a [Value],
    forge_heads: &BTreeMap<&str, &str>,
) -> Vec<(&'a Value, String)> {
    let mut lines: Vec<_> = cars
        .iter()
        .filter_map(|car| {
            let conflict = crate::train::dock_regate::current_replay_conflict(car, forge_heads)?;
            let branch = md_str(car, "branch");
            Some((
                car,
                format!(
                    "    {branch}  —  head {} onto main@{}",
                    &conflict.head[..8],
                    &conflict.main[..8],
                ),
            ))
        })
        .collect();
    lines.sort_unstable_by(|(_, left), (_, right)| left.cmp(right));
    lines
}

// A job event can carry a whole receipt. Bound this optional
// diagnostic by both cars and rows, even with --all.
const DOCK_REPLAY_AUDIT_CARS: usize = 4;
const DOCK_REPLAY_AUDIT_ROWS: usize = 12;
const DOCK_REPLAY_AUDIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

async fn dock_replay_stamp_event(
    car: &Value,
    forge_heads: &BTreeMap<&str, &str>,
    fetch: impl AsyncFn(&str) -> Result<Option<Value>>,
) -> Result<ReplayStampAttribution, &'static str> {
    let id = car
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or("invalid car ID")?;
    let path = format!("/api/jobs/{id}/events?limit={DOCK_REPLAY_AUDIT_ROWS}");
    let response = tokio::time::timeout(DOCK_REPLAY_AUDIT_TIMEOUT, fetch(&path))
        .await
        .map_err(|_| "read timed out")?
        .map_err(|_| "request failed")?
        .ok_or("no response body")?;
    let events = response
        .get("data")
        .and_then(Value::as_array)
        .ok_or("response has no audit row list")?;
    if events.len() > DOCK_REPLAY_AUDIT_ROWS {
        return Err("response exceeded the row limit");
    }
    Ok(crate::train::dock_regate::conductor_replay_conflict_event(
        car,
        forge_heads,
        events,
    ))
}

fn dock_replay_stamp_diagnostic(
    lookup: Option<&Result<ReplayStampAttribution, &'static str>>,
) -> String {
    match lookup {
        Some(Ok(ReplayStampAttribution::Conductor(event))) => {
            format!("conductor stamp event {event}")
        }
        Some(Ok(ReplayStampAttribution::OtherWriter { actor, event })) => {
            format!("stamp written by {actor:?} in event {event}")
        }
        Some(Ok(ReplayStampAttribution::SameHeadsRestamp)) => {
            "same-head restamp, original writer unverified".into()
        }
        Some(Ok(ReplayStampAttribution::MissingPredecessor)) => format!(
            "audit window (up to {DOCK_REPLAY_AUDIT_ROWS} rows) has no snapshot before the stamp"
        ),
        Some(Ok(ReplayStampAttribution::InconclusiveHistory)) => {
            "audit history does not establish the stamp writer".into()
        }
        Some(Err(reason)) => format!("stamp audit unavailable ({reason})"),
        None => "stamp audit skipped (car lookup limit)".into(),
    }
}

/// The two gate-run reads behind the STRANDED and HELD GREENS lanes,
/// composed here so the test that pins their shape reads the strings
/// the server will.
///
/// A held green is read BY THE HOLD (`metadata_has=hold`, the
/// `metadata ? $n` door), never by its place in a recency page: it is
/// the one state that exists to be seen until a person releases it, and
/// it stays exactly as long as the hold does. On 2026-09-15 the dev-pod
/// car (gate-run 3164b0d5, green on `--hold` since 17:56Z the day
/// before) had 80 gate-runs open behind it and this verb read the newest
/// 60 — the held green was on the record and on no surface (backlog
/// 2fa96d34). The stranded read is windowed in DAYS (`closed_within`,
/// the boards' retention field) for the same reason a count is not a
/// filter; measured 2026-09-15, a week is 415 gate-runs and 4.3 MB, read
/// in 0.2 s. Both pages are bounded by the server's ceiling and judged
/// against `total` — see [`cut_note`].
pub(crate) const GATE_RUN_PAGE: i64 = 1000;
pub(crate) fn held_gate_runs_query() -> String {
    format!("/api/jobs?kind=gate-run&metadata_has=hold&full=true&limit={GATE_RUN_PAGE}")
}
/// The week the stranded read is windowed in — and the week the FLAKES
/// line counts over, since it reads the same page (one query, one
/// window, one number in both sentences).
pub(crate) const GATE_RUN_WINDOW_DAYS: i64 = 7;
pub(crate) fn stranded_gate_runs_query() -> String {
    format!(
        "/api/jobs?kind=gate-run&closed_within={GATE_RUN_WINDOW_DAYS}&full=true&limit={GATE_RUN_PAGE}"
    )
}

/// The FLAKES section: how many times each check went red then green
/// at one head this week, read off gate-runs the green stamped
/// `flake_of` (`boss_jobs::flake`, backlog 36cc4913) — and under it the
/// dock's red-then-green across a main move, which that relation cannot
/// see ([`rebased_flakes`], 4d928d0a). One line each either way — the
/// count is the point, and a zero is a stated zero.
pub(crate) fn flakes_line(gate_runs: &[Value]) -> String {
    format!(
        "\n  {}\n{}",
        boss_jobs::flake::line(&boss_jobs::flake::tally(gate_runs), GATE_RUN_WINDOW_DAYS),
        rebased_flakes_line(&rebased_flakes(gate_runs), GATE_RUN_WINDOW_DAYS)
    )
}

/// The checks that went red on a dock re-gate of a car and green on the
/// dock's NEXT re-gate of the same car on the same branch, at a new
/// head, over the week's gate-runs — by check.
///
/// THE SAME-HEAD RELATION CANNOT SEE THE DOCK'S RETRY (backlog 4d928d0a,
/// part 2). The dock replays a parked car onto each main that moves into
/// its files (`train/dock_regate.rs`), so its retry after a red is at a
/// NEW head and never carries `flake_of`: on 2026-09-27 dock re-gate
/// 7b2acdc4 went red on web-suite at one spec the car does not touch, the
/// re-gate at the next main was green, and FLAKES counted nothing. Two
/// dock re-gates of one car on one branch are the same parked change —
/// a parked car is frozen, and a rerail moves it to a new branch —
/// replayed onto two mains, so red then green between them is one of two
/// things this read cannot tell apart: a flake, or main's own fix. It is
/// counted apart from the same-head line for that reason, and a refusal
/// (it judged nothing), a green that is not the dock's, a pair with any
/// other gate of the branch between them (the author may have changed
/// the car) and a same-head flake (counted above) are not.
pub(crate) fn rebased_flakes(gate_runs: &[Value]) -> BTreeMap<String, usize> {
    use boss_jobs::flake;
    let md = |r: &Value, k: &str| {
        r.pointer(&format!("/metadata/{k}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    // Every closed run of a branch, oldest first — the builder's too, so
    // a builder's gate BETWEEN two dock re-gates breaks the pair: the
    // change may have moved there. A measurement is no gate of the change.
    let mut by_branch: BTreeMap<String, Vec<(String, &Value)>> = BTreeMap::new();
    for r in gate_runs
        .iter()
        .filter(|r| r.get("status").and_then(Value::as_str) == Some("closed"))
        .filter(|r| !boss_jobs::stranded::is_measurement(&r["metadata"]))
    {
        let Some(branch) = md(r, "branch") else {
            continue;
        };
        let at = md(r, "opened_at")
            .or_else(|| {
                r.get("opened_on")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        by_branch.entry(branch).or_default().push((at, r));
    }
    let mut out = BTreeMap::new();
    for runs in by_branch.values_mut() {
        runs.sort_by(|a, b| a.0.cmp(&b.0));
        for pair in runs.windows(2) {
            let (red, green) = (pair[0].1, pair[1].1);
            let car = md(red, "dock_regate/car");
            if car.is_none() || car != md(green, "dock_regate/car") {
                continue;
            }
            let receipt = flake::receipt(red);
            let red_counts = matches!(flake::verdict(red), Some("failed" | "lost"))
                && receipt
                    .as_ref()
                    .and_then(|r| r.get("verdict"))
                    .and_then(Value::as_str)
                    != Some(flake::REFUSED);
            if !red_counts
                || flake::verdict(green) != Some("green")
                || md(green, flake::FLAKE_OF).is_some()
                || md(red, "sha") == md(green, "sha")
            {
                continue;
            }
            let checks = receipt
                .as_ref()
                .and_then(flake::failing_checks)
                .unwrap_or_default();
            if checks.is_empty() {
                *out.entry(flake::NO_CHECK_NAMED.to_string()).or_insert(0) += 1;
            }
            for c in checks {
                *out.entry(c).or_insert(0) += 1;
            }
        }
    }
    out
}

/// The line under FLAKES for [`rebased_flakes`], one line either way —
/// most flaky first, or a stated none.
pub(crate) fn rebased_flakes_line(tally: &BTreeMap<String, usize>, days: i64) -> String {
    if tally.is_empty() {
        return format!(
            "    FLAKES AT A NEW HEAD — none: no dock re-gate went red then green at the next \
             main in the last {days} days"
        );
    }
    let mut rows: Vec<(&String, &usize)> = tally.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let listed: Vec<String> = rows.iter().map(|(c, n)| format!("{c}: {n}")).collect();
    format!(
        "    FLAKES AT A NEW HEAD — {} check(s) red then green when the dock re-gated the same \
         car onto the next main in the last {days} days (a flake or main's own fix; the car's \
         change did not move): {}",
        tally.len(),
        listed.join(", ")
    )
}

/// `Some("<read> of <total>")` when the record held more rows than the
/// page — the note a lane prints so an empty lane never reads as a fact
/// about the whole record. `None` with no `total`: absence is not a
/// claim either way.
pub(crate) fn cut_note(total: Option<i64>, read: usize) -> Option<String> {
    let total = total?;
    (total > read as i64).then(|| format!("{read} of {total}"))
}

/// Green gate-runs no car claims WITH a hold — `(branch, reason)`,
/// branch-sorted and de-duped. The other half of the stranded predicate
/// (one definition, `boss_jobs::stranded::unparked_green`, through the
/// census's JSON adapter): a stranded green was forgotten, a held green
/// is deliberately waiting, and a lane that shows only the first makes
/// the second invisible.
fn held_greens(gate_runs: &[Value], car_branches: &BTreeSet<String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = crate::census::unparked_greens(gate_runs, car_branches)
        .into_iter()
        .filter_map(|u| Some((u.branch, u.hold?)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The lines naming every queued gate-run NO PROCESS HOLDS — empty when
/// there are none.
///
/// A TROUBLED PACKET MUST LOOK TROUBLED (CLAUDE.md §Diagnosis; 76d41004).
/// This verb used to list every queued run in one lane as "since
/// `<stamp>`", so a run whose waiter had been dead for ten minutes —
/// with no Job, and nothing left that would ever launch it — rendered
/// exactly like a run two minutes from its slot. Measured 2026-09-10
/// 22:41–22:51Z; the yard's queued lane still reads the same way.
///
/// Each line carries what the operator's next move needs: the branch,
/// the packet, how long nobody has held it, whether a car is owed, and
/// the verb that recovers it. A re-gate REUSES the open packet
/// (`reusable_packet`), but what it submits is this command's own car
/// text and nothing the packet had saved (`gate::submitted_park`). So
/// where a car is owed the recovery asks for that text again and names
/// where it is still readable (backlog 94b19ac0): this is advice a tired
/// operator will follow verbatim, and the bare verb filed no car.
///
/// IT CARRIES `--rebase`, AND A LANDED PLACE GETS NO RECOVERY AT ALL
/// (backlog e9cdd83f, 2026-09-24). The bare verb this line printed was
/// refused for its base — the waiters had died before train #601 moved
/// main — and the hand rebase that followed moved the head, so the next
/// `boss gate` matched no packet and filed two NEW gate-runs with no
/// intent. `--rebase` replays inside the verb after the packet is
/// matched. And orient went on advising a re-gate of both after their
/// branches had landed, which with park intent is the twin-car trap:
/// `landed` names, by packet, the places whose work main already holds
/// ([`superseded_by_main`]), and each is reported as superseded, with
/// what closes it and no verb to run.
///
/// AND A VOUCHED PLACE IS WITHDRAWN, ASKED FIRST (backlog b1c82a82).
/// `vouched` names, by packet, the places whose head a car already
/// carries with a current green (`gate::vouching_car`, the twin-car
/// guard's own question). On 2026-09-28 this line printed the recovery
/// for gate-run 8c2f644a and `boss gate` refused it for exactly that
/// reason; such a place gets the withdraw door instead, and the settle
/// that withdraws it on its own (8d7d0a2b).
fn unsubmitted_filing_report(run: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let packet = run.get("id")?.as_str()?;
    let line = crate::gate::unsubmitted_filing_line(run, packet, now)?;
    Some(format!("    {}  {line}", md_str(run, "branch")))
}

fn abandoned_report(
    places: &[AbandonedPlace],
    landed: &BTreeMap<String, String>,
    vouched: &BTreeMap<String, crate::gate::Vouch>,
) -> Vec<String> {
    if places.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!(
        "\n  ABANDONED IN THE QUEUE — {} legacy queued gate-run(s) NO PROCESS HOLDS. A queued \
         run is launched by the `--wait` process holding its place, so a waiter that \
         died leaves an open packet with no Job and nothing to start it (76d41004):",
        places.len()
    )];
    for p in places {
        let idle = match p.idle_secs {
            Some(secs) => format!("idle {}m", secs / 60),
            // Never an invented age: a place whose stamps do not parse
            // cannot be ordered by the queue either, which is itself why
            // it is stranded.
            None => format!("idle unknown — an unreadable queued_at ({})", p.queued_at),
        };
        let owed = if p.owed_car.is_some() {
            "  (park intent stamped — a car is owed on green)"
        } else {
            ""
        };
        let branch = if p.branch.is_empty() {
            "(no branch recorded)"
        } else {
            &p.branch
        };
        out.push(format!(
            "    {branch}  packet {}  {idle}{owed}",
            &p.packet[..8.min(p.packet.len())],
        ));
        if let Some(v) = vouched.get(&p.packet) {
            out.push(format!(
                "      ALREADY CARRIED — car {} ({}) holds a CURRENT green for this head, so a \
                 re-gate is refused as a twin and nothing is owed. Withdraw it: boss gate \
                 --withdraw {}  — or leave it: the conductor withdraws it itself once nothing \
                 has held it for {} min.",
                &v.car[..8.min(v.car.len())],
                v.where_it_is,
                &p.packet[..8.min(p.packet.len())],
                crate::train::ORPHAN_GATE_RUN_MINUTES
            ));
        } else if let Some(how) = landed.get(&p.packet) {
            // Closed by the conductor's orphan settle: no gate Job carries
            // it and nothing has held it for the window (backlog
            // 137c176d). Both of 2026-09-24's waited for the three-hour
            // clock instead (as lost, 04:30Z). Named, not run: this verb
            // is read-only.
            out.push(format!(
                "      LANDED — {how}: superseded, nothing to recover. Do not re-gate it \
                 (with park intent that files a twin car); the conductor settles the packet \
                 as lost once no gate Job carries it and nothing has held it for {} min.",
                crate::train::ORPHAN_GATE_RUN_MINUTES
            ));
        } else if !p.branch.is_empty() {
            let restate = p.owed_car.as_ref().map_or_else(String::new, |flags| {
                format!(
                    " {flags} --park-file <file>  — state the car again: a gate submits only \
                     what its command states, and deletes what this packet saved. The flags are \
                     the saved ones; put its text in the file (read it first: boss-api GET \
                     /api/jobs/{})",
                    p.packet
                )
            });
            out.push(format!(
                "      recover: boss gate {} --wait --rebase{restate}  — reuses this packet; \
                 --rebase replays onto origin/main INSIDE the verb, after the packet is \
                 matched on the head it queued at (a hand rebase first moves the head and \
                 files a new packet)",
                p.branch
            ));
        }
    }
    out
}

/// PURE: has main already taken the work an abandoned place queued?
/// The `how` of the landing when it has, `None` otherwise.
///
/// `verdict_for` is `boss merged`'s rules applied to one target (the
/// adapter in [`run`] is `merged::verdict(&merged::observe(..))`), and
/// the words are `gate::landing`'s — the one tested merged-check and the
/// one phrasing, called rather than re-derived (26b3d203). Asked of the
/// QUEUED head first, because a train deletes the branches it lands and
/// a deleted branch reads Unknown by name; then of the branch, because a
/// head that moved on and landed supersedes the one queued. Only a
/// Merged answer supersedes — Unknown is "could not tell", never "no",
/// and leaves the recovery in place, where `boss gate`'s own landed
/// guard still stands between it and a twin.
fn superseded_by_main(
    place: &AbandonedPlace,
    verdict_for: impl Fn(&str) -> crate::merged::Verdict,
) -> Option<String> {
    // `origin/<branch>` is what `resolve_sha` records when the forge did
    // not answer — a name, not a head, so it is not asked about.
    let head =
        (!place.sha.is_empty() && !place.sha.starts_with("origin/")).then_some(place.sha.as_str());
    let branch = (!place.branch.is_empty()).then_some(place.branch.as_str());
    head.into_iter().chain(branch).find_map(|target| {
        crate::gate::landing(&verdict_for(target), &[], &place.branch, &place.sha).map(|l| l.how)
    })
}

fn bases_behind(checks: &[(String, Option<i32>)]) -> Vec<&str> {
    checks
        .iter()
        .filter(|(_, code)| {
            crate::freshness::base_from_is_ancestor_code(*code) == crate::freshness::Base::Behind
        })
        .map(|(b, _)| b.as_str())
        .collect()
}

/// How many orphans the default listing shows before it says "…and N
/// more". A bound, not a filter: the count above it is always the whole
/// set, and the tail line names the flag that shows the rest.
pub(crate) const ORPHANS_SHOWN: usize = 12;

/// How many owed landed reviews the default listing shows, oldest first
/// — the same bound-not-filter shape: the heading counts the whole
/// station, and the tail names `--all` (backlog c851ed24).
pub(crate) const LANDED_REVIEWS_SHOWN: usize = 12;

const OPEN_FLAGS_SHOWN: usize = 12;

/// The flags read applies the caller's job-read scope and sorts by the
/// time each flag was raised. Show the job and age without copying the
/// question, context or proposed decision into the terminal.
fn open_flag_lines(body: &Value, now: chrono::DateTime<chrono::Utc>, all: bool) -> Vec<String> {
    let unread = "  OPEN FLAGS — unread: incomplete open flag list";
    let Some(rows) = body["flags"].as_array() else {
        return vec![unread.into()];
    };
    if body["open_only"].as_bool() != Some(true)
        || body["count"].as_u64() != Some(rows.len() as u64)
        || !body["unreadable_jobs"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return vec![unread.into()];
    }
    if rows.is_empty() {
        return vec!["  OPEN FLAGS — none".into()];
    }
    let mut lines = vec![format!("  OPEN FLAGS — {} awaiting a decision", rows.len())];
    let shown = if all { rows.len() } else { OPEN_FLAGS_SHOWN };
    for row in rows.iter().take(shown) {
        let id = row["job_id"]
            .as_str()
            .and_then(|value| uuid::Uuid::parse_str(value).ok());
        let Some(id) = id.filter(|_| row["open"].as_bool() == Some(true)) else {
            return vec![unread.into()];
        };
        let title = clipped(row["job_title"].as_str().unwrap_or("Untitled job"));
        let age = row["flag"]["at"]
            .as_str()
            .and_then(|at| boss_jobs::flag_desk::age_seconds(at, now))
            .map(|seconds| crate::top_board::span(seconds / 60))
            .unwrap_or_else(|| "age unknown".into());
        lines.push(format!("    {:.8}  {title} · {age}", id.to_string()));
    }
    if rows.len() > shown {
        lines.push(format!(
            "    …and {} more — boss orient --all",
            rows.len() - shown
        ));
    }
    lines
}

#[cfg(test)]
mod open_flag_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_flags_show_job_and_age_from_the_flag_timestamp() {
        let now = "2026-12-14T04:00:00Z".parse().unwrap();
        let payload = json!({
            "open_only": true, "count": 2, "unreadable_jobs": [],
            "flags": [
                {"job_id": "aabbccdd-eeff-4000-8000-001122334455",
                 "job_title": "A decision about the proposal", "open": true,
                 "flag": {"at": "2026-12-14T02:35:00Z"}},
                {"job_id": "11223344-5566-4000-8000-001122334455",
                 "job_title": "Unknown age", "open": true,
                 "flag": {"at": "unreadable"}}
            ]
        });
        assert_eq!(
            open_flag_lines(&payload, now, true),
            [
                "  OPEN FLAGS — 2 awaiting a decision",
                "    aabbccdd  A decision about the proposal · 1h25m",
                "    11223344  Unknown age · age unknown",
            ]
        );
    }

    #[test]
    fn unconfirmed_flag_reads_do_not_display_an_empty_list() {
        let now = chrono::Utc::now();
        for payload in [
            json!({}),
            json!({"open_only": false, "count": 0, "flags": [], "unreadable_jobs": []}),
            json!({"open_only": true, "count": 1, "flags": [], "unreadable_jobs": []}),
            json!({"open_only": true, "count": 0, "flags": [], "unreadable_jobs": ["aabbccdd"]}),
        ] {
            assert!(open_flag_lines(&payload, now, false)[0].contains("unread"));
        }
        let empty = json!({"open_only": true, "count": 0, "flags": [], "unreadable_jobs": []});
        assert_eq!(open_flag_lines(&empty, now, false), ["  OPEN FLAGS — none"]);
    }
}

/// Where a landed, unproven car stands — `boss_jobs::regions::ShedPlace`,
/// the ONE classification the yard's regions read and this verb share
/// (design 0524fc95). Until 2026-09-19 it lived here alone; the read
/// that bubbles the shed's state up to the map needed the same rule,
/// and a second copy would have been the drift the design exists to
/// end (CLAUDE.md §9a).
pub(crate) use boss_jobs::regions::ShedPlace as Shed;

pub(crate) fn shed_place(car: &Value) -> Shed {
    boss_jobs::regions::shed_place(car.get("metadata").unwrap_or(&Value::Null))
}

/// One terminal line's worth of a probe verdict or an event's prose.
/// The full text rides the packet and the yard shows it; here the
/// reader wants the first clause, not the paragraph (a 600-character
/// `why` was the first live line).
pub(crate) const SHED_TEXT_CHARS: usize = 160;

fn clipped(text: &str) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= SHED_TEXT_CHARS {
        t
    } else {
        let cut: String = t.chars().take(SHED_TEXT_CHARS - 1).collect();
        format!("{}…", cut.trim_end())
    }
}

/// The SHED listing lines: every open car at `Proven in prod`, one
/// line each, saying which of the three places it stands in AND which
/// backlog-item it is holding open. Pure so the shape is testable; the
/// caller prints the heading from the count.
///
/// WHY THE ITEM IS ON THE LINE (a7837d81). A car in the shed is not
/// only waiting — it is BLOCKING. `ship-a-change` reaches `merged` off
/// `steps.proven.done`, so an unproven car never closes,
/// `jobs.complete_linked_step` never fires, and the item the car
/// carries stays open for exactly as long as the proof does. Measured
/// 2026-09-19: twelve cars stood here, the oldest landed 58 h earlier,
/// holding ten open backlog-items between them, and two of those items
/// had each already cost a dispatched agent run at high effort
/// re-deriving a fix that was on main (d7fef617, f47861a5). The shed
/// read as a queue of chores; what it was was the residue list, and
/// the item id is what makes that legible without a second read.
pub(crate) fn shed_lines(cars: &[Value]) -> Vec<String> {
    cars.iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|c| at_step(c) == "Proven in prod")
        .map(|c| {
            let branch = md_str(c, "branch");
            let holds = match c.pointer("/metadata/backlog_item").and_then(Value::as_str) {
                Some(i) => format!("{branch} (holds {})", &i[..i.len().min(8)]),
                None => branch.to_string(),
            };
            format!("    {holds}: {}", shed_text(c))
        })
        .collect()
}

/// The car's `landed-review` step when it is OWED — ready or active —
/// else `None` (backlog c851ed24). By slug, with the title as the
/// fallback `find_step` keeps for every car step.
fn owed_landed_review(car: &Value) -> Option<&Value> {
    use boss_jobs::car::{LANDED_REVIEW, LANDED_REVIEW_SLUG, find_step};
    find_step(car, LANDED_REVIEW_SLUG, LANDED_REVIEW).filter(|s| {
        matches!(
            s.get("status").and_then(Value::as_str),
            Some("ready") | Some("active")
        )
    })
}

/// The command that dispatches a car's owed review — the packet-
/// addressed form, because `boss dispatch --next` takes the first step
/// in its station's order that is nobody's or the caller's (the
/// server's `station_claim`), and an owed review may stand anywhere in
/// that order, so whoever is told to do the review is told the packet.
fn landed_review_dispatch(id8: &str) -> String {
    format!(
        "boss dispatch {id8} --step {}",
        boss_jobs::car::LANDED_REVIEW_SLUG
    )
}

/// A READY landed review can already have an assignee and no run.
/// Both orient views use the holder on the car step and the caller
/// identities attested by the assignment read (backlog 91a141f0).
fn landed_review_action(step: &Value, id8: &str, caller_ids: &[String]) -> String {
    let holder = step
        .get("assignee_id")
        .and_then(Value::as_str)
        .filter(|holder| !holder.is_empty());
    let active = step["status"] == "active";
    let run = md_str(step, crate::gate::AGENT_RUN_KEY);
    if active && !run.is_empty() {
        let run: String = run.chars().take(8).collect();
        let action = format!("under review by run {run}");
        return match holder {
            Some(holder) => format!("{action} (assigned to {})", holder.escape_default()),
            None => action,
        };
    }
    match holder {
        Some(holder) if active || !caller_ids.iter().any(|id| id == holder) => {
            format!("assigned to {}", holder.escape_default())
        }
        Some(holder) => format!(
            "assigned to {} ({})",
            holder.escape_default(),
            landed_review_dispatch(id8)
        ),
        None if active => "review active (run unread)".to_string(),
        None => landed_review_dispatch(id8),
    }
}

/// Whole hours since the car BOARDED — its `review` step's completion,
/// which the conductor stamps at boarding. A car lands after it boards,
/// so this reads the owed review's age high, never low; the line says
/// "boarded" because the record holds no landing instant.
fn boarded_hours(car: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    use boss_jobs::car::{REVIEW, REVIEW_SLUG, find_step};
    let at = find_step(car, REVIEW_SLUG, REVIEW)?
        .get("completed_at")
        .and_then(Value::as_str)?;
    let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    Some((now - at.with_timezone(&chrono::Utc)).num_hours())
}

/// THE LANDED-REVIEW DEBT, read (backlog c851ed24). Since option A
/// (bd331d38, David 2026-10-09) a car no rule held boards on its green
/// and owes an independent review AFTER it lands, and `merged` waits
/// for it — so every item such a car carries stays open until a
/// reviewer reads the change. On W40 most of 383 parked cars would owe
/// one. The `landed-review` station counted them and nothing read the
/// station: the 8e9d3723 stall shape, items silently open behind
/// unread reviews.
///
/// MEMBERSHIP IS THE STATION'S, the age is the car's: the queue body
/// (`GET /api/stations/landed-review/queue`) says WHICH cars owe one —
/// its predicate is the one definition of "owed" — and the cars orient
/// already read say how long each has stood. Oldest first, bounded to
/// `shown` unless `all`, and a page shorter than the station's `total`
/// is SAID to be one (a limit is not a filter). A step a dispatched
/// reviewer holds names that run instead of inviting a second one.
pub(crate) fn landed_review_lines(
    queue: &Value,
    cars: &[Value],
    caller_ids: &[String],
    now: chrono::DateTime<chrono::Utc>,
    shown: usize,
    all: bool,
) -> Vec<String> {
    let ids: Vec<&str> = queue
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("id").and_then(Value::as_str))
        .collect();
    let total = queue
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or(ids.len() as u64);
    if total == 0 && ids.is_empty() {
        return vec![
            "  LANDED REVIEWS — none owed: every landed car's review is on the record".to_string(),
        ];
    }
    let mut rows: Vec<(Option<i64>, String)> = ids
        .iter()
        .map(|id| {
            let id8 = &id[..id.len().min(8)];
            let car = cars
                .iter()
                .find(|c| c.get("id").and_then(Value::as_str) == Some(*id));
            let Some(car) = car else {
                return (None, format!("    {id8} — car record unread"));
            };
            let branch = md_str(car, "branch");
            let holds = match md_str(car, boss_jobs::car::BACKLOG_ITEM) {
                "" => String::new(),
                item => format!(" (holds {})", &item[..item.len().min(8)]),
            };
            let age = boarded_hours(car, now);
            let boarded = age.map_or("boarded ?".to_string(), |h| format!("boarded {h}h ago"));
            let next = owed_landed_review(car).map_or_else(
                || "review step unread".to_string(),
                |step| landed_review_action(step, id8, caller_ids),
            );
            (
                age,
                format!("    {id8} {branch}{holds} — {boarded} — {next}"),
            )
        })
        .collect();
    // Oldest first; an age the record does not hold sorts last.
    rows.sort_by_key(|(age, _)| (age.is_none(), std::cmp::Reverse(*age)));
    let oldest = rows
        .iter()
        .filter_map(|(age, _)| *age)
        .max()
        .map_or("oldest age unread".to_string(), |h| {
            format!("oldest boarded {h}h ago")
        });
    let mut out = vec![format!(
        "  LANDED REVIEWS — {total} landed car(s) owe an independent review; each holds its \
         item open until a reviewer reads it ({oldest}). Take available reviews oldest first."
    )];
    let cap = if all { rows.len() } else { shown };
    out.extend(rows.iter().take(cap).map(|(_, line)| line.clone()));
    if rows.len() > cap {
        out.push(format!(
            "    …and {} more — `boss orient --all` lists every one",
            rows.len() - cap
        ));
    }
    if (ids.len() as u64) < total {
        out.push(format!(
            "    (read {} of {total} on the station's page — the rest are owed and not listed)",
            ids.len()
        ));
    }
    out
}

/// What a landed car's proof is waiting on, in one clause — the shed's
/// line and MY WORK's carried row say it in the same words, because
/// they are one fact read twice (bc416f60).
fn shed_text(car: &Value) -> String {
    match shed_place(car) {
        Shed::ProbeUnread => {
            "proof or observer outcome unread — read the original attempt".to_string()
        }
        Shed::ProbePending { last: None } => {
            "probe pending (the forge runs it on arrival)".to_string()
        }
        Shed::ProbePending { last: Some(why) } => format!("probe FAILING — {}", clipped(&why)),
        // A streak past the bound is named, not folded into the
        // plain line: a probe that can never pass answers exit 75
        // exactly like a patient one (adef5ddf). A car that
        // DECLARED what it waits on is exempt from the bound, and
        // named instead once its own event is seen (b461341d) —
        // one predicate, the shed's.
        Shed::ProbeNotYet { said } => {
            let md = car.get("metadata").unwrap_or(&Value::Null);
            match boss_jobs::car::starved(md) {
                Some(boss_jobs::car::Starved::Undeclared(s)) => format!(
                    "probe NOT YET for {}h straight ({} runs) — past {}h, \
                     read the probe against the tree: it may never pass — {}",
                    s.hours,
                    s.runs,
                    boss_jobs::regions::NOT_YET_STARVED_HOURS,
                    clipped(&said)
                ),
                Some(boss_jobs::car::Starved::SeenWhileNotYet { on, seen_at }) => format!(
                    "probe NOT YET though what it waits on ({}) was seen \
                     in the record at {seen_at} — read the probe against the tree — {}",
                    clipped(&on),
                    clipped(&said)
                ),
                None => match (boss_jobs::car::waits_on(md), actor_wait(md)) {
                    // A named actor's act is theirs with or without an
                    // observer (3881f5c9) — the shed's own predicate.
                    (_, Some(whose)) => {
                        format!("probe says NOT YET, {whose} — {}", clipped(&said))
                    }
                    // A declaration nothing observes (e9b164a1):
                    // exempt from the bound AND never contradicted,
                    // so the line names the missing check.
                    (Some(w), None) if w.seen.is_none() => format!(
                        "probe says NOT YET, waiting on {} — no seen check, \
                         so nothing can say it arrived (boss car waits-on --seen) — {}",
                        clipped(&w.on),
                        clipped(&said)
                    ),
                    (Some(w), None) => format!(
                        "probe says NOT YET, waiting on {} — {}",
                        clipped(&w.on),
                        clipped(&said)
                    ),
                    (None, None) => format!("probe says NOT YET — {}", clipped(&said)),
                },
            }
        }
        Shed::WaitingOn(ev) => match actor_wait(car.get("metadata").unwrap_or(&Value::Null)) {
            Some(whose) => format!("{whose} — {}", clipped(&ev)),
            None => format!("waiting on: {}", clipped(&ev)),
        },
        Shed::Unproven => "UNPROVEN — no probe, no event; nothing mechanical can settle it \
             (boss prove --probe)"
            .to_string(),
    }
}

/// "waiting on <actor>: <act>" when the car's wait is a named actor's
/// act the shed counts as theirs (`boss_jobs::car::owned_wait`), else
/// `None` — a world wait keeps the clauses above, which name its
/// observer or the lack of one.
fn actor_wait(md: &Value) -> Option<String> {
    boss_jobs::car::owned_wait(md)
        .filter(|o| matches!(o.owner, boss_jobs::car::WaitOwner::Actor(_)))
        .map(|o| format!("waiting on {}: {}", o.owner, clipped(&o.on)))
}

/// The whole-item work and partial components OPEN cars carry, keyed
/// separately by item id. A whole-item clause replaces the item's age: LANDED
/// (at `Proven in prod` — merged, and what its proof waits on) or IN
/// FLIGHT (the step the car stands at). A landed car wins over an
/// in-flight one for the same item. A partial component only annotates
/// the remaining parent's step and never discharges it. Closed partial
/// cars are history, not evidence that remaining work has an executor.
///
/// WHY (bc416f60). Measured 2026-09-22, working the queue oldest-first:
/// six of the twelve oldest steps on the agent were build steps whose
/// cars had merged three to five days earlier and stood in the shed,
/// their probes honestly answering not-yet on a real-world event. The
/// chain was correct — an item closes when its car proves — but MY
/// WORK drew each one as an unstarted build of its filing age, first in
/// line, and telling them apart cost a git-log grep per packet (nine
/// of them from train #567, 2026-09-23). The car already holds the
/// answer; this is that answer read at the queue, with no new write.
///
/// A car AT ITS GATE says its newest gate-run's verdict (`gates`, read by
/// [`car_gate::read`]) and never its step's title: that title is the
/// step's end, so a failed gate read "Green, and observed working"
/// (801aa00a).
pub(crate) fn carried_items(
    cars: &[Value],
    gates: &car_gate::GateReads,
    caller_ids: &[String],
) -> crate::top_board::Carried {
    let mut out = crate::top_board::Carried::default();
    for c in cars
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
    {
        let item = md_str(c, boss_jobs::car::BACKLOG_ITEM);
        let partial = md_str(c, boss_jobs::car::PARTIAL_ITEM);
        let mut whole_items = std::iter::once(item)
            .chain(boss_jobs::car::additional_answers(c))
            .filter(|id| !id.is_empty())
            .peekable();
        if whole_items.peek().is_none() && partial.is_empty() {
            continue;
        }
        let branch = md_str(c, "branch");
        let step = at_step(c);
        // The item closes only once the car's landed review completes
        // too (option A, bd331d38), so a car that owes one gives the
        // same next action as the landed-review queue (backlog c851ed24).
        let owed = owed_landed_review(c).map(|review| {
            let id = c.get("id").and_then(Value::as_str).unwrap_or("?");
            landed_review_action(review, &id[..id.len().min(8)], caller_ids)
        });
        let landed = step == "Proven in prod" || owed.is_some();
        let state = if step == "Proven in prod" {
            let review = owed
                .map(|d| format!(" — and its landed review ({d})"))
                .unwrap_or_default();
            format!(
                "LANDED (car {branch}), awaiting proof: {}{review}",
                shed_text(c)
            )
        } else if let Some(d) = owed {
            format!("LANDED (car {branch}), proven, awaiting its landed review ({d})")
        } else {
            // A car held on the dock says so, with the reason: it cannot
            // board until an operator releases it, and "IN FLIGHT ... at
            // Open for review" read alike for that car and one about to
            // board (backlog e7f3ed8c).
            match dock_hold(c) {
                Some(why) => format!("HELD at the dock (car {branch}): {}", clipped(&why)),
                None => match car_gate::at_gate(c) {
                    Some(gate) => car_gate::state(c, gate, gates),
                    None => format!("IN FLIGHT (car {branch} at {step})"),
                },
            }
        };
        if !partial.is_empty() {
            let id = c.get("id").and_then(Value::as_str).unwrap_or(branch);
            out.partial
                .entry(partial.to_string())
                .or_default()
                .insert(id.to_string(), state.clone());
        }
        for item in whole_items {
            if landed {
                out.whole.insert(item.to_string(), state.clone());
            } else {
                out.whole
                    .entry(item.to_string())
                    .or_insert_with(|| state.clone());
            }
        }
    }
    out
}

/// The ORPHANS listing lines for a set of forge heads, bounded to
/// `shown` entries unless `all` — and when bounded, the tail line
/// SAYS how to see the rest, because a list truncated with no way to
/// read the remainder is read once and then skipped (ce673e64: 46
/// orphans, 12 shown, 34 invisible from every surface, and `boss
/// orient` took no flags at all). Pure so the shape is testable.
pub(crate) fn orphan_lines(orphans: &[String], shown: usize, all: bool) -> Vec<String> {
    let cap = if all { orphans.len() } else { shown };
    let mut out: Vec<String> = orphans
        .iter()
        .take(cap)
        .map(|b| format!("    {b}"))
        .collect();
    if orphans.len() > cap {
        out.push(format!(
            "    …and {} more — `boss orient --all` lists every one",
            orphans.len() - cap
        ));
    }
    out
}

/// The forge branches the mirror's pull requests stand on, keyed to
/// their PR: `publish/<date>` is the daily GitHub-mirror snapshot,
/// pushed to the forge FIRST so the push mirror does not prune the PR's
/// head (ce5339d6), and it must stay there until GitHub reports the PR
/// merged or closed. The claim is on the open-pr step of a
/// publish-to-github packet, which records `head = <fork>:<branch>`
/// beside `pr_url`; the forge holds the part after the colon. Read
/// from every packet, not only open ones — a publish packet closes on
/// `pr-opened` the instant the head is recorded, so an open-only read
/// would see no claim at all (01915167: the first orient after PR #239
/// opened listed `publish/2026-09-19` as 'a forge head no packet
/// claims' with the archive-sweep hint). Deleting the branch once GitHub
/// reads its PR merged or closed is the NEXT publish's job, forge first
/// and then the fork (publish-github-pr.sh step 4c, backlog 1a2bcf11):
/// the archive sweep this used to name judges car branches off an
/// archive database and holds no GitHub credential, so it never did.
pub(crate) fn published_heads(
    publish_packets: &[Value],
) -> std::collections::BTreeMap<String, String> {
    publish_packets
        .iter()
        .flat_map(|p| {
            p.get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter(|s| s.get("spec_slug").and_then(Value::as_str) == Some("open-pr"))
        .filter_map(|s| {
            let head = md_str(s, "head");
            let branch = head.split_once(':').map_or(head, |(_, b)| b);
            (!branch.is_empty()).then(|| (branch.to_string(), md_str(s, "pr_url").to_string()))
        })
        .collect()
}

/// The ORPHANS lane's two halves from one `git ls-remote --heads` read:
/// the heads no packet claims, and the published heads the forge still
/// holds, each with its PR. A published head is claimed — it is never
/// an orphan — and it is drawn only while the forge has it, because
/// the line says what is ON the forge, not what a packet once named.
pub(crate) fn orphans_and_published(
    ls_remote: &str,
    claimed: &BTreeSet<String>,
    published: &std::collections::BTreeMap<String, String>,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut all_claimed = claimed.clone();
    all_claimed.extend(published.keys().cloned());
    let orphans = crate::census::orphan_branches(ls_remote, &all_claimed);
    let on_forge = ls_remote
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter_map(|r| r.strip_prefix("refs/heads/"))
        .filter_map(|b| published.get(b).map(|pr| (b.to_string(), pr.clone())))
        .collect();
    (orphans, on_forge)
}

/// A stranded green that is the second half of a `boss rerail` a killed
/// waiter never finished: `<branch>-rerail` gated green while the car
/// still points at `<branch>`. It lists as stranded (a green no car
/// claims) — correctly — but the lane's generic rescue, "rebase + re-gate",
/// is the wrong verb for it: everything durable is done and one PATCH is
/// owed. `Some(advice)` names the car and the verb that finishes it
/// (464309ee: a `--finish` that existed and nothing pointed at).
pub(crate) fn half_done_rerail(
    branch: &str,
    car_ids: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    let base = branch.strip_suffix("-rerail")?;
    let car = car_ids.get(base)?;
    let id8 = &car[..8.min(car.len())];
    Some(format!(
        "← half-done rerail of {base} (car {id8}): everything but the repoint is done — \
         finish it with `boss rerail {id8} --finish`, never re-gate"
    ))
}

// ---- MY WORK ----------------------------------------------------------
//
// THE CASE (65a89769). Measured 2026-09-18 03:10Z: 25 ready steps sat
// on `claude@algedonic.dev` — the four daily sweep inspections, the
// publish-to-github measure, a user-feedback triage the founder did
// himself, cadence-silent and estate-alarm triages, every landed car's
// proven step — nominated by the dispatcher and never read, because the
// agent's standing order reads the backlog station and this verb
// printed everything about the pipeline except the actor's own queue.
// The section below is that queue: the ready + active steps assigned to
// the actor this process signs as, or to any id the agents registry
// ties to it. Two identities, because the dispatcher nominates to the
// ALIAS while a box may be named by the agent's id (25 on the alias, 0
// on `agent-claude`, the same morning).
//
// The server attests the viewer and aliases. The strict `held=own`
// answer feeds NEEDS YOU and MY WORK. The broader role read feeds its
// own section (9b381927).

/// How many characters of a title a MY WORK line shows.
pub(crate) const MY_WORK_TITLE_CHARS: usize = 60;

/// What a step of this shape IS, for an actor deciding what to do
/// with it — one clause per (workflow, slug) the section knows. A
/// slug it does not know gets no hint rather than a wrong one.
fn my_work_hint(workflow: &str, slug: &str) -> Option<String> {
    let text = match (workflow, slug) {
        (_, "triage") => "a decision the agent makes: measure the claim, choose a route",
        ("ship-a-change", "proven") => {
            "a probe to run: the forge runs it via run-car-probe (boss prove --recheck re-runs it)"
        }
        // Option A's owed review (bd331d38, c851ed24): the car's item
        // stays open until it completes, and only a dispatched reviewer
        // may complete it (`steps::landed_review_refusal`).
        ("ship-a-change", "landed-review") => {
            "a review owed since the car landed unheld: dispatch a reviewer, \
             boss dispatch <car> --step landed-review — never the car's builder; \
             the item the car carries closes only once it completes"
        }
        ("maintenance-sweep", "inspect") => {
            "a measurement to record: findings + measured on the step, action_needed on the job"
        }
        ("user-feedback", "design-review") => {
            "file the design that answers it: boss design ... --answers <feedback id>"
        }
        (_, "build") => "a change to build: branch, gate, park (boss brief <packet>)",
        (_, "measure") => "a measurement to record on the checklist",
        _ => return None,
    };
    Some(format!("{slug} = {text}"))
}

/// Render the server's explanation, never infer a window from prose.
fn recovery_observation_text(row: &Value) -> String {
    let window = match row.get("recovery_window") {
        None => return " — Recovery observation unavailable from this server".into(),
        Some(Value::Null) => return String::new(),
        Some(window) => window,
    };
    let until = window
        .get("until")
        .and_then(Value::as_str)
        .filter(|until| until.parse::<chrono::DateTime<chrono::Utc>>().is_ok());
    let text = match window.get("state").and_then(Value::as_str) {
        Some("waiting") => {
            until.map(|until| format!("Recovery observation until {until}; work-taking may end it"))
        }
        Some("elapsed") => until.map(|until| format!("Recovery observation elapsed at {until}")),
        _ => None,
    }
    .unwrap_or_else(|| "Recovery observation unknown; work-taking may end it".into());
    format!(" — {text}")
}

/// What holds a row's packet back: another packet, or a deferral.
fn assignment_blocker(row: &Value) -> Option<String> {
    let label = |key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
    };
    label("blocked_on")
        .map(|on| format!("blocked-on {on}"))
        .or_else(|| label("deferred").map(str::to_string))
}

/// The MY WORK listing lines: rows deduplicated by step id (one step
/// answers once however many identities it was read under), grouped
/// by workflow, groups and rows both urgent first then oldest first
/// (`top_board::priority_rank`), each group headed
/// by its count and closed by one hint line. Pure so the shape is
/// testable; the caller prints the section heading from the count.
///
/// A blocked row stays visible after actionable rows. A row whose packet
/// a car already carries (`carried`, from
/// `carried_items`) prints what the car says in place of its age, and
/// sorts after its group's unstarted rows: oldest-first is a rule for
/// choosing work to START, and a carried item is not that (bc416f60).
pub(crate) fn my_work_lines(
    rows: &[Value],
    carried: &crate::top_board::Carried,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    let carried_by = |r: &Value| {
        r.get("job_id")
            .and_then(Value::as_str)
            .and_then(|j| carried.whole.get(j))
    };
    let mut seen = BTreeSet::new();
    let mut keyed: Vec<(Option<chrono::NaiveDate>, &Value)> = rows
        .iter()
        .filter(|r| {
            let step_id = r
                .pointer("/step/id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            seen.insert(step_id)
        })
        .map(|r| {
            let opened = r
                .get("opened_on")
                .and_then(Value::as_str)
                .and_then(|d| d.parse::<chrono::NaiveDate>().ok());
            (opened, r)
        })
        .collect();
    // Unknown ages sort last: an older server's row is still listed,
    // never mistaken for today's.
    // Urgent leads age (2026-10-18): the drain order `dispatch --next`
    // and NEEDS YOU keep, so an actor working this list by hand takes
    // the oldest URGENT item before an older standard one. Within a
    // rank a stalled claim leads (backlog e2519eca item 2): the queue
    // says it is in hand and nobody is on it, the first thing to move.
    keyed.sort_by_key(|(opened, r)| {
        (
            assignment_blocker(r).is_some(),
            carried_by(r).is_some(),
            crate::top_board::priority_rank(r),
            !crate::top_board::stalled(r),
            opened.is_none(),
            *opened,
            r.get("job_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    // Groups in order of their first row under the key above — the
    // highest-ranked, not the oldest (backlog 4ace31d6).
    let mut groups: Vec<(&str, Vec<(Option<chrono::NaiveDate>, &Value)>)> = Vec::new();
    for (opened, r) in keyed {
        let kind = r.get("workflow").and_then(Value::as_str).unwrap_or("?");
        match groups.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, rows)) => rows.push((opened, r)),
            None => groups.push((kind, vec![(opened, r)])),
        }
    }
    let mut out = Vec::new();
    for (kind, rows) in groups {
        let held = rows.iter().filter(|(_, r)| carried_by(r).is_some()).count();
        out.push(match held {
            0 => format!("    {kind} — {}", rows.len()),
            n => format!("    {kind} — {} ({n} already carried by a car)", rows.len()),
        });
        let mut slugs: Vec<&str> = Vec::new();
        let mut owned = 0usize;
        for (opened, r) in rows {
            let job = r.get("job_id").and_then(Value::as_str).unwrap_or("");
            let id8 = &job[..8.min(job.len())];
            let slug = r
                .pointer("/step/spec_slug")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let title: String = r
                .get("job_title")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .chars()
                .take(MY_WORK_TITLE_CHARS)
                .collect();
            let outcome = match (kind, r.get("company_outcome").and_then(Value::as_str)) {
                ("backlog-item", Some(slug)) => format!(
                    " [{}]",
                    slug.chars()
                        .take(MY_WORK_TITLE_CHARS)
                        .flat_map(char::escape_default)
                        .collect::<String>()
                ),
                _ => String::new(),
            };
            // A ready step whose claim found no room says so on itself
            // (design 44e1e770 C3): still yours to take, so it is said
            // beside the row and moves it nowhere.
            let held = r
                .get("step")
                .and_then(boss_jobs::held_for_resources::reading)
                .map(|held| format!(" — {held}"))
                .unwrap_or_default();
            let observation = format!("{}{held}", recovery_observation_text(r));
            if let Some(blocker) = assignment_blocker(r) {
                let car = carried_by(r).map_or(String::new(), |state| format!(" — {state}"));
                out.push(format!(
                    "      {id8} {kind} {slug} {}{outcome} — {blocker}{car}{}{observation}",
                    title.trim_end(),
                    carried.partial_note(job)
                ));
                continue;
            }
            // A carried row's hint is the carried one: "build = a change
            // to build" is exactly the misreading this line exists to stop.
            if let Some(state) = carried_by(r) {
                out.push(format!(
                    "      {id8} {kind} {slug} {}{outcome} — {state}{}{observation}",
                    title.trim_end(),
                    carried.partial_note(job)
                ));
                continue;
            }
            let age = match opened {
                Some(d) => format!("{}d", crate::census::age_days(d, now)),
                None => "age ?".to_string(),
            };
            // A car's proof waiting on THIS actor's act (fb286c15): the
            // server routed the row here and carries the act's words,
            // and the slug's own hint ("the forge runs it") is wrong for
            // an act only the owner can do.
            let owned_on = r
                .get(boss_jobs::owned_wait_queue::ROW_KEY)
                .and_then(|w| w.get("on"))
                .and_then(Value::as_str);
            if let Some(on) = owned_on {
                owned += 1;
                out.push(format!(
                    "      {id8} {kind} {slug} {}{outcome} — the act this car waits on is yours: {on} ({age}){}{observation}",
                    title.trim_end(),
                    carried.partial_note(job)
                ));
                continue;
            }
            if !slugs.contains(&slug) {
                slugs.push(slug);
            }
            // A priority that drains ahead of standard is named before
            // the title, the number the sort above ranked it by
            // (2026-10-18; the number since backlog 9ca42fe5's
            // readers-first car, so a 650 is named as urgent is).
            let priority = if crate::top_board::drains_ahead_of_standard(r) {
                // Word or number, as served (design 67f17da0 D3).
                format!(
                    "{} ",
                    boss_core::priority::spelt(&r["priority"]).unwrap_or_default()
                )
            } else {
                String::new()
            };
            out.push(format!(
                "      {id8} {kind} {slug} {priority}{}{outcome} {}{observation}",
                title.trim_end(),
                // Whether anyone is on a claim, in OUTRANKS' words (backlog
                // e2519eca item 2) — the server's one predicate, one formatter.
                carried.step_reading(job, &age, r)
            ));
        }
        let mut hints: Vec<String> = slugs.iter().filter_map(|s| my_work_hint(kind, s)).collect();
        if owned > 0 {
            hints.push(
                "waits on you = do the act named on the line; the car's recorded probe then \
                 proves it (boss prove --recheck re-runs it)"
                    .to_string(),
            );
        }
        if held > 0 {
            hints.push(
                "carried = its car holds the work; the item closes itself when that car \
                 proves — do not build it again"
                    .to_string(),
            );
        }
        if !hints.is_empty() {
            out.push(format!("      → {}", hints.join("; ")));
        }
    }
    out
}

/// The whole section as printed. `None` for the identities is the
/// unnamed caller: the read is REFUSED rather than made under
/// `operator:unidentified`, which would answer 0 and read as an empty
/// queue — the wrong-target trap (CLAUDE.md §Doors), with the two ways
/// to name yourself on the line.
/// The OVERDUE block MY WORK leads with (backlog 078ddcb0): the OPEN
/// alarms the dispatcher's `jobs.agent_step_overdue` filed for a step
/// held by one of `identities` past the wait its workflow declares,
/// longest wait first. Empty when there is none, so a section with no
/// late work reads exactly as it did.
///
/// WHY THE ALARM AND NOT A RECOMPUTATION. The bound lives on the rule
/// row and the wait on the packet; an assignments row carries neither.
/// Re-deriving "late" here would be a second judgement that can
/// disagree with the alarm the operator is also shown, so this reads
/// the alarm — one definition, whose keys are the handler's own
/// constants. The cost is up to an hour's lag behind the hourly tick,
/// and the alarm packet exists either way.
pub(crate) fn overdue_lines(alarms: &[Value], identities: &[String]) -> Vec<String> {
    use boss_dispatcher_handlers::handlers::jobs_agent_step_overdue as od;
    let md = |a: &Value, k: &str| a.pointer(&format!("/metadata/{k}")).cloned();
    let text = |a: &Value, k: &str| {
        md(a, k)
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "?".to_string())
    };
    let mut mine: Vec<&Value> = alarms
        .iter()
        .filter(|a| a.get("status").and_then(Value::as_str) == Some("open"))
        .filter(|a| identities.iter().any(|i| *i == text(a, od::ASSIGNEE_KEY)))
        .collect();
    if mine.is_empty() {
        return Vec::new();
    }
    let waited = |a: &Value| md(a, od::WAITED_KEY).and_then(|v| v.as_f64());
    mine.sort_by(|a, b| {
        waited(b)
            .partial_cmp(&waited(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out = vec![format!(
        "    OVERDUE — {} real-work step(s) held past the wait its workflow declares — \
         move these FIRST:",
        mine.len()
    )];
    for a in mine {
        let packet = text(a, od::PACKET_KEY);
        let alarm = a.get("id").and_then(Value::as_str).unwrap_or("?");
        let title: String = text(a, od::TITLE_KEY)
            .chars()
            .take(MY_WORK_TITLE_CHARS)
            .collect();
        let number = |k: &str| md(a, k).map_or_else(|| "?".to_string(), |v| v.to_string());
        out.push(format!(
            "      {} {} {} {} — waited {}h on {}, bound {}h (alarm {})",
            &packet[..packet.len().min(8)],
            text(a, od::WORKFLOW_KEY),
            text(a, od::SLUG_KEY),
            title.trim_end(),
            number(od::WAITED_KEY),
            text(a, od::ASSIGNEE_KEY),
            number(od::BOUND_KEY),
            &alarm[..alarm.len().min(8)],
        ));
    }
    out
}

pub(crate) fn my_work_section(
    identities: Option<&[String]>,
    rows: &[Value],
    carried: &crate::top_board::Carried,
    alarms: &[Value],
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    let Some(ids) = identities else {
        return vec![format!(
            "  MY WORK — REFUSED: nothing names the actor running this command, so its own \
             queue cannot be read (an unidentified read answers 0, not an error). Name \
             yourself with `export {}=<your id>` or by writing that id into {}.",
            crate::identity::ACTOR_ENV,
            crate::identity::actor_file_display()
        )];
    };
    let who = match ids {
        [] => "nobody".to_string(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} (+ {})", rest.join(", ")),
    };
    let lines = my_work_lines(rows, carried, now);
    // Late real work leads, above every group (078ddcb0). An alarm with
    // no row behind it still prints: the alarm is up to an hour behind
    // the queue, and a late step is worth a line either way.
    let overdue = overdue_lines(alarms, ids);
    if lines.is_empty() {
        let mut out = vec![format!(
            "  MY WORK — nothing: no ready/active step is for {who}"
        )];
        out.extend(overdue);
        return out;
    }
    let count = lines
        .iter()
        .filter(|l| l.starts_with("      ") && !l.starts_with("      →"))
        .count();
    let blocked = rows
        .iter()
        .filter(|r| assignment_blocker(r).is_some())
        .filter_map(|r| r.pointer("/step/id").and_then(Value::as_str))
        .collect::<BTreeSet<_>>()
        .len();
    let open_work = if blocked == 0 {
        format!("{count} ready/active step(s)")
    } else {
        format!(
            "{} ready/active step(s) and {blocked} blocked",
            count.saturating_sub(blocked)
        )
    };
    // Counted by step id, as the lines are: one step read under two
    // identities is one step.
    let held = rows
        .iter()
        .filter(|r| {
            r.get("job_id")
                .and_then(Value::as_str)
                .is_some_and(|j| carried.whole.contains_key(j))
        })
        .filter_map(|r| r.pointer("/step/id").and_then(Value::as_str))
        .collect::<BTreeSet<_>>()
        .len();
    // Stalled claims, by step id and outside the carried rows: a carried
    // row prints its car, which is who is on it (backlog e2519eca item 2).
    let stalled = rows
        .iter()
        .filter(|r| crate::top_board::stalled(r))
        .filter(|r| assignment_blocker(r).is_none())
        .filter(|r| {
            !r.get("job_id")
                .and_then(Value::as_str)
                .is_some_and(|j| carried.whole.contains_key(j) || carried.has_partial(j))
        })
        .filter_map(|r| r.pointer("/step/id").and_then(Value::as_str))
        .collect::<BTreeSet<_>>()
        .len();
    let remaining = rows
        .iter()
        .filter(|r| crate::top_board::stalled(r))
        .filter(|r| assignment_blocker(r).is_none())
        .filter(|r| {
            r.get("job_id")
                .and_then(Value::as_str)
                .is_some_and(|j| !carried.whole.contains_key(j) && carried.has_partial(j))
        })
        .filter_map(|r| r.pointer("/step/id").and_then(Value::as_str))
        .collect::<BTreeSet<_>>()
        .len();
    // Says the order `my_work_lines` keeps (backlog 4ace31d6): rows group
    // by kind, and the sort key leads each group, so "first" and "last"
    // hold inside a rank and a kind, never across the whole list — an
    // unclaimed urgent step prints above a stalled standard claim.
    let tail = [
        (stalled, "STALLED: claimed, nobody on it, first in its rank"),
        (
            held,
            if blocked == 0 {
                "already carried by a car, last in its kind"
            } else {
                "already carried by a car"
            },
        ),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("; {n} {what}"))
    .collect::<String>();
    let mut out = vec![format!(
        "  MY WORK — {open_work} for {who} — yours to move, grouped by kind, each urgent first, then oldest{tail}{}",
        crate::top_board::Carried::remaining_tally(remaining)
    )];
    out.extend(overdue);
    out.extend(lines);
    out
}

/// The server owns the binding decision and every number. This renders its
/// typed read; it never joins current rows or aggregates a second answer.
pub(crate) fn claims_lines(map: &Value) -> Vec<String> {
    let reading: boss_jobs::claims_console::ClaimsReading =
        match serde_json::from_value(map.clone()) {
            Ok(reading) => reading,
            Err(error) => {
                return vec![format!(
                    "  CLAIMS — unavailable: invalid server reading: {error}"
                )];
            }
        };
    let known = |n: Option<i64>| n.map(|n| n.to_string()).unwrap_or_else(|| "UNKNOWN".into());
    let mut out = vec![format!(
        "  CLAIMS — as of{} · projection{} · audit{} · ordinal distance{} · retained{}h · window{}h",
        reading.as_of,
        reading.projection.through,
        known(reading.projection.observed_audit_head),
        known(reading.projection.sequence_distance),
        reading.retention_hours,
        reading.window_hours
    )];
    if let Some(at) = reading.projection.source_unavailable_at {
        out.push(format!(
            "  CLAIMS source unavailable at{at}; historical basis only"
        ));
    }
    // Retention refused for hours in silence once (backlog b8622460).
    let retention = &reading.projection.retention;
    if let Some(since) = retention.refused_since {
        out.push(format!(
            "  CLAIMS ATTENTION — history retention refused {} time(s) since {since}: {}",
            retention.refusals,
            retention.refusal.as_deref().unwrap_or("no reason recorded")
        ));
    }
    for unknown in &reading.projection.unknown_kinds {
        out.push(format!(
            "  CLAIMS ATTENTION — unknown resource kind {} · first sequence{} · count{}",
            unknown.kind, unknown.first_seq, unknown.count
        ));
    }
    let count = |key: &str| {
        map.get(key)
            .and_then(Value::as_u64)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "UNKNOWN".into())
    };
    out.push(format!(
        "  ROOT FALLBACK — {} open claims · {} without recorded resolution",
        count("root_fallback_claims"),
        count("station_resolution_unrecorded_claims"),
    ));
    let Some(binding) = &reading.binding else {
        out.push("  BINDING — none recorded by the server".into());
        return out;
    };
    let Some(pool) = reading.pools.iter().find(|pool| &pool.pool_key == binding) else {
        return vec!["  CLAIMS — unavailable: server binding has no pool basis".into()];
    };
    let capacity = match pool.pool.as_ref().map(|p| &p.capacity) {
        Some(boss_jobs::pools::PoolCapacity::Configured { amount }) => amount.to_string(),
        Some(boss_jobs::pools::PoolCapacity::Unknown {}) => "UNKNOWN (unconfigured)".into(),
        None => "UNKNOWN (declaration unavailable)".into(),
    };
    let state = match pool.state {
        boss_jobs::regions::RegionState::Clear => "CLEAR",
        boss_jobs::regions::RegionState::Full => "FULL",
        boss_jobs::regions::RegionState::Attention => "ATTENTION",
        boss_jobs::regions::RegionState::Troubled => "TROUBLED",
    };
    out.push(format!(
        "  BINDING — {} · {} failed/{}h · {state} [{}] · {} reserved / {} declared capacity",
        binding,
        pool.failed_reservations,
        reading.window_hours,
        pool.band.as_deref().unwrap_or("no band stated"),
        pool.reserved,
        capacity
    ));
    out
}

/// The REGIONS header — the IT system map's KPI cards, one line
/// each, from `GET /api/yard/regions` (design 0524fc95, car 1). The
/// server owns these numbers now: the count, the clear/attention/troubled
/// state and the trend are ONE definition in `boss_jobs::regions`, the
/// same one the map reads, so this verb and the yard cannot disagree
/// about how many trains are in transit or what the time at CI is. The
/// lanes below still list WHAT is there — the header says how much and
/// whether it is trouble.
///
/// Pure over the payload, so the shape is testable; a state other than
/// `clear` is printed upper-case so trouble reads as trouble. The
/// `window_hours` the server answered rides the heading, because a
/// rate without its window is not a number.
///
/// ONE VOCABULARY, EACH STATE WITH ITS BAND (design 62de32ae): clear /
/// attention / troubled, a non-clear state followed by how long the
/// record says it has held ("TROUBLED for 16m") and the declared band
/// that decided it, read against its number ("[oldest 5d > the 3-day
/// triage band]"); the count carries its unit, a bound says whether it
/// is a capacity or a threshold, and the region's KPI leads the trend.
pub(crate) fn region_lines(map: &Value) -> Vec<String> {
    let hours = map.get("window_hours").and_then(Value::as_i64).unwrap_or(0);
    let mut out = vec![format!(
        "  REGIONS — the IT system map over the last {hours}h (count · state · kpi · trend)"
    )];
    let regions = map
        .get("regions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for r in &regions {
        let name = r.get("name").and_then(Value::as_str).unwrap_or("?");
        let count = match r.get("count") {
            Some(Value::Number(n)) => n.to_string(),
            _ => "?".to_string(),
        };
        let unit = r.get("unit").and_then(Value::as_str).unwrap_or("");
        let bound = match (
            r.get("bound").and_then(Value::as_i64),
            r.get("bound_kind").and_then(Value::as_str),
        ) {
            (Some(b), Some("threshold")) => format!(" {unit} · threshold {b}"),
            (Some(b), _) => format!(" of {b} {unit}"),
            (None, _) => format!(" {unit}"),
        };
        // THE ALARMS APART (backlog 40cbb7ec): receiving's items an alarm
        // rule filed, which the server leaves out of the count. A zero is
        // a reading; a region or a server that sends none prints nothing.
        let bound = match r.get("alarms").and_then(Value::as_u64) {
            Some(n) => format!("{bound} + {n} alarms"),
            None => bound,
        };
        let band = r.get("band").filter(|b| !b.is_null());
        let state = r.get("state").and_then(Value::as_str).unwrap_or("?");
        let state = if state == "clear" {
            state.to_string()
        } else {
            let held = band
                .and_then(|b| b.get("held"))
                .and_then(Value::as_str)
                .map(|h| format!(" for {h}"))
                .unwrap_or_default();
            format!("{}{held}", state.to_uppercase())
        };
        let decided = band
            .and_then(|b| b.get("reads"))
            .and_then(Value::as_str)
            .map(|reads| format!("[{reads}] "))
            .unwrap_or_default();
        let kpi: Vec<&str> = r
            .get("kpi")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("text").and_then(Value::as_str))
            .collect();
        let kpi = if kpi.is_empty() {
            String::new()
        } else {
            format!("{} · ", kpi.join(" · "))
        };
        let why = r.get("why").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "    {name:<12} {count:>5}{bound:<32} {state:<18} {kpi}{}  — {decided}{why}",
            trend_text(r.get("trend").unwrap_or(&Value::Null))
        ));
    }
    out.extend(plant_line(map));
    out
}

fn stranded_builds_line(map: &Value) -> String {
    let reading = &map["stranded_builds"]["reading"];
    let detail = match reading["state"].as_str() {
        Some("read") => match (reading["count"].as_u64(), reading["unread"].as_u64()) {
            (Some(count), Some(unread)) => format!(
                "{count} active, unassigned after a closed run, without a recorded wait \
                 ({unread} unassigned step(s) with unread run evidence)"
            ),
            _ => "unread — invalid count".to_string(),
        },
        Some("open-runs-capped") => "unread — open-run list reached its cap".to_string(),
        Some("handoffs-capped") => "unread — gate or car list reached its cap".to_string(),
        Some("withheld") => "unread — requires a whole-yard read".to_string(),
        _ => "unread — packet or run evidence unavailable".to_string(),
    };
    format!("  STRANDED BUILDS — {detail} (partial coverage: urgent and emergency backlog builds)")
}

/// THE PLANT (design 62de32ae, decision 11): the machinery that serves
/// every region — the host runners — on one line after the regions. A
/// failed or unknown machine carries its why, because no region's state
/// carries a plant machine's failure; a running or idle one is its word.
/// `None` for an older payload with no `plant`, which is not an empty
/// plant.
fn plant_line(map: &Value) -> Option<String> {
    let plant = map.get("plant")?.as_array()?;
    if plant.is_empty() {
        return Some(format!("    {:<12} no machine declared", "plant"));
    }
    let machines: Vec<String> = plant
        .iter()
        .map(|m| {
            let name = m.get("name").and_then(Value::as_str).unwrap_or("?");
            let state = m.get("state").and_then(Value::as_str).unwrap_or("?");
            let why = m.get("why").and_then(Value::as_str).unwrap_or("");
            match state {
                "running" | "idle" => format!("{name} {state}"),
                _ => format!("{name} {} ({why})", state.to_uppercase()),
            }
        })
        .collect();
    Some(format!(
        "    {:<12} {} {} serving every region: {}",
        "plant",
        plant.len(),
        if plant.len() == 1 {
            "machine"
        } else {
            "machines"
        },
        machines.join(" · ")
    ))
}

/// `dock wait 1.5h (was 2.0h)` / `arrivals 17/day (was 12/day)` /
/// `time at CI — (was —)`: the trend as a phrase, with a null half
/// printed as `—` rather than as a zero.
fn trend_text(t: &Value) -> String {
    let metric = t.get("metric").and_then(Value::as_str).unwrap_or("?");
    let unit = t.get("unit").and_then(Value::as_str).unwrap_or("");
    let one = |key: &str| -> String {
        match t.get(key).and_then(Value::as_f64) {
            None => "—".to_string(),
            Some(v) => match unit {
                "hours" => format!("{v:.1}h"),
                "minutes" => format!("{v:.0}m"),
                "per day" => format!("{v:.1}/day"),
                _ => format!("{v:.1} {unit}"),
            },
        }
    };
    format!("{metric} {} (was {})", one("current"), one("previous"))
}

/// The THIRDS header — the HUD frame's rows and its machine cell, read
/// off the SAME `/api/yard/regions` payload the map's HUD reads (design
/// 00774ca8, decision 9: "`boss orient` prints the same block. No client
/// adds anything up"). One line per third, in the payload's order:
/// its balance (net per day, then its two rates and their unit), then
/// stuck and waiting side by side, never summed. Then the machines.
///
/// Every unknown prints as `?` and a floor as `≥ n ?` — the three
/// pictures the HUD draws — so an unread edge never reads as a balanced
/// one. A server older than the block says so in one line.
pub(crate) fn third_lines(map: &Value) -> Vec<String> {
    let hours = map.get("window_hours").and_then(Value::as_i64).unwrap_or(0);
    let thirds = map.get("thirds").and_then(Value::as_array);
    let Some(thirds) = thirds.filter(|t| !t.is_empty()) else {
        return vec!["  THIRDS — unavailable: the server sends no thirds block".to_string()];
    };
    let rate = |v: Option<&Value>| match v.and_then(Value::as_f64) {
        Some(x) => format!("{x:.1}"),
        None => "?".to_string(),
    };
    let mut out = vec![format!(
        "  THIRDS — the whole system over the last {hours}h (balance · stuck · waiting)"
    )];
    for t in thirds {
        let name = t.get("third").and_then(Value::as_str).unwrap_or("?");
        let b = t.get("balance").unwrap_or(&Value::Null);
        let net = match b.get("net").and_then(Value::as_f64) {
            Some(x) if x > 0.0 => format!("+{x:.1}/day"),
            Some(x) => format!("{x:.1}/day"),
            None => "?/day".to_string(),
        };
        let unit = b.get("unit").and_then(Value::as_str).unwrap_or("");
        let why = b
            .get("why")
            .and_then(Value::as_str)
            .map(|w| format!(" — {w}"))
            .unwrap_or_default();
        let s = t.get("stuck").unwrap_or(&Value::Null);
        let count = |k: &str| s.get(k).and_then(Value::as_u64);
        let unknown = s
            .get("unknown")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let stuck = match (count("stuck"), unknown) {
            (Some(n), 0) => format!("stuck {n}"),
            (Some(n), _) => format!("stuck ≥{n} ?"),
            (None, _) => "stuck ?".to_string(),
        };
        let waiting = count("waiting").map_or_else(|| "?".to_string(), |n| n.to_string());
        out.push(format!(
            "    {name:<17} {net:>10} ({} in · {} out {unit}) · {stuck} · waiting {waiting}{why}",
            rate(b.get("in")),
            rate(b.get("out")),
        ));
    }
    match map.get("machines").filter(|m| !m.is_null()) {
        None => out.push("  MACHINES — unavailable: the server sends no machine count".to_string()),
        Some(m) => {
            let n = |k: &str| m.get(k).and_then(Value::as_u64).unwrap_or(0);
            // A reading that stopped refreshing is counted as STALE, apart
            // from the unjudged (backlog 4db21aaf); the server sends the
            // count only when it is non-zero.
            let stale = match n("stale") {
                0 => String::new(),
                stale => format!(" · {stale} stale"),
            };
            out.push(format!(
                "  MACHINES — {} failed · {} unjudged{stale} of {} ({} running, {} idle)",
                n("failed"),
                n("unknown"),
                n("total"),
                n("running"),
                n("idle")
            ));
            for x in m
                .get("failed_or_unknown")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let s = |k: &str| x.get(k).and_then(Value::as_str).unwrap_or("?");
                out.push(format!(
                    "    {:<8} {:<12} {} — {}",
                    s("state").to_uppercase(),
                    s("region"),
                    s("name"),
                    s("why")
                ));
            }
        }
    }
    out
}

/// The BORDERS header — one line per border of the IT world map, from
/// `GET /api/yard/borders` (design d2154293, car 2). The regions above
/// say how much is in each place; these say what MOVES between them:
/// the crossing rate this window against the last, how many packets
/// stand at the border now, and the machine that moves them with how
/// long it has been silent.
///
/// Pure over the payload, so the shape is testable. Every unknown
/// prints as `?` or `—` — a border whose flow could not be computed
/// must not read as a quiet one, which on a CLI is exactly what a 0
/// would say.
pub(crate) fn border_lines(map: &Value) -> Vec<String> {
    let hours = map.get("window_hours").and_then(Value::as_i64).unwrap_or(0);
    let mut out = vec![format!(
        "  BORDERS — what moves between the regions over the last {hours}h (rate · waiting · machine)"
    )];
    let borders = map
        .get("borders")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for b in &borders {
        let from = b.get("from").and_then(Value::as_str).unwrap_or("?");
        let to = b.get("to").and_then(Value::as_str).unwrap_or("?");
        let hop = format!("{from} -> {to}");
        let state = b.get("state").and_then(Value::as_str).unwrap_or("?");
        let state = if state == "clear" {
            state.to_string()
        } else {
            state.to_uppercase()
        };
        // A waiting count the server could not take is `?`, never 0.
        let waiting = match b.get("waiting") {
            Some(Value::Number(n)) => {
                let alarms = b
                    .get("waiting_alarms")
                    .and_then(Value::as_u64)
                    .map_or_else(String::new, |a| format!(", {a} of them alarms"));
                format!("{n} waiting{alarms}{}", classes_text(b))
            }
            _ => "? waiting".to_string(),
        };
        let why = b.get("why").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "    {hop:<26} {:<24} {waiting:<12} {}{state:<9} {}  — {why}",
            rate_text(b.get("rate").unwrap_or(&Value::Null)),
            flow_text(b),
            machine_text(b.get("machine").unwrap_or(&Value::Null)),
        ));
    }
    out
}

/// ` [machine 1 · person 2 · unknown 0 · stuck 1]` — on whom what stands
/// at the border waits, the server's `holds_by_class` (design 31bade8f
/// decision 8), every class printed because a zero there is a reading.
/// Nothing when the payload carries no classes: a queue the server
/// could not read already prints `? waiting`, and an older server's
/// payload makes no claim to print.
fn classes_text(b: &Value) -> String {
    let Some(c) = b.get("holds_by_class").filter(|c| c.is_object()) else {
        return String::new();
    };
    let n = |k: &str| {
        c.get(k)
            .and_then(Value::as_u64)
            .map_or_else(|| "?".to_string(), |n| n.to_string())
    };
    format!(
        " [machine {} · person {} · unknown {} · stuck {}]",
        n("machine"),
        n("person"),
        n("unknown"),
        n("stuck")
    )
}

/// Whether the rail flows, as the server judged it (design 31bade8f
/// decision 8): `flowing`, `STILL since <the record's own instant> (the
/// rule's words)`, or `flow ?` when it cannot be told. The instant is
/// printed as the server sent it — never a duration this process
/// computed against its own clock. An older server's payload, which
/// carries no `flowing` key at all, prints nothing: absent is not
/// unknown, and neither is a reading.
fn flow_text(b: &Value) -> String {
    match b.get("flowing") {
        None => String::new(),
        Some(Value::Bool(true)) => "flowing  ".to_string(),
        Some(Value::Bool(false)) => {
            let since = b
                .get("held_since")
                .and_then(Value::as_str)
                .unwrap_or("before the read");
            let why = b.get("flowing_why").and_then(Value::as_str).unwrap_or("");
            format!("STILL since {since} ({why})  ")
        }
        Some(_) => "flow ?  ".to_string(),
    }
}

/// `3.0/day (was 5.0/day)`, with a half nobody measured as `—`.
fn rate_text(t: &Value) -> String {
    let one = |key: &str| -> String {
        match t.get(key).and_then(Value::as_f64) {
            None => "—".to_string(),
            Some(v) => format!("{v:.1}/day"),
        }
    };
    format!("{} (was {})", one("current"), one("previous"))
}

/// `train-reconcile 4m ago` — and `SILENT 180m` when the machine has
/// been quiet past its own declared cadence. A machine with no firing
/// record says so rather than printing an age it does not have.
///
/// EXCEPT WHERE THERE IS NO MACHINE. A border of kind `actors` is
/// crossed by a person or an agent, so there is no rule to fire and
/// "(no firing recorded)" is not a finding — it is the only sentence
/// that could ever be true there, and it reads exactly like a dead
/// automation. It sat on `receiving -> marshalling`, the most
/// backed-up border in the yard, which is the pairing most likely to
/// send a reader hunting for a rule that does not exist (beec1130).
/// §Diagnosis says a troubled packet must look troubled; the inverse
/// holds too, or the phrase stops carrying weight on the borders where
/// it IS a finding.
///
/// The `kind` is the one definition this and the rail both read —
/// `MachineKind` in boss-jobs/src/borders.rs — so the two surfaces
/// branch on the same fact rather than on a phrase copied between
/// them.
fn machine_text(m: &Value) -> String {
    let name = m.get("name").and_then(Value::as_str).unwrap_or("?");
    if m.get("kind").and_then(Value::as_str) == Some("actors") {
        return format!("{name} (worked by actors)");
    }
    let silent = m.get("silent").and_then(Value::as_bool);
    let age = m.get("silent_for_minutes").and_then(Value::as_i64);
    match (silent, age) {
        (Some(true), Some(mins)) => format!("{name} SILENT {mins}m"),
        (_, Some(mins)) => format!("{name} {mins}m ago"),
        _ => format!("{name} (no firing recorded)"),
    }
}

/// MAIN — when main was last proven by the conductor's unscoped full
/// gate, how long ago, the trains merged since, and what main's newest
/// gate is doing (backlog 77596188). The line is
/// `boss_jobs::full_gate_on_main::proven_line`; a read that fails says
/// so in the line and the approach still prints.
async fn main_proven_line(
    http: &crate::machine_http::MachineClient,
    main: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    use boss_jobs::full_gate_on_main as fgm;
    let path = crate::gate::main_gate_history_path();
    let body = match api(http, reqwest::Method::GET, &path, None).await {
        Ok(b) => b,
        Err(e) => return format!("  MAIN — unread: {e:#}"),
    };
    let total = body
        .as_ref()
        .and_then(|b| b.get("total"))
        .and_then(Value::as_u64)
        .map(|t| t as usize);
    let runs = match rows(body) {
        Ok(r) => r,
        Err(e) => return format!("  MAIN — unread: {e:#}"),
    };
    let trains = api(
        http,
        reqwest::Method::GET,
        "/api/jobs?kind=pr-train&status=closed&limit=30&full=true",
        None,
    )
    .await
    .and_then(rows)
    .ok();
    let since = trains.as_deref().and_then(|t| fgm::merged_since(t, &runs));
    let mut line = fgm::proven_line(&runs, total, main, since, now);
    if let Some(head) = main {
        match crate::gate::overdue_main_now(http, now).await {
            Ok(Some(priority)) if priority.matches_head(head) => {
                line.push_str("; ");
                line.push_str(fgm::OVERDUE_PLACE);
            }
            Err(error) => line.push_str(&format!("; priority unread ({error:#})")),
            _ => {}
        }
    }
    line
}

fn unowned_worker_lines(inventory: &Value) -> Vec<String> {
    let mut lines =
        vec!["\nDEV WORKERS WITHOUT RUNS (controller records; native liveness UNKNOWN)".into()];
    let Some(workers) = inventory
        .get("unowned_workers")
        .and_then(Value::as_array)
        .filter(|_| {
            inventory
                .get("unowned_inventory_version")
                .and_then(Value::as_u64)
                == Some(1)
        })
    else {
        lines.push(
            "  UNKNOWN — published controller does not expose unmatched-worker inventory".into(),
        );
        return lines;
    };
    if workers.is_empty() {
        lines.push(
            "  no unmatched controller records in this page; no physical-capacity claim".into(),
        );
    }
    for worker in workers {
        let name = worker
            .get("session")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN");
        if let Some(error) = worker.get("error").and_then(Value::as_str) {
            lines.push(format!(
                "  {name} UNKNOWN — {error}; no retirement authority"
            ));
        } else {
            let local = worker
                .get("local_root")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN");
            let uid = worker
                .pointer("/native/job_uid")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN");
            let door = worker
                .get("retire_door")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN");
            lines.push(format!(
                "  {name} checkout={local} JobUID={uid}; native liveness UNKNOWN"
            ));
            match worker.get("retirement_requested").and_then(Value::as_bool) {
                Some(true) => lines.push(
                    "    retirement requested; physical collection UNKNOWN; no repeated stop needed"
                        .into(),
                ),
                Some(false) => lines.push(format!(
                    "    retirement not requested; explicit identity-fenced retirement: {door}; never an automatic stop"
                )),
                None => lines.push(
                    "    retirement state UNKNOWN; no retirement authority".into(),
                ),
            }
        }
    }
    if inventory
        .get("unowned_inventory_truncated")
        .and_then(Value::as_bool)
        != Some(false)
    {
        lines.push(
            "  unmatched inventory incomplete — more records may remain; capacity UNKNOWN".into(),
        );
        if let Some(cursor) = inventory.get("unowned_next").and_then(Value::as_str) {
            lines.push(format!("    next page: /work/tools/dev-control/dev-build owned-runs --unowned-after {cursor}"));
        }
    }
    lines
}

/// How long the worker inventory may take. It answered in 7 to 49 s on
/// 2026-12-28, and held a whole orient back for minutes when its helper
/// stood in an uninterruptible wait (backlog bf860da3).
const WORKER_INVENTORY_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The published controller's inventory helper, or the line that says why
/// there is none to ask.
fn worker_inventory_helper() -> std::result::Result<std::process::Command, String> {
    let controller = match crate::door_env::dev_worker_route() {
        crate::door_env::DevChild::Local => {
            return Err(
                "DEV WORKERS WITHOUT RUNS UNKNOWN — dev controller is not activated here".into(),
            );
        }
        crate::door_env::DevChild::Refuse(why) => {
            return Err(format!("DEV WORKERS WITHOUT RUNS UNKNOWN — {why}"));
        }
        crate::door_env::DevChild::Forward(path) => path,
    };
    // Fixed published metadata verb, never candidate code or exec-auto.
    let mut helper = crate::door_env::published_controller(&controller);
    helper.arg("owned-runs");
    Ok(helper)
}

/// The inventory's lines, read in a task that also answers a stop of this
/// whole verb. The helper leads a process group of its own, so a Ctrl-C at
/// the terminal reaches `boss orient` and not the helper: the stop is
/// passed on through the same bounded cleanup the time limit uses, and the
/// verb then ends by that signal (backlog bf860da3, review 9a7ca8ed F1).
///
/// The task goes on listening after the helper is gone, because from
/// [`Stops::listen`] on nothing else ends this process on a signal. It is
/// a task of its own so that a section busy with a blocking read cannot
/// delay it. A second stop during the cleanup changes nothing: the cleanup
/// is bounded, and it is what the first one asked for.
///
/// [`Stops::listen`]: crate::dispatch_launch::Stops::listen
fn workers_or_stopped(
    helper: std::result::Result<std::process::Command, String>,
    limit: std::time::Duration,
) -> std::io::Result<impl Future<Output = Vec<String>>> {
    use crate::dispatch_launch::{Stops, end_by_stop, ignored_stops};
    async fn heeded(stops: &mut Stops, ignored: &[&str]) -> &'static str {
        loop {
            let signal = stops.next().await;
            if !ignored.contains(&signal) {
                return signal;
            }
        }
    }
    let ignored = ignored_stops();
    let mut stops = Stops::listen()?;
    let (answer, lines) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut stopped = None;
        let lines = match helper {
            Ok(helper) => {
                let stop = async { *stopped.insert(heeded(&mut stops, &ignored).await) };
                worker_inventory_lines(helper, cut_off(limit, stop)).await
            }
            Err(line) => vec![line],
        };
        let signal = match stopped {
            Some(signal) => signal,
            None => {
                let _ = answer.send(lines);
                heeded(&mut stops, &ignored).await
            }
        };
        end_by_stop(signal)
    });
    Ok(async {
        lines.await.unwrap_or_else(|_| {
            vec!["DEV WORKERS WITHOUT RUNS UNKNOWN — its reader ended without an answer".into()]
        })
    })
}

/// Why the helper is given up on, once it is: its time ran out, or this
/// verb was stopped.
async fn cut_off(limit: std::time::Duration, stop: impl Future<Output = &'static str>) -> String {
    tokio::select! {
        () = tokio::time::sleep(limit) => format!("no answer within {}s", limit.as_secs_f32()),
        signal = stop => format!("stopped by {signal}"),
    }
}

async fn worker_inventory_lines(
    helper: std::process::Command,
    cut_off: impl Future<Output = String>,
) -> Vec<String> {
    match bounded_output(helper, cut_off).await {
        Ok(out) if out.status.success() => match serde_json::from_slice(&out.stdout) {
            Ok(inventory) => unowned_worker_lines(&inventory),
            Err(error) => vec![format!(
                "DEV WORKERS WITHOUT RUNS UNKNOWN — invalid controller inventory: {error}"
            )],
        },
        Ok(out) => vec![format!(
            "DEV WORKERS WITHOUT RUNS UNKNOWN — controller exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )],
        Err(error) => vec![format!(
            "DEV WORKERS WITHOUT RUNS UNKNOWN — controller unread: {error}"
        )],
    }
}

/// `helper`'s output, or an error once `cut_off` answers. That covers the
/// READING as well as the exit, because a process the helper started can
/// hold its pipes open after the helper is gone. The helper leads a
/// process group of its own, so the stop reaches those too, and
/// [`crate::dispatch_launch::stop_group`] is itself bounded: a process in
/// an uninterruptible wait takes its KILL only when that wait ends.
///
/// THE LEADER IS REAPED LAST (review 9a7ca8ed F2). The group's number is
/// the leader's pid, and only an unreaped leader keeps it from being given
/// to another process. So the pipes are read to their end first and the
/// exit is taken after: while anything can still be cut off, and so
/// signalled, the leader has not been reaped.
async fn bounded_output(
    helper: std::process::Command,
    cut_off: impl Future<Output = String>,
) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt as _;
    async fn drained(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
        let mut read = Vec::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_end(&mut read).await?;
        }
        Ok(read)
    }
    let mut child = tokio::process::Command::from(helper)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    // The one stop for every early way out. Declared after the child, so
    // it drops first, while the leader is still unreaped.
    let leader = child.id();
    let mut group = crate::dispatch_launch::StopOnDrop(leader);
    let (out_pipe, err_pipe) = (child.stdout.take(), child.stderr.take());
    let answer = async {
        let (stdout, stderr) = tokio::try_join!(drained(out_pipe), drained(err_pipe))?;
        let status = child.wait().await;
        // Reaped, or not ours to wait for: the number is not signalled again.
        group.0 = None;
        Ok(std::process::Output {
            status: status?,
            stdout,
            stderr,
        })
    };
    let why = tokio::select! {
        answer = answer => return answer,
        why = cut_off => why,
    };
    let grace = std::time::Duration::from_secs(1);
    let stop = crate::dispatch_launch::stop_group(&mut child, leader, grace).await;
    group.0 = None;
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("{why}; stopping its helper: {stop}"),
    ))
}

/// The sections print as they are read. The worker inventory is read
/// beside them and printed after them, so a slow one holds none back
/// (backlog bf860da3), and it still prints when a section's read fails.
async fn sections_beside_workers(
    sections: impl Future<Output = Result<()>>,
    workers: impl Future<Output = Vec<String>>,
) -> Result<()> {
    let (workers, oriented) = tokio::join!(workers, sections);
    for line in workers {
        println!("{line}");
    }
    oriented
}

/// THE BACKLOG'S INFLOW AGAINST ITS OUTFLOW (backlog eaa23544): the
/// week's filings and closures, then each day's, from the one read that
/// counts them (`/api/jobs/daily-flow`). An answer that is not the week
/// this verb asked for prints as unavailable, never as a count.
fn backlog_flow_lines(
    report: boss_jobs::port::JobFlowReport,
    through: chrono::NaiveDate,
) -> Vec<String> {
    const DAYS: usize = 7;
    let expected = (0..DAYS)
        .rev()
        .map(|n| through.checked_sub_signed(chrono::Duration::days(n as i64)));
    if report.kind != "backlog-item"
        || report.partition != "real"
        || report.days.len() != DAYS
        || !report
            .days
            .iter()
            .zip(expected)
            .all(|(row, day)| Some(row.day) == day && row.filed >= 0 && row.closed >= 0)
    {
        return vec![
            "  BACKLOG FLOW — unavailable: answer does not match the requested real UTC week"
                .into(),
        ];
    }
    let filed: i64 = report.days.iter().map(|row| row.filed).sum();
    let closed: i64 = report.days.iter().map(|row| row.closed).sum();
    let mut lines = vec![format!(
        "  BACKLOG FLOW — real backlog, {DAYS} UTC days: {filed} filed / {closed} closed \
         (today may be partial; an alarm's item counts as a filing)"
    )];
    lines.extend(report.days.into_iter().map(|row| {
        format!(
            "    {}  {} filed / {} closed",
            row.day, row.filed, row.closed
        )
    }));
    lines
}

async fn read_personal_assignments<F, Fut>(get: F, caller: &str) -> Result<Value, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    crate::top_board::read_display_queue(get, caller, true).await
}

fn shared_role_lines(read: &Result<Value, String>, all: bool) -> Vec<String> {
    let body = match read {
        Ok(body) => body,
        Err(why) => return vec![format!("  SHARED ROLE WORK — unread: {why}")],
    };
    let ids = crate::top_board::for_ids(body);
    let mut rows: Vec<_> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| !crate::top_board::personal_assignment(row, &ids))
        .collect();
    rows.sort_by_key(|row| crate::top_board::priority_rank(row));
    let (unassigned, peer): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|row| row["step"]["assignee_id"].is_null());
    let mut lines = vec![format!(
        "  SHARED ROLE WORK — {} unassigned role step(s), {} active step(s) held by peers",
        unassigned.len(),
        peer.len(),
    )];
    for (label, rows) in [("Unassigned", unassigned), ("Held by peers", peer)] {
        if rows.is_empty() {
            continue;
        }
        lines.push(format!("    {label}"));
        let shown = if all { rows.len() } else { rows.len().min(12) };
        for row in rows.iter().take(shown) {
            let packet = row["job_id"].as_str().unwrap_or("");
            let title = row["job_title"]
                .as_str()
                .unwrap_or("?")
                .chars()
                .take(MY_WORK_TITLE_CHARS)
                .collect::<String>();
            let slug = row["step"]["spec_slug"].as_str().unwrap_or("?");
            let holder = row["step"]["assignee_id"].as_str();
            let role = row["step"]["metadata"][boss_jobs::audience::AUTHORITY_ROLE_KEY]
                .as_str()
                .unwrap_or("?");
            let owner = holder.map_or_else(
                || format!("unassigned ({role})"),
                |holder| format!("active with {}", holder.escape_default()),
            );
            lines.push(format!(
                "      {} {slug} {title} — {owner}",
                &packet[..8.min(packet.len())],
            ));
        }
        if shown < rows.len() {
            lines.push(format!(
                "      … {} more — use boss orient --all",
                rows.len() - shown
            ));
        }
    }
    lines
}

async fn freshness_ref_lines(repo: &std::path::Path) -> Vec<String> {
    match read_freshness_refs(repo).await {
        Ok((0, _)) => Vec::new(),
        Ok((count, names)) => {
            let mut lines = vec![format!(
                "  FRESHNESS REFS — {count} private refs present, showing {} (active reads may hold them)",
                names.len()
            )];
            lines.extend(names.into_iter().map(|name| format!("    {name}")));
            lines
        }
        Err(why) => vec![format!("  FRESHNESS REFS — unread: {why}")],
    }
}

async fn read_freshness_refs(repo: &std::path::Path) -> Result<(usize, Vec<String>)> {
    use anyhow::Context as _;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt as _, BufReader};

    // A local count only. Names can belong to a live freshness read, so
    // this census never classifies or removes an individual ref.
    let mut child = tokio::process::Command::new("git")
        .current_dir(repo)
        .args([
            "for-each-ref",
            "--format=%(refname)",
            crate::freshness::PRIVATE_REFS,
        ])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting git for-each-ref")?;
    let mut refs = BufReader::new(
        child
            .stdout
            .take()
            .context("opening the private-ref list")?,
    );
    let mut line = Vec::new();
    let mut count = 0;
    let mut names = Vec::new();
    while refs.read_until(b'\n', &mut line).await? != 0 {
        count += 1;
        if names.len() < 5 {
            let name = line.strip_suffix(b"\n").unwrap_or(&line);
            names.push(String::from_utf8_lossy(name).into_owned());
        }
        line.clear();
    }
    let status = child.wait().await?;
    anyhow::ensure!(status.success(), "git for-each-ref ended with {status}");
    Ok((count, names))
}

pub async fn run(all: bool) -> Result<()> {
    let workers = workers_or_stopped(worker_inventory_helper(), WORKER_INVENTORY_LIMIT)?;
    sections_beside_workers(sections(all), workers).await
}

async fn sections(all: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;

    println!("boss orient — the approach, before you build");
    println!(
        "  jobs api  {}",
        std::env::var("BOSS_JOBS_URL").unwrap_or_default()
    );
    // The tool reading the approach must say what IT is: a binary that
    // lags main runs older verbs silently (895c9a3b).
    let built = crate::built_from::built_from();
    let main = crate::built_from::origin_main_head();
    let ancestry = main
        .as_deref()
        .map(|m| crate::built_from::ancestry(built, m))
        .unwrap_or(crate::built_from::Ancestry::Unknown);
    println!(
        "{}",
        crate::built_from::freshness_line(built, main.as_deref(), ancestry)
    );

    // THE MEMORY INDEX — the session's other instrument, measured
    // against a declared budget (4ea1b28c). It sits here, beside the
    // binary's own freshness and above every lane, because it is a
    // statement about what this session was HANDED rather than about the
    // yard: an agent reading a truncated index does not know it is
    // reading one, and the harness that cut it says nothing. Loud when
    // over, quiet-but-numbered when under, and never fatal.
    for line in crate::memory_index::report() {
        println!("{line}");
    }

    // REPORTING TO — who reads this session's reports, their company
    // address and their timezone, from the people and locations
    // registries rather than from agent memory (backlog 2de32950). Beside
    // the memory index for the same reason: it is about what this
    // session is handed, and it prints before any lane can fail.
    for line in crate::reporting_to::section(&http).await {
        println!("{line}");
    }

    for line in crate::company_outcomes::section() {
        println!("{line}");
    }

    // SESSIONS — every open work-session and the working window its
    // packet carries (backlog 37e3295c): on 2026-10-19 both factory
    // sessions wound down on an hour said in chat, and neither could
    // read the other's end. The conductor reads the other session's
    // window here, from the record.
    for line in crate::session_window::section(&http).await {
        println!("{line}");
    }

    // HANDOFF — the handoff on the caller's own two newest
    // work-sessions, in full, and each item it names with that item's
    // own (design b40008a0, backlog bb8e56e8): a waking session used to
    // find its predecessor in a raw list and choose the key by hand.
    for line in crate::handoff::section(&http).await {
        println!("{line}");
    }

    // THE DOOR — the dev pod's ssh door as the record last judged it,
    // from the forge's observation of it (backlog e6406701; incident
    // 55d001b0: both doors dark ~36h and a person found it). Beside
    // REPORTING TO because it, too, is about the session's own ground:
    // the door into the pod this verb usually runs in.
    let door = crate::sor_client::api(&http, reqwest::Method::GET, crate::door::READ, None)
        .await
        .and_then(rows)
        .map(|r| r.into_iter().next())
        .map_err(|e| e.to_string());
    for line in crate::door::lines(&door, boss_clock_client::wall_now()) {
        println!("{line}");
    }

    // THE REGIONS — the map's numbers, from the server's one definition
    // (design 0524fc95). A server without the read (older than this
    // verb) says so and the approach still prints; the lanes below are
    // unchanged and still list what is there.
    println!();
    let regions = api(&http, reqwest::Method::GET, "/api/yard/regions", None).await;
    match &regions {
        Ok(Some(map)) => {
            for line in region_lines(map) {
                println!("{line}");
            }
            println!("{}", stranded_builds_line(map));
            // The HUD's rows and machine cell, from the same payload
            // (design 00774ca8): the whole system, after its parts.
            println!();
            for line in third_lines(map) {
                println!("{line}");
            }
        }
        Ok(None) => {
            println!("  REGIONS — unavailable: the read answered nothing");
            println!("{}", stranded_builds_line(&Value::Null));
        }
        Err(e) => {
            println!("  REGIONS — unavailable: {e}");
            println!("{}", stranded_builds_line(&Value::Null));
        }
    }

    // D6 has one server-computed binding answer, including its actual basis.
    println!();
    match api(&http, reqwest::Method::GET, "/api/claims", None).await {
        Ok(Some(reading)) => {
            for line in claims_lines(&reading) {
                println!("{line}");
            }
            let share = outcome_claims::line(&reading, |path| {
                let http = &http;
                async move { api(http, reqwest::Method::GET, &path, None).await }
            })
            .await;
            println!("{share}");
        }
        Ok(None) => println!("  CLAIMS — unavailable: the read answered nothing"),
        Err(error) => println!("  CLAIMS — unavailable: {error}"),
    }

    // What stands in front of each constraint, the number every seat reads
    // before a builder dispatch (backlog f8ae2894).
    for line in feed::lines(&api(&http, reqwest::Method::GET, feed::PATH, None).await) {
        println!("{line}");
    }

    let through = boss_clock_client::wall_now().date_naive();
    let flow_path =
        format!("/api/jobs/daily-flow?kind=backlog-item&partition=real&days=7&through={through}");
    let flow = api(&http, reqwest::Method::GET, &flow_path, None).await;
    match flow {
        Ok(Some(value)) => match serde_json::from_value(value) {
            Ok(report) => {
                for line in backlog_flow_lines(report, through) {
                    println!("{line}");
                }
            }
            Err(error) => println!("  BACKLOG FLOW — unavailable: {error}"),
        },
        Ok(None) => println!("  BACKLOG FLOW — unavailable: the read answered nothing"),
        Err(error) => println!("  BACKLOG FLOW — unavailable: {error}"),
    }

    // THE TOP BOARD (backlog 74569e94, design ea906603): what outranks
    // regular order and what happens next, off the same regions payload
    // the page's top board reads, and what needs the actor running this
    // — the strict assignment read MY WORK below lists in full.
    let caller = crate::identity::caller();
    let personal = match &caller {
        Some(caller) => {
            let http = &http;
            Some(
                read_personal_assignments(
                    |path| async move { api(http, reqwest::Method::GET, &path, None).await },
                    &caller.id,
                )
                .await,
            )
        }
        None => None,
    };
    let personal_body = personal.as_ref().and_then(|read| read.as_ref().ok());
    let identities = personal_body.map(crate::top_board::for_ids);
    let caller_ids = identities.as_deref().unwrap_or_default();
    // Every car, read ONCE and HERE, before the board (backlog e7f3ed8c):
    // OUTRANKS and NEEDS YOU print a claim a car carries as that car, in
    // MY WORK's words, rather than as STALLED — on 2026-10-10 most urgent
    // items the board called stalled had a car held at the dock. Read as
    // a result so the board still prints when the read fails, and says
    // so; the lanes below that need the cars take the error then.
    let cars_read = crate::sor_client::all_cars(&http).await;
    let carried = match &cars_read {
        Ok(cars) => {
            let gates = car_gate::read(cars, |path| {
                let http = &http;
                async move { api(http, reqwest::Method::GET, &path, None).await }
            })
            .await;
            carried_items(cars, &gates, caller_ids)
        }
        Err(e) => {
            println!(
                "\n  (cars unread: {e:#} — a STALLED claim on the board may be one a car carries)"
            );
            crate::top_board::Carried {
                unread: true,
                ..Default::default()
            }
        }
    };
    let board_now = boss_clock_client::wall_now();
    let unread_map = |what: &str| match &regions {
        Ok(_) => format!("  {what} — unread: the regions read answered nothing"),
        Err(e) => format!("  {what} — unread: {e}"),
    };
    println!();
    match &regions {
        Ok(Some(map)) => {
            for line in crate::top_board::outranks_lines(map, &carried) {
                println!("{line}");
            }
        }
        _ => println!("{}", unread_map("OUTRANKS REGULAR ORDER")),
    }
    match &personal {
        Some(read) => {
            for line in crate::top_board::needs_you_lines(read, &carried) {
                println!("{line}");
            }
        }
        None => println!(
            "  NEEDS YOU — REFUSED: nothing names the actor running this command (see MY WORK)"
        ),
    }
    match api(&http, reqwest::Method::GET, "/api/flags?open=true", None).await {
        Ok(Some(body)) => {
            for line in open_flag_lines(&body, boss_clock_client::wall_now(), all) {
                println!("{line}");
            }
        }
        Ok(None) => println!("  OPEN FLAGS — unread: the flags read answered nothing"),
        Err(error) => println!("  OPEN FLAGS — unread: {error}"),
    }
    match &regions {
        Ok(Some(map)) => {
            for line in crate::top_board::next_up_lines(map, board_now) {
                println!("{line}");
            }
        }
        _ => println!("{}", unread_map("NEXT UP")),
    }

    // THE BORDERS — what moves BETWEEN those regions (design d2154293):
    // the crossing rate, the queue standing at each border, and the
    // machine that moves it. An older server without the read says so
    // and the approach still prints.
    println!();
    match api(&http, reqwest::Method::GET, "/api/yard/borders", None).await {
        Ok(Some(map)) => {
            for line in border_lines(&map) {
                println!("{line}");
            }
        }
        Ok(None) => println!("  BORDERS — unavailable: the read answered nothing"),
        Err(e) => println!("  BORDERS — unavailable: {e}"),
    }

    // Trains in transit.
    let trains = rows(
        api(
            &http,
            reqwest::Method::GET,
            "/api/jobs?kind=pr-train&status=open&limit=10&full=true",
            None,
        )
        .await?,
    )?;
    let (moving, before): (Vec<&Value>, Vec<&Value>) = trains.iter().partition(|t| in_transit(t));
    println!("\n  IN TRANSIT — {} train(s)", moving.len());
    for t in moving {
        println!("{}", in_transit_line(t));
    }
    // A train not yet merged is made up at the dock or under test at the
    // gates (car R1): named here, beside the lane, never dropped — its
    // gate, when one runs, is the GATING lane's train under test below.
    if !before.is_empty() {
        println!(
            "  BEFORE THE TRACK — {} train(s), made up at the dock or under test at the gates",
            before.len()
        );
        for t in before {
            println!("{}", before_the_track_line(t, board_now));
        }
    }
    println!(
        "{}",
        main_proven_line(&http, main.as_deref(), board_now).await
    );

    // Gates running now.
    let gating = crate::train::list_all_pages(|offset| {
        let http = &http;
        async move {
            api(
                http,
                reqwest::Method::GET,
                &format!(
                    "/api/jobs?kind=gate-run&status=open&full=true&limit={}&offset={offset}",
                    crate::train::PAGE_LIMIT
                ),
                None,
            )
            .await
        }
    })
    .await?;
    // A marked filing is neither a legacy queue place nor a native Job.
    let now = boss_clock_client::wall_now();
    let (filings, gating): (Vec<_>, Vec<_>) = gating
        .into_iter()
        .partition(|run| crate::gate::unsubmitted_filing(run, now).is_some());
    if !filings.is_empty() {
        println!("\n  UNSUBMITTED FILINGS");
        for line in filings
            .iter()
            .filter_map(|run| unsubmitted_filing_report(run, now))
        {
            println!("{line}");
        }
    }
    // A QUEUED run is not gating: it is waiting for a slot and has no
    // Job at all (boss_jobs::yard::QUEUED_AT). Reporting it as GATING
    // would overstate what the node is doing by exactly the number of
    // builders standing in line.
    let (waiting, running): (Vec<&Value>, Vec<&Value>) = gating.iter().partition(|g| {
        g.get("metadata")
            .is_some_and(boss_jobs::gate_reservation::waiting_for_native)
            || !md_str(g, boss_jobs::yard::QUEUED_AT).is_empty()
    });
    // The yard's reading of the bays: each run's queued and running ages
    // and the median running time (backlog 4d088a7e). A whole yard read
    // establishes an empty gate line. The older wire default of an
    // absent queue deserializing as empty cannot establish it.
    let (bays, whole_yard): (Result<boss_jobs::yard::Gates, String>, bool) =
        match api(&http, reqwest::Method::GET, "/api/yard/status", None).await {
            Ok(Some(v)) => {
                let yard = v.get("data").unwrap_or(&v);
                let bays = yard
                    .get("gates")
                    .cloned()
                    .ok_or_else(|| "the yard status carries no gates".to_string())
                    .and_then(|g| serde_json::from_value(g).map_err(|e| e.to_string()));
                (bays, whole_gate_queue(yard))
            }
            Ok(None) => (Err("the yard status answered nothing".into()), false),
            Err(e) => (Err(format!("{e:#}")), false),
        };
    println!("\n  GATING — {} run(s)", running.len());
    // THE GATES HOLD, first in the lane (backlog 95401d82): whether the
    // automata may launch at all is the first thing the lane answers.
    let hold = api(&http, reqwest::Method::GET, &crate::gate_hold::path(), None)
        .await
        .and_then(rows)
        .map(|r| crate::gate_hold::standing(&r))
        .map_err(|e| format!("{e:#}"));
    println!(
        "{}",
        crate::gate_hold::orient_line(&hold, boss_clock_client::wall_now())
    );
    for g in &running {
        let id = g.get("id").and_then(Value::as_str).unwrap_or_default();
        println!("    {}{}", gating_line(g, &trains), gate_times(id, &bays));
    }
    // A PLACE NOBODY HOLDS IS NOT A QUEUE. The two readings are the
    // system of record's own: `queue_order` is every place a live
    // process is still heartbeating for, and `abandoned_places` is the
    // rest of the marked runs — one definition, split (§9a). Wall time,
    // because the heartbeat that keeps a place is wall-stamped by the
    // waiter; `wall_now()` is the sanctioned source (the no-wallclock
    // lint's rule 1) and keeps this read-only verb's signature out of
    // the contended boundary in main.rs.
    let in_line = queue_order(&gating, now, crate::gate::QUEUE_PLACE_TTL_SECS);
    let abandoned = abandoned_places(&gating, now, crate::gate::QUEUE_PLACE_TTL_SECS);
    // The car gates' age bound, off the policy the supervisor and the
    // dock order by (backlog 7c2ad89b); read only when something waits,
    // and an unread policy marks nothing rather than guessing a number.
    let bound_mins = if waiting.is_empty() {
        None
    } else {
        api(
            &http,
            reqwest::Method::GET,
            "/api/delivery/policy/train-conductor",
            None,
        )
        .await
        .ok()
        .flatten()
        .and_then(|v| {
            serde_json::from_value::<boss_jobs::delivery::DeliveryPolicyRow>(
                v.get("data").unwrap_or(&v).clone(),
            )
            .ok()
        })
        .map(|row| i64::from(row.car_gate_age_bound_mins))
    };
    // ONE lane of packets (backlog e1943ef0): see `queued_lane`.
    for line in queued_lane(
        &waiting,
        &in_line,
        bays.as_ref().ok().map(|b| b.queued.as_slice()),
        &trains,
        now,
        bound_mins,
        whole_yard,
    ) {
        println!("{line}");
    }
    // Which of them main already holds — asked only when there is a
    // strand, after the same quiet fetch of main `boss gate`'s landed
    // guard makes, so the content comparison has main's objects. Every
    // probe may fail, and a failure is Unknown: the place keeps its
    // recovery rather than being called landed (backlog e9cdd83f).
    let landed: BTreeMap<String, String> = if abandoned.is_empty() {
        BTreeMap::new()
    } else {
        let _ = crate::git_auth::command()
            .args(["fetch", "--quiet", "origin", "main"])
            .status();
        abandoned
            .iter()
            .filter_map(|p| {
                superseded_by_main(p, |target| {
                    crate::merged::verdict(&crate::merged::observe(".", "origin", target))
                })
                .map(|how| (p.packet.clone(), how))
            })
            .collect()
    };
    // Every car, paged on `total` (backlog 10776b6c): the shed, the
    // dock's held and troubled lanes and the stranded cross-ref all read
    // this list, and one bare `limit=800` page would have dropped the
    // oldest landed cars out of all four silently once the yard passed
    // 800. Needed by HERE, before the abandoned lines, because a place
    // whose head a car already carries green is withdrawn rather than
    // recovered — the twin-car guard's own question, asked through its
    // own function (backlog b1c82a82). Read once above the top board
    // (backlog e7f3ed8c); a failed read stops the verb here, as it did.
    let cars = cars_read?;
    let vouched: BTreeMap<String, crate::gate::Vouch> = abandoned
        .iter()
        .filter_map(|p| {
            crate::gate::vouching_car(&p.branch, &p.sha, &cars).map(|v| (p.packet.clone(), v))
        })
        .collect();
    for line in abandoned_report(&abandoned, &landed, &vouched) {
        println!("{line}");
    }

    // Stranded greens: gated, never parked — the census cross-ref, not a
    // second definition (§9a). A gate-run CLOSES on its verdict, so this
    // reads closed ones; a status=open query cannot see them. Windowed
    // in DAYS, not by count, and the page judged against `total` — see
    // [`stranded_gate_runs_query`] for the held green a count hid.
    let stranded_body = api(
        &http,
        reqwest::Method::GET,
        &stranded_gate_runs_query(),
        None,
    )
    .await?;
    let stranded_total = stranded_body
        .as_ref()
        .and_then(|b| b.get("total"))
        .and_then(Value::as_i64);
    let gate_runs = rows(stranded_body)?;
    let stranded_cut = cut_note(stranded_total, gate_runs.len());
    // Held greens: read BY THE HOLD, so a hold is seen for as long as it
    // stands, whatever gated after it.
    let held_body = api(&http, reqwest::Method::GET, &held_gate_runs_query(), None).await?;
    let held_total = held_body
        .as_ref()
        .and_then(|b| b.get("total"))
        .and_then(Value::as_i64);
    let held_runs = rows(held_body)?;
    let held_cut = cut_note(held_total, held_runs.len());
    let car_branches: BTreeSet<String> = cars
        .iter()
        .map(|c| md_str(c, "branch").to_string())
        .filter(|b| !b.is_empty())
        .collect();
    let stranded = crate::census::stranded_gate_runs(&gate_runs, &car_branches);
    if stranded.is_empty() {
        println!("\n  STRANDED — none: every green gate became a car");
    } else {
        println!(
            "\n  STRANDED — {} green gate(s) that never became a car (rescue = rebase \
             onto origin/main + re-gate; never rebuild blind):",
            stranded.len()
        );
        let car_ids: std::collections::BTreeMap<String, String> = cars
            .iter()
            .filter_map(|c| {
                let b = md_str(c, "branch");
                let id = c.get("id")?.as_str()?;
                (!b.is_empty()).then(|| (b.to_string(), id.to_string()))
            })
            .collect();
        for b in &stranded {
            match half_done_rerail(b, &car_ids) {
                Some(line) => println!("    {b}  {line}"),
                None => println!("    {b}"),
            }
        }
    }
    if let Some(cut) = &stranded_cut {
        println!("    (read {cut} gate-runs in the week — the rest were not cross-referenced)");
    }

    // Held greens: gated green, no car, and an operator's hold — the
    // deliberate half of the stranded predicate. A brake on is not an
    // alarm; an invisible brake is (2fa96d34).
    let held_greens = held_greens(&held_runs, &car_branches);
    if held_greens.is_empty() {
        println!("\n  HELD GREENS — none: no green gate is held before parking");
    } else {
        println!(
            "\n  HELD GREENS — {} green gate(s) held off the dock on purpose (release = \
             re-gate with the --park-* intent; never rebuild one blind):",
            held_greens.len()
        );
        for (branch, reason) in &held_greens {
            println!("    {branch}  —  {reason}");
        }
    }
    if let Some(cut) = &held_cut {
        println!("    (read {cut} held gate-runs — the rest were not cross-referenced)");
    }

    // Flakes: reds that went green at the same head, by check — read
    // off the week of gate-runs already fetched above, so the count
    // costs no second read and names the same window (36cc4913).
    println!("{}", flakes_line(&gate_runs));
    if let Some(cut) = &stranded_cut {
        println!("    (read {cut} gate-runs in the week — the rest were not counted)");
    }

    // Orphans: forge heads no packet claims (281f9842 — 60 of 80 the
    // day this was measured). The claimed set is every branch any
    // fetched packet names: cars, gate-runs open and closed. Reading
    // the forge needs git rather than the jobs api, and a workstation
    // without the remote must still orient — so a failed read prints
    // WHY and skips, it never fails the verb.
    let mut claimed = car_branches.clone();
    claimed.extend(
        gate_runs
            .iter()
            .chain(held_runs.iter())
            .chain(gating.iter())
            .map(|g| md_str(g, "branch").to_string())
            .filter(|b| !b.is_empty()),
    );
    // The mirror's publish branches are claimed by publish-to-github
    // packets, whose open-pr step records the head — see
    // [`published_heads`] for why the read is not status=open.
    let published = published_heads(&rows(
        api(
            &http,
            reqwest::Method::GET,
            "/api/jobs?kind=publish-to-github&limit=200&full=true",
            None,
        )
        .await?,
    )?);
    match crate::git_auth::command()
        .args(["ls-remote", "--heads", "origin"])
        .output()
    {
        Ok(out) if out.status.success() => {
            let listing = String::from_utf8_lossy(&out.stdout);
            let (orphans, on_forge) = orphans_and_published(&listing, &claimed, &published);
            let forge_ref_heads: BTreeMap<_, _> = listing
                .lines()
                .filter_map(|line| {
                    let (head, git_ref) = line.split_once('\t')?;
                    Some((git_ref.strip_prefix("refs/heads/")?, head))
                })
                .collect();
            if !on_forge.is_empty() {
                println!(
                    "\n  PUBLISHED — {} forge head(s) backing a mirror pull request (stays until \
                     GitHub reports the PR merged or closed; the next publish deletes it):",
                    on_forge.len()
                );
                for (branch, pr_url) in &on_forge {
                    println!("    {branch}  {pr_url}");
                }
            }
            if orphans.is_empty() {
                println!("\n  ORPHANS — none: every forge head is claimed by a packet");
            } else {
                println!(
                    "\n  ORPHANS — {} forge head(s) no packet claims (cannot board; \
                     file a packet or delete the branch):",
                    orphans.len()
                );
                for line in orphan_lines(&orphans, ORPHANS_SHOWN, all) {
                    println!("{line}");
                }
                // A car that landed before a database switch is recorded
                // in the ARCHIVE, where the arrival sweep never looks, so
                // its branch stays an orphan forever (dfd83788: 50 of them
                // on 2026-09-17). The door that reads the archive's
                // records and applies the sweep's own rule is a forge
                // verb; name it here, or the operator deletes by hand.
                println!(
                    "    landed before a database switch? the archive decides: \
                     boss ops forge sweep-archive-branches --wait -- --dry-run boss <archive-db>"
                );
            }
            // RESIDUE (L3, acedf981): the inverse cross-ref. Orphans are
            // forge heads no packet claims; residue is open car packets
            // whose branch is GONE — landed via a twin, abandoned, or
            // stuck — excluding the normal landed-awaiting-proof state.
            let forge_heads = forge_ref_heads
                .keys()
                .map(|branch| (*branch).to_string())
                .collect();
            let open_cars: Vec<(String, String)> = cars
                .iter()
                .filter(|c| c.get("status").and_then(Value::as_str) == Some("open"))
                .map(|c| (md_str(c, "branch").to_string(), at_step(c)))
                .collect();
            let residue = residue_cars(&open_cars, &forge_heads);
            if residue.is_empty() {
                println!(
                    "\n  RESIDUE — none: every open car still has a forge branch (or is landed-awaiting-proof)"
                );
            } else {
                println!(
                    "\n  RESIDUE — {} open car(s) whose forge branch is GONE (likely landed via a twin or abandoned; close the packet, or `boss merged <branch>` — see the left-behind-twin trap):",
                    residue.len()
                );
                for b in &residue {
                    println!("    {b}");
                }
            }
            // UNPUSHED WORK (backlog aa4452ff): the third cross-ref, and
            // the one no packet or forge head starts from — commits in an
            // agent worktree that reached neither, judged against the same
            // forge heads and claimed set as ORPHANS above.
            for line in
                crate::unpushed::section(&forge_heads, &claimed, boss_clock_client::wall_now(), all)
            {
                println!("{line}");
            }
            let replay_conflicts = witnessed_dock_replay_conflicts(&cars, &forge_ref_heads);
            if !replay_conflicts.is_empty() {
                println!(
                    "\n  DOCK REPLAY CONFLICTS — {} parked car(s) at the observed forge heads:",
                    replay_conflicts.len()
                );
                let stamps = futures::future::join_all(
                    replay_conflicts
                        .iter()
                        .take(DOCK_REPLAY_AUDIT_CARS)
                        .map(|(car, _)| {
                            dock_replay_stamp_event(car, &forge_ref_heads, async |path| {
                                api(&http, reqwest::Method::GET, path, None).await
                            })
                        }),
                )
                .await;
                for (index, (_, line)) in replay_conflicts.into_iter().enumerate() {
                    println!(
                        "{line}  —  {}",
                        dock_replay_stamp_diagnostic(stamps.get(index))
                    );
                }
            }
        }
        // The forge heads are what UNPUSHED WORK is judged against too, so
        // the skip names it: a section that vanishes silently reads as a
        // section with nothing to say.
        Ok(out) => println!(
            "\n  ORPHANS, RESIDUE, UNPUSHED WORK — skipped: git ls-remote failed ({})",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("no stderr")
        ),
        Err(e) => {
            println!("\n  ORPHANS, RESIDUE, UNPUSHED WORK — skipped: could not run git ({e})")
        }
    }

    // The dock.
    let dock = api(
        &http,
        reqwest::Method::GET,
        "/api/stations/loading-dock/queue",
        None,
    )
    .await?;
    let dock_total = dock
        .as_ref()
        .and_then(|d| d.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let release_phase = dock
        .as_ref()
        .and_then(|dock| dock.get("release_phase"))
        .map(|rows| serde_json::from_value::<Vec<boss_jobs::yard::DockReleaseRow>>(rows.clone()))
        .transpose()?
        .unwrap_or_default();
    // Read once, and refused if it is not a list: "0 car(s) parked"
    // from a dark door is the empty-yard answer (7b7e0529).
    let dock = rows(dock)?;
    match unanswered_bundle_members(async |path| api(&http, reqwest::Method::GET, path, None).await)
        .await
    {
        Ok(lines) if !lines.is_empty() => {
            println!(
                "\n  BUNDLE MEMBER COVERAGE AT PARENT CLOSE — {} open:",
                lines.len()
            );
            for line in lines {
                println!("{line}");
            }
        }
        Ok(_) => {}
        Err(error) => println!("\n  BUNDLE MEMBER COVERAGE AT PARENT CLOSE — unread: {error}"),
    }
    println!("\n  DOCK — {dock_total} car(s) parked");
    for c in &dock {
        println!(
            "    {}",
            c.get("title").and_then(Value::as_str).unwrap_or("?")
        );
    }

    // HELD ON THE DOCK — cars standing there that cannot board. The
    // queue lens above no longer lists them (36c3d4ca), so without this
    // they appear nowhere in the one read a session runs first, and their
    // branches read as orphans or residue instead of as work waiting on a
    // named action. A brake deliberately on is not an alarm — but an
    // invisible brake is.
    let held = held_dock_cars(&cars, &release_phase);
    if held.is_empty() {
        if release_phase.is_empty() {
            println!("  HELD — none: every car on the dock can board");
        } else {
            println!("  HELD — none outside the Release phase");
        }
    } else {
        println!(
            "  HELD — {} car(s) ON the dock that cannot board (a hold: release = clear \
             `hold` on the review step; a red dock re-gate: the line names its repair; \
             never rebuild one blind):",
            held.len()
        );
        for (branch, reason) in &held {
            println!("    {branch}  —  {reason}");
        }
    }
    if !release_phase.is_empty() {
        println!(
            "  RELEASE STEPS AT THE DOCK — {} car(s):",
            release_phase.len()
        );
        for row in release_phase {
            let car = row.car.branch.as_deref().unwrap_or(&row.car.title);
            println!("    {car}  —  {}", row.reasons.join(" · "));
        }
    }

    // SKIPPED REPEATEDLY — a car the assembled tree keeps refusing.
    // Nothing prints for a healthy dock: one skip is routine and a line
    // on every one of them is noise on a normal occurrence. What has no
    // surface at all is REPETITION, and that is what cost seven hours on
    // 2026-09-22 (backlog 94896e74) — the conductor named the conflict
    // every window and no read an operator runs carried the count.
    let troubled = troubled_dock_cars(&cars);
    if !troubled.is_empty() {
        println!(
            "  SKIPPED REPEATEDLY — {} car(s) refused {TROUBLED_SKIPS}+ consecutive \
             boardings (repair: boss rerail <car>, which stops for you on a real conflict):",
            troubled.len()
        );
        for (branch, skips, reason) in &troubled {
            println!("    {branch}  —  skipped {skips}x  —  {reason}");
        }
    }

    // LEFT BEHIND — a car the DOCK keeps holding while trains leave; the
    // same cars the conductor's left-behind alarm is filed for, at the
    // same count (backlog 7919fdcc, item 10).
    let left = left_behind_dock_cars(&cars);
    if !left.is_empty() {
        println!(
            "  LEFT BEHIND — {} car(s) the dock has held through {}+ consecutive departures \
             (the conductor files an urgent LEFT BEHIND alarm at this count; the reason names the repair):",
            left.len(),
            crate::train::LEFT_BEHIND_ALARM_TRAINS
        );
        for (branch, trains, reason) in &left {
            println!("    {branch}  —  left behind {trains}x  —  {reason}");
        }
    }

    // CANNOT BOTH BOARD — the conductor's merge preview, read (5c567c27).
    // Each car of a pair merges clean onto main alone; together one is
    // left at assembly. Named at the first tick after the second parks,
    // not nine hours later at the boarding that discovers it.
    let pairs = unboardable_pairs(&cars);
    if !pairs.is_empty() {
        println!(
            "  CANNOT BOTH BOARD — {} pair(s) of dock cars that conflict with each other \
             (land one, then boss rerail the other onto the main it landed on; rerailing \
             both at once recreates the conflict):",
            pairs.len()
        );
        for (a, b, files) in &pairs {
            println!("    {a}  x  {b}  —  {}", files.join(", "));
        }
    }

    // CONFLICTS WITH MAIN — the preview's other half, read (20d0d717).
    // Not FRESHNESS: a car behind main is repaired by a re-gate, a car
    // that conflicts with it only by a rerail.
    // A moved car head or a changed or unreadable forge main makes the
    // preview stale. Keep it outside the section that suggests a repair.
    let (off_main, stale_previews): (Vec<MainConflict>, Vec<MainConflict>) =
        conflicts_with_main(&cars, main.as_deref())
            .into_iter()
            .partition(|c| c.current);
    let now = boss_clock_client::wall_now();
    if !off_main.is_empty() {
        println!(
            "  CONFLICTS WITH MAIN — {} dock car(s) that no longer merge onto main \
             (repair: boss rerail <car>, which stops for you on a real conflict):",
            off_main.len()
        );
        for c in &off_main {
            println!("{}", main_conflict_line(c, now));
        }
    }
    if !stale_previews.is_empty() {
        println!(
            "  MERGE PREVIEW STALE — {} dock car(s) whose conflict preview lacks matching \
             current heads (await the conductor's next measurement):",
            stale_previews.len()
        );
        for c in &stale_previews {
            println!("{}", main_conflict_line(c, now));
        }
    }

    // MY WORK reuses the qualified personal read from the top board.
    let my_rows = personal_body
        .and_then(|body| body["data"].as_array())
        .map_or(&[][..], Vec::as_slice);
    // The open overdue-real-work alarms (078ddcb0), which MY WORK leads
    // with. Read whenever an identity is, and narrowed on the key the
    // handler writes — a handful at most, so a page that does not hold
    // the whole `total` is SAID rather than read as all of them.
    let mut overdue_alarms: Vec<Value> = Vec::new();
    if identities.is_some() {
        use boss_dispatcher_handlers::handlers::jobs_agent_step_overdue::STEP_KEY;
        let body = api(
            &http,
            reqwest::Method::GET,
            &format!("/api/jobs?kind=backlog-item&status=open&metadata_has={STEP_KEY}&limit=200"),
            None,
        )
        .await?;
        let total = body
            .as_ref()
            .and_then(|b| b.get("total"))
            .and_then(Value::as_u64);
        overdue_alarms = rows(body)?;
        if total.is_none_or(|t| t > overdue_alarms.len() as u64) {
            println!(
                "  (overdue alarms: read {} of total {total:?} — the OVERDUE block below is partial)",
                overdue_alarms.len()
            );
        }
    }
    println!();
    match &personal {
        // The read failed: say so, and print no queue in its place —
        // an empty section would read as "nothing is yours".
        Some(Err(why)) => println!("  MY WORK — unread: {why}"),
        _ => {
            for line in my_work_section(
                identities.as_deref(),
                my_rows,
                &carried,
                &overdue_alarms,
                now,
            ) {
                println!("{line}");
            }
        }
    }

    // FRESHNESS (L2, acedf981) — parked and stranded branches whose
    // base has fallen behind origin/main. A car cut from an old main
    // merges clean and reverts the trains, so a green gate on a stale
    // base is a re-gate, not a boarding. Needs the objects (merge-base),
    // so it fetches; like ORPHANS, a failed read prints WHY and skips
    // rather than failing the verb.
    let mut fresh_targets: Vec<String> = dock
        .iter()
        .map(|c| md_str(c, "branch").to_string())
        .filter(|b| !b.is_empty())
        .collect();
    fresh_targets.extend(stranded.iter().cloned());
    // A held car is still a car: the longer a hold lasts the further its
    // base falls behind, and a stale base merges clean and reverts the
    // train ([[parked-cars-go-stale]]). It has to be re-gated before it is
    // released, so it belongs in the freshness check beside the parked.
    fresh_targets.extend(held.iter().map(|(b, _)| b.clone()));
    // A held GREEN too: it has no car yet, but the same hold keeps its
    // base falling behind, and releasing it is a re-gate.
    fresh_targets.extend(held_greens.iter().map(|(b, _)| b.clone()));
    fresh_targets.sort();
    fresh_targets.dedup();
    if !fresh_targets.is_empty() {
        match crate::git_auth::command()
            .args(["fetch", "-q", "origin"])
            .output()
        {
            Ok(out) if out.status.success() => {
                let checks: Vec<(String, Option<i32>)> = fresh_targets
                    .iter()
                    .map(|b| {
                        let code = crate::git_auth::command()
                            .args([
                                "merge-base",
                                "--is-ancestor",
                                "origin/main",
                                &format!("origin/{b}"),
                            ])
                            .output()
                            .ok()
                            .and_then(|o| o.status.code());
                        (b.clone(), code)
                    })
                    .collect();
                let behind = bases_behind(&checks);
                if behind.is_empty() {
                    println!(
                        "\n  FRESHNESS — every parked/stranded branch is based on current origin/main"
                    );
                } else {
                    println!(
                        "\n  FRESHNESS — {} branch(es) based BEHIND origin/main (re-gate before \
                         boarding; a stale base merges clean and reverts the train):",
                        behind.len()
                    );
                    for b in behind {
                        println!("    {b}");
                    }
                }
            }
            Ok(out) => println!(
                "\n  FRESHNESS — skipped: git fetch failed ({})",
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .next()
                    .unwrap_or("no stderr")
            ),
            Err(e) => println!("\n  FRESHNESS — skipped: could not run git ({e})"),
        }
    }

    for line in freshness_ref_lines(std::path::Path::new(".")).await {
        println!("{line}");
    }

    // BUNDLES (5449111c) — a versioned bundle file the live lineage has
    // moved past. An author bumps the version FROM THE FILE, so a file
    // behind live turns "bump the version" into a collision the seed
    // refuses — and the gate, which reads only files, stays green. Said
    // here, at session start, before anyone bumps; the judgement is the
    // boot seed's own decision table, run dry against the live rows.
    for line in crate::bundle_lineage::bundles_section(&http).await {
        println!("{line}");
    }

    // THE SHED — landed cars not yet proven, and what each waits on.
    let shed = shed_lines(&cars);
    if shed.is_empty() {
        println!("\n  SHED — empty: every landed car is proven");
    } else {
        println!(
            "\n  SHED — {} landed car(s) awaiting proof (probe pending / waiting on an event / \
             UNPROVEN). Each one it names an item for is HOLDING that item open until it \
             proves — that is where the queue's inflated open count comes from (a7837d81):",
            shed.len()
        );
        for line in &shed {
            println!("{line}");
        }
    }

    // THE LANDED REVIEWS — option A's debt, read (backlog c851ed24):
    // landed cars that owe an independent review, each holding its item
    // open until one completes. After the shed, because the shed's cars
    // are the same landed cars at their proof. The station's own read,
    // refused rather than printed as "none owed" when it is not a list.
    match api(
        &http,
        reqwest::Method::GET,
        &format!(
            "/api/stations/{}/queue",
            boss_jobs::car::LANDED_REVIEW_STATION
        ),
        None,
    )
    .await
    {
        Ok(Some(queue)) if queue.get("data").is_some_and(Value::is_array) => {
            println!();
            for line in
                landed_review_lines(&queue, &cars, caller_ids, now, LANDED_REVIEWS_SHOWN, all)
            {
                println!("{line}");
            }
        }
        Ok(_) => println!(
            "\n  LANDED REVIEWS — unread: the {} station answered no list",
            boss_jobs::car::LANDED_REVIEW_STATION
        ),
        Err(e) => println!("\n  LANDED REVIEWS — unread: {e:#}"),
    }

    // The wider read can drift or fail independently. Print personal
    // work and owed reviews before asking for it.
    println!();
    match &caller {
        Some(caller) => {
            let http = &http;
            let shared = crate::top_board::read_display_queue(
                |path| async move { api(http, reqwest::Method::GET, &path, None).await },
                &caller.id,
                false,
            )
            .await;
            for line in shared_role_lines(&shared, all) {
                println!("{line}");
            }
        }
        None => {
            println!("  SHARED ROLE WORK — REFUSED: nothing names the actor running this command")
        }
    }

    // The checklist this verb exists to make cheap — the load-bearing
    // lines of CLAUDE.md §Engineering Session Startup.
    println!("\n  BEFORE YOU BUILD:");
    println!(
        "    git fetch origin — branch and diff against origin/main, never a stale local main"
    );
    println!(
        "    a packet's claim may already be fixed on main: verify before building (close stale, not rebuild)"
    );
    println!(
        "    a stranded green above may already BE the fix: rescue it, never rebuild it blind"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn freshness_ref_inventory_counts_every_ref_and_samples_five() {
        let repo = boss_testing::scratch_dir("orient-freshness-refs");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        assert!(super::freshness_ref_lines(&repo).await.is_empty());
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        for n in 1..=7 {
            git(&[
                "update-ref",
                &format!("refs/boss-freshness/test-{n}/head"),
                &head,
            ]);
        }
        git(&["update-ref", "refs/boss-freshness-other/test/head", &head]);
        let lines = super::freshness_ref_lines(&repo).await;
        assert!(lines[0].contains("7 private refs present"), "{lines:?}");
        assert!(lines[0].contains("active reads may hold them"), "{lines:?}");
        assert_eq!(lines.len(), 6, "{lines:?}");
        assert!(lines[1].ends_with("refs/boss-freshness/test-1/head"));
        assert!(lines[5].ends_with("refs/boss-freshness/test-5/head"));
        assert_eq!(
            git(&["for-each-ref", "--format=%(refname)", "refs/boss-freshness"])
                .lines()
                .count(),
            7
        );
        let unread = super::freshness_ref_lines(&repo.join("missing")).await;
        assert_eq!(unread.len(), 1, "{unread:?}");
        assert!(unread[0].contains("FRESHNESS REFS — unread"), "{unread:?}");
    }

    #[test]
    fn an_unanswered_bundle_member_names_the_parent_and_closing_car() {
        use boss_jobs::item_bundle::PARENT_CLOSED_UNANSWERED;

        let member = "65d083da-0000-4000-8000-000000000001";
        let parent = "35f828cf-0000-4000-8000-000000000001";
        let car = "98c4dd89-0000-4000-8000-000000000001";
        let at = "2026-12-02T03:58:33+00:00";
        let mut row = serde_json::json!({"title": "Check the remaining rule",
            "picked": {PARENT_CLOSED_UNANSWERED: {"parent": parent, "car": car, "at": at}}});
        assert_eq!(
            super::unanswered_bundle_line(&row, member),
            format!(
                "    {member} Check the remaining rule — parent {parent} closed by car {car} at {at} · no delivery edge recorded at close"
            )
        );
        row["picked"][PARENT_CLOSED_UNANSWERED] = serde_json::json!({
            "parent": parent, "car": null, "at": null, "coverage": "unverified",
            "why": "parent close event has no timestamp"
        });
        assert_eq!(
            super::unanswered_bundle_line(&row, member),
            format!(
                "    {member} Check the remaining rule — parent {parent} closed at unknown time · coverage unread — parent close event has no timestamp"
            )
        );
    }

    #[tokio::test]
    async fn an_unanswered_bundle_member_listing_checks_for_a_short_page() {
        use crate::sor_client::{api_at, machine_client, stub::one_request};

        let (base, request) = one_request(r#"{"data":[],"total":1}"#).await;
        let http = machine_client().unwrap();
        let error = super::unanswered_bundle_members(async |path| {
            api_at(&http, &base, reqwest::Method::GET, path, None).await
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("changed or was truncated"));
        let request = request.await.unwrap().unwrap();
        assert!(request.starts_with("GET /api/jobs?kind=backlog-item&status=open&"));
        assert!(request.contains("pick=bundle_parent_closed_unanswered"));
    }

    #[tokio::test]
    async fn an_unanswered_bundle_member_listing_requires_the_picked_marker() {
        use crate::sor_client::{api_at, machine_client, stub::one_request};

        let (base, request) = one_request(
            r#"{"data":[{"id":"65d083da-0000-4000-8000-000000000001","kind":"backlog-item","status":"open"}],"total":1}"#,
        )
        .await;
        let http = machine_client().unwrap();
        let error = super::unanswered_bundle_members(async |path| {
            api_at(&http, &base, reqwest::Method::GET, path, None).await
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("repeated or unfiltered row"));
        assert!(request.await.unwrap().is_some());
    }

    /// A week of daily flow ending `through`, as the jobs API answers it.
    fn flow_report(through: chrono::NaiveDate) -> boss_jobs::port::JobFlowReport {
        let days: Vec<_> = (0..7)
            .rev()
            .map(|n| {
                let day = through - chrono::Duration::days(n);
                serde_json::json!({"day": day, "filed": 10 + n, "closed": n})
            })
            .collect();
        serde_json::from_value(
            serde_json::json!({"kind": "backlog-item", "partition": "real", "days": days}),
        )
        .expect("a flow report")
    }

    #[test]
    fn backlog_flow_prints_the_week_and_each_day_under_it() {
        let through = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).expect("day");
        let lines = super::backlog_flow_lines(flow_report(through), through);
        assert_eq!(lines.len(), 8, "{lines:#?}");
        assert!(lines[0].contains("91 filed / 21 closed"), "{}", lines[0]);
        assert!(
            lines[1].contains("2026-11-23  16 filed / 6 closed"),
            "{lines:#?}"
        );
        assert!(
            lines[7].contains("2026-11-29  10 filed / 0 closed"),
            "{lines:#?}"
        );
    }

    /// An answer to another question is unavailable, never a count: the
    /// wrong kind, partition or week, a short week, a repeated day and a
    /// negative count each print that and no number.
    #[test]
    fn backlog_flow_prints_no_number_from_an_answer_it_did_not_ask_for() {
        let through = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).expect("day");
        let good = flow_report(through);
        let wrong = [
            boss_jobs::port::JobFlowReport {
                kind: "design-doc".into(),
                ..good.clone()
            },
            boss_jobs::port::JobFlowReport {
                partition: "all".into(),
                ..good.clone()
            },
            boss_jobs::port::JobFlowReport {
                days: good.days[1..].to_vec(),
                ..good.clone()
            },
            boss_jobs::port::JobFlowReport {
                days: vec![good.days[0].clone(); 7],
                ..good.clone()
            },
            boss_jobs::port::JobFlowReport {
                days: good
                    .days
                    .iter()
                    .map(|d| boss_jobs::port::JobFlowDay {
                        filed: -1,
                        ..d.clone()
                    })
                    .collect(),
                ..good.clone()
            },
        ];
        for report in wrong {
            let lines = super::backlog_flow_lines(report.clone(), through);
            assert_eq!(lines.len(), 1, "{report:?}: {lines:#?}");
            assert!(lines[0].contains("unavailable"), "{lines:#?}");
        }
        let a_day_later = through.succ_opt().expect("day");
        let lines = super::backlog_flow_lines(good, a_day_later);
        assert!(lines[0].contains("unavailable"), "{lines:#?}");
    }

    #[test]
    fn claims_console_orientation_reads_full_root_fallback_counts() {
        let payload = serde_json::json!({"projection":{"generation":1,"through":8,"observed_audit_head":8,"source_observed_at":null,"sequence_distance":0,"source_unavailable_at":null,"unknown_kinds":[]},"as_of":8,"as_of_at":"2026-11-01T00:00:00Z","retained_from":"2026-10-25T00:00:00Z","retention_hours":168,"window_hours":24,"claims":[],"waiting_on":[],"pools":[],"binding":null,"truncated":true,"root_fallback_claims":2,"station_resolution_unrecorded_claims":3});
        let text = super::claims_lines(&payload).join("\n");
        assert!(text.contains("ROOT FALLBACK — 2 open claims"), "{text}");
        assert!(text.contains("3 without recorded resolution"), "{text}");
        let mut old = payload;
        old.as_object_mut().unwrap().remove("root_fallback_claims");
        let text = super::claims_lines(&old).join("\n");
        assert!(text.contains("ROOT FALLBACK — UNKNOWN"), "{text}");
    }

    #[test]
    fn claims_console_orientation_names_unknown_kinds_even_without_a_binding() {
        let payload = serde_json::json!({"projection":{"generation":1,"through":8,"observed_audit_head":8,"source_observed_at":null,"sequence_distance":0,"source_unavailable_at":null,"unknown_kinds":[{"kind":"jobs.stock.obligated","first_seq":6,"count":2}]},"as_of":8,"as_of_at":"2026-11-01T00:00:00Z","retained_from":"2026-10-25T00:00:00Z","retention_hours":168,"window_hours":24,"claims":[],"waiting_on":[],"pools":[],"binding":null});
        let text = super::claims_lines(&payload).join("\n");
        for expected in [
            "jobs.stock.obligated",
            "first sequence6",
            "count2",
            "ATTENTION",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }
    #[test]
    fn claims_console_orientation_uses_the_server_binding_without_client_aggregation() {
        let mut pool = serde_json::json!({"pool_key":"vcpu","pool":{"name":"vcpu","version":1,"status":"active","unit":"vCPU","kind":"flow","capacity":{"state":"unknown"},"created_at":"2026-11-01T00:00:00Z"},"reserved":"0","failed_reservations":7,"releases":0,"state":"attention","band":"capacity-unknown"});
        let first = pool.clone();
        pool["pool_key"] = serde_json::json!("ram_gb");
        pool["pool"]["name"] = serde_json::json!("ram_gb");
        pool["failed_reservations"] = serde_json::json!(999);
        let payload = serde_json::json!({"projection":{"generation":0,"through":42,"observed_audit_head":45,"source_observed_at":"2026-11-01T00:00:00Z","sequence_distance":3,"source_unavailable_at":null},"as_of":42,"as_of_at":"2026-11-01T00:00:00Z","retained_from":"2026-10-25T00:00:00Z","retention_hours":168,"window_hours":24,"claims":[],"waiting_on":[],"pools":[first,pool],"binding":"vcpu"});
        let text = super::claims_lines(&payload).join("\n");
        for expected in ["vcpu", "7 failed", "UNKNOWN", "as of42", "168h", "24h"] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(
            !text.contains("999"),
            "the verb renders binding; it never recomputes it from other pools"
        );
    }
    /// Backlog b8622460: a retention pass refused every few seconds for an
    /// unknown time, and only the pod's log said so.
    #[test]
    fn claims_console_orientation_names_a_refused_retention_until_it_drains() {
        let mut payload = serde_json::json!({"projection":{"generation":1,"through":8,"observed_audit_head":8,"source_observed_at":null,"sequence_distance":0,"source_unavailable_at":null,"retention":{"drained_at":"2026-12-14T15:00:00Z","refused_since":"2026-12-14T16:00:00Z","refusals":80,"refusal":"finished jobs: statement timeout"}},"as_of":8,"as_of_at":"2026-11-01T00:00:00Z","retained_from":"2026-10-25T00:00:00Z","retention_hours":168,"window_hours":24,"claims":[],"waiting_on":[],"pools":[],"binding":null});
        let text = super::claims_lines(&payload).join("\n");
        assert!(
            text.contains("CLAIMS ATTENTION — history retention refused 80 time(s) since 2026-12-14 16:00:00 UTC: finished jobs: statement timeout"),
            "{text}"
        );
        payload["projection"]["retention"] = serde_json::json!({"drained_at":"2026-12-14T17:00:00Z","refused_since":null,"refusals":0,"refusal":null});
        assert!(
            !super::claims_lines(&payload)
                .join("\n")
                .contains("ATTENTION")
        );
    }
    #[test]
    fn claims_console_orientation_never_turns_an_unread_basis_into_a_zero() {
        let text = super::claims_lines(&serde_json::json!({})).join("\n");
        assert!(text.contains("unavailable"));
        assert!(!text.contains("0 failed"));
    }
    #[test]
    fn unmatched_retirement_state_is_visible_and_does_not_offer_another_stop() {
        let shown = super::unowned_worker_lines(&serde_json::json!({
            "unowned_inventory_version":1,"unowned_inventory_truncated":false,
            "unowned_workers":[{"session":"dev-build-1234567890abcdef","local_root":"/work/boss",
                "native":{"job_uid":"exact-job-uid"},"retirement_requested":true,
                "retire_door":"DO-NOT-OFFER-STOP"}]
        }))
        .join("\n");
        assert!(shown.contains("retirement requested"), "{shown}");
        assert!(shown.contains("physical collection UNKNOWN"), "{shown}");
        assert!(!shown.contains("DO-NOT-OFFER-STOP"), "{shown}");
    }

    #[test]
    fn unmatched_workers_are_named_without_claiming_liveness_or_silent_absence() {
        let missing = super::unowned_worker_lines(&serde_json::json!({"runs":[]})).join("\n");
        assert!(missing.contains("UNKNOWN"));
        assert!(!missing.contains("no unmatched"));
        let shown = super::unowned_worker_lines(&serde_json::json!({
            "unowned_inventory_version":1,"unowned_inventory_truncated":false,
            "unowned_workers":[{"session":"dev-build-1234567890abcdef","local_root":"/work/boss",
                "native":{"job_uid":"exact-job-uid"},"retirement_requested":false,
                "retire_door":"dev-build stop-unowned dev-build-1234567890abcdef --job-uid exact-job-uid"},
                {"session":"dev-build-fedcba0987654321","error":"native identity unread"}]
        })).join("\n");
        assert!(
            shown.contains("dev-build-1234567890abcdef checkout=/work/boss JobUID=exact-job-uid")
        );
        assert!(shown.contains("stop-unowned"));
        assert!(shown.contains("native liveness UNKNOWN"));
        assert!(shown.contains("native identity unread; no retirement authority"));
    }

    /// A stand-in for the published controller's inventory helper.
    fn inventory_helper(script: &str) -> std::process::Command {
        let mut helper = std::process::Command::new("/bin/sh");
        helper.args(["-c", script]);
        helper
    }

    /// Where a stand-in helper leaves what it did, and the FIFO its
    /// processes read. They end by themselves once the test drops this,
    /// passed or failed, so no test signals one by its number.
    struct Stalled {
        dir: std::path::PathBuf,
        _writer: std::fs::File,
    }

    impl Stalled {
        fn new(name: &str) -> Stalled {
            let dir = boss_testing::scratch_dir(name);
            let hold = dir.join("hold");
            rustix::fs::mknodat(
                rustix::fs::CWD,
                &hold,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
                0,
            )
            .expect("the fifo is made");
            // Read and write: a write-only open waits for a reader.
            let _writer = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(hold)
                .expect("the fifo opens");
            Stalled { dir, _writer }
        }

        /// The script of a helper that starts `cat` on the FIFO, holding
        /// the helper's own output open, runs `then`, writes both pids
        /// (child first) in one rename, and does `last`.
        fn script(&self, before: &str, then: &str, last: &str) -> String {
            format!(
                "cd '{}' || exit 1; {before} cat hold & {then} echo $! > new; echo $$ >> new; \
                 mv new pids; {last}",
                self.dir.display()
            )
        }

        /// The child's pid and the helper's, once both are written.
        fn pids(&self) -> Option<(String, String)> {
            let pids = std::fs::read_to_string(self.dir.join("pids")).ok()?;
            let (child, leader) = pids.trim().split_once('\n')?;
            Some((child.into(), leader.into()))
        }

        fn running(&self) -> Vec<String> {
            let (child, leader) = self.pids().expect("the helper started");
            [child, leader].into_iter().filter(|p| running(p)).collect()
        }
    }

    impl Drop for Stalled {
        fn drop(&mut self) {
            // First, so a process that has yet to open it finds none.
            let _ = std::fs::remove_file(self.dir.join("hold"));
        }
    }

    /// The process's state letter, or `None` once it has been reaped.
    fn state(pid: &str) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(") ")?.1.chars().next()
    }

    /// A killed orphan waits as a zombie where process 1 reaps none.
    fn running(pid: &str) -> bool {
        !matches!(state(pid), None | Some('Z' | 'X'))
    }

    /// Wait for a state to be SEEN. The bound only ends a test whose state
    /// never comes.
    fn until(what: &str, mut seen: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !seen() {
            assert!(started.elapsed().as_secs() < 120, "never seen: {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    async fn until_async(what: &str, mut seen: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !seen() {
            assert!(started.elapsed().as_secs() < 120, "never seen: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Backlog bf860da3: the helper stood in a wait for minutes and
    /// orient printed its first line and nothing else. Here the helper is
    /// given up on only AFTER the sections are read.
    #[tokio::test]
    async fn a_worker_inventory_past_its_limit_holds_no_section_back() {
        let stalled = Stalled::new("orient-inventory-sections");
        let sections_read = std::cell::Cell::new(false);
        let shown = std::cell::RefCell::new(Vec::new());
        super::sections_beside_workers(
            async {
                until_async("the helper", || stalled.pids().is_some()).await;
                sections_read.set(true);
                Ok(())
            },
            async {
                let helper = inventory_helper(&stalled.script("", "", "wait"));
                let lines = super::worker_inventory_lines(helper, async {
                    until_async("the sections", || sections_read.get()).await;
                    "no answer within 60s".into()
                });
                *shown.borrow_mut() = lines.await;
                Vec::new()
            },
        )
        .await
        .expect("the sections were read");
        let shown = shown.borrow().join("\n");
        assert!(
            shown.starts_with(
                "DEV WORKERS WITHOUT RUNS UNKNOWN — controller unread: no answer within 60s"
            ),
            "{shown}"
        );
        assert_eq!(stalled.running(), Vec::<String>::new());
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_inventory_is_given_up_on_at_its_limit_or_at_a_stop() {
        let limit = super::WORKER_INVENTORY_LIMIT;
        assert_eq!(
            super::cut_off(limit, std::future::pending()).await,
            "no answer within 60s"
        );
        assert_eq!(
            super::cut_off(limit, async { "SIGINT" }).await,
            "stopped by SIGINT"
        );
    }

    /// Review 9a7ca8ed F2: the helper has exited and its child holds the
    /// output open, so the group can still be signalled. Its number must
    /// still belong to the helper: a zombie, never a reaped one.
    #[tokio::test]
    async fn an_exited_inventory_helper_keeps_its_group_until_it_is_stopped() {
        let stalled = Stalled::new("orient-inventory-exited");
        let helper = inventory_helper(&stalled.script("", "", "exit 0"));
        let seen = std::cell::Cell::new(None);
        let shown = super::worker_inventory_lines(helper, async {
            until_async("the helper", || stalled.pids().is_some()).await;
            let (_, leader) = stalled.pids().expect("just seen");
            until_async("the helper's exit", || !running(&leader)).await;
            // Turns for a reader that would reap it here to do so; one
            // that does not passes after any number of them.
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            seen.set(state(&leader));
            "no answer within 60s".into()
        })
        .await
        .join("\n");
        assert!(shown.contains("no answer within 60s"), "{shown}");
        assert_eq!(seen.get(), Some('Z'), "reaped before the last signal");
        assert_eq!(stalled.running(), Vec::<String>::new());
    }

    /// The same, inside the stop: the helper goes on TERM and its child
    /// does not, so a KILL is still to come.
    #[tokio::test]
    async fn a_stopped_inventory_helper_keeps_its_group_until_the_kill() {
        let stalled = Stalled::new("orient-inventory-kill");
        let helper = inventory_helper(&stalled.script("trap '' TERM;", "trap - TERM;", "wait"));
        let lines = super::worker_inventory_lines(helper, async {
            until_async("the helper", || stalled.pids().is_some()).await;
            "no answer within 60s".into()
        });
        let given_up = async {
            until_async("the helper", || stalled.pids().is_some()).await;
            let (child, leader) = stalled.pids().expect("just seen");
            // In this order: the helper may be reaped once the child is dead.
            until_async("a reaped helper", || state(&leader).is_none()).await;
            running(&child)
        };
        let (shown, unpinned) = tokio::join!(lines, given_up);
        assert!(shown.join("\n").contains(r#"["TERM","KILL"]"#), "{shown:?}");
        assert!(!unpinned, "reaped while a KILL was still to be sent");
        assert_eq!(stalled.running(), Vec::<String>::new());
    }

    const STAND_IN: &str = "BOSS_TEST_ORIENT_STAND_IN";
    const STAND_IN_STOPS_ITSELF: &str = "BOSS_TEST_ORIENT_STOPS_ITSELF";

    /// NOT A TEST BY ITSELF: `boss orient` for the tests below, which run
    /// this binary again with the variable set. It is `run` with a helper
    /// of theirs and with sections that never end.
    #[test]
    fn orient_stand_in_for_the_stop_tests() {
        let Some(dir) = std::env::var_os(STAND_IN).map(std::path::PathBuf::from) else {
            return;
        };
        let script = std::fs::read_to_string(dir.join("script")).expect("a helper script");
        // On one thread nothing of the reader has run before the first wait.
        let early = std::env::var_os(STAND_IN_STOPS_ITSELF).is_some();
        let mut runtime = if early {
            tokio::runtime::Builder::new_current_thread()
        } else {
            tokio::runtime::Builder::new_multi_thread()
        };
        let runtime = runtime.enable_all().build().expect("a runtime");
        let ended = runtime.block_on(async {
            let limit = std::time::Duration::from_secs(600);
            let workers = super::workers_or_stopped(Ok(inventory_helper(&script)), limit)
                .expect("the stops are heard");
            if early {
                let own = rustix::process::getpid();
                rustix::process::kill_process(own, rustix::process::Signal::INT).expect("INT");
            }
            super::sections_beside_workers(std::future::pending(), async {
                let lines = workers.await;
                std::fs::write(dir.join("answered"), lines.join("\n")).expect("the answer");
                lines
            })
            .await
        });
        panic!("orient ended by itself: {ended:?}");
    }

    /// The stand-in running, killed and reaped however its test ends.
    struct Orient(std::process::Child);

    impl Orient {
        /// Started with INT, TERM and HUP at their defaults, then with
        /// what `first`, a line of shell, changes.
        fn start(stalled: &Stalled, script: &str, first: &str, stops_itself: bool) -> Orient {
            std::fs::write(stalled.dir.join("script"), script).expect("the helper's script");
            let mut command = boss_testing::with_default_signals("/bin/sh");
            command
                .args(["-c", &format!(r#"{first} exec "$@""#), "sh"])
                .arg(std::env::current_exe().expect("this test binary"))
                .args([
                    "--exact",
                    "orient::tests::orient_stand_in_for_the_stop_tests",
                ])
                .arg("--nocapture")
                .env(STAND_IN, &stalled.dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null());
            if stops_itself {
                command.env(STAND_IN_STOPS_ITSELF, "1");
            }
            Orient(command.spawn().expect("the stand-in starts"))
        }

        /// To this process alone, as a terminal's Ctrl-C reaches orient's
        /// group and not the helper's.
        fn send(&self, signal: rustix::process::Signal) {
            let pid = rustix::process::Pid::from_child(&self.0);
            rustix::process::kill_process(pid, signal).expect("the stand-in is there");
        }

        /// The signal it ended by.
        fn ended_by(&mut self) -> Option<i32> {
            use std::os::unix::process::ExitStatusExt as _;
            let mut status = None;
            until("orient's end", || {
                status = self.0.try_wait().expect("its status");
                status.is_some()
            });
            status.and_then(|status| status.signal())
        }
    }

    impl Drop for Orient {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Review 9a7ca8ed F1: the helper leads a group of its own, so a
    /// Ctrl-C ended orient and left a stalled helper running.
    #[test]
    fn a_stopped_orient_stops_its_inventory_helper_and_ends_by_that_signal() {
        use rustix::process::Signal;
        for signal in [Signal::INT, Signal::TERM, Signal::HUP] {
            let stalled = Stalled::new("orient-stopped");
            let script = stalled.script("", "", "wait");
            let mut orient = Orient::start(&stalled, &script, "", false);
            until("the helper", || stalled.pids().is_some());
            orient.send(signal);
            assert_eq!(orient.ended_by(), Some(signal.as_raw()));
            assert_eq!(stalled.running(), Vec::<String>::new(), "{signal:?}");
        }
    }

    #[test]
    fn a_second_stop_does_not_cut_the_cleanup_short() {
        use rustix::process::Signal;
        let stalled = Stalled::new("orient-stopped-twice");
        // Neither process goes on TERM; the helper says when it had one.
        let script = stalled.script(
            "trap '' TERM;",
            "trap ': > stopping' TERM;",
            "while [ -e hold ]; do wait; done",
        );
        let mut orient = Orient::start(&stalled, &script, "", false);
        until("the helper", || stalled.pids().is_some());
        orient.send(Signal::INT);
        until("the cleanup, or orient's end", || {
            stalled.dir.join("stopping").exists()
                || orient.0.try_wait().expect("its status").is_some()
        });
        assert!(stalled.dir.join("stopping").exists(), "no cleanup was seen");
        orient.send(Signal::INT);
        orient.send(Signal::TERM);
        assert_eq!(orient.ended_by(), Some(Signal::INT.as_raw()));
        assert_eq!(stalled.running(), Vec::<String>::new());
    }

    /// Before the helper's life and after it. The first may find a helper
    /// that had started and written nothing yet.
    #[test]
    fn a_stop_outside_the_helpers_life_ends_orient_the_same_way() {
        let interrupted = Some(rustix::process::Signal::INT.as_raw());

        let stalled = Stalled::new("orient-stopped-before");
        let script = stalled.script("", "", "wait");
        assert_eq!(
            Orient::start(&stalled, &script, "", true).ended_by(),
            interrupted
        );
        if stalled.pids().is_some() {
            assert_eq!(stalled.running(), Vec::<String>::new());
        }

        let stalled = Stalled::new("orient-stopped-after");
        let mut orient = Orient::start(&stalled, "echo late >&2; exit 75", "", false);
        let answered = stalled.dir.join("answered");
        until("the answer", || {
            std::fs::read_to_string(&answered).is_ok_and(|a| a.contains("late"))
        });
        orient.send(rustix::process::Signal::INT);
        assert_eq!(orient.ended_by(), interrupted);
    }

    /// `nohup boss orient` goes on after a hangup, as it did.
    #[test]
    fn a_stop_orient_was_started_ignoring_stays_ignored() {
        use rustix::process::Signal;
        let stalled = Stalled::new("orient-nohup");
        let script = stalled.script("", "", "wait");
        let mut orient = Orient::start(&stalled, &script, "trap '' HUP;", false);
        until("the helper", || stalled.pids().is_some());
        orient.send(Signal::HUP);
        orient.send(Signal::INT);
        assert_eq!(orient.ended_by(), Some(Signal::INT.as_raw()));
        assert_eq!(stalled.running(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_worker_inventory_that_answers_in_time_prints_what_it_printed() {
        let answered = inventory_helper(
            r#"echo '{"unowned_inventory_version":1,"unowned_inventory_truncated":false,"unowned_workers":[]}'"#,
        );
        assert_eq!(
            super::worker_inventory_lines(answered, std::future::pending()).await,
            [
                "\nDEV WORKERS WITHOUT RUNS (controller records; native liveness UNKNOWN)",
                "  no unmatched controller records in this page; no physical-capacity claim",
            ]
        );
        let refused = inventory_helper("echo 'no selector' >&2; exit 75");
        assert_eq!(
            super::worker_inventory_lines(refused, std::future::pending()).await,
            ["DEV WORKERS WITHOUT RUNS UNKNOWN — controller exited exit status: 75: no selector\n"]
        );
    }

    /// `IN TRANSIT` printed `at: In transit — cluster converged` while
    /// that step was READY (train 8b365d83, 2026-09-22), and was read as
    /// "the cluster has converged" mid-incident (648a68a9). The line
    /// carries the step's status beside its title, in the server's own
    /// words (`boss_jobs::yard::standing_at`), so the terminal and the
    /// yard say the same thing.
    #[test]
    fn a_train_in_transit_names_the_status_of_the_step_it_stands_at() {
        use serde_json::json;
        let train = json!({
            "title": "PR train 2026-09-22 20:01",
            "steps": [
                {"spec_slug": "deployed", "title": "In transit — deployed to the playground", "status": "completed"},
                {"spec_slug": "converged", "title": "In transit — cluster converged", "status": "ready"},
                {"spec_slug": "arrived", "title": "Train arrived", "status": "pending"},
            ],
        });
        assert_eq!(
            super::in_transit_line(&train),
            "    PR train 2026-09-22 20:01  at: In transit — cluster converged (ready, not yet done)"
        );
        let nowhere = json!({"title": "PR train x", "steps": []});
        assert_eq!(super::in_transit_line(&nowhere), "    PR train x  at: —");
    }

    /// A TRAIN STUCK BEFORE ITS PR LOOKS TROUBLED (backlog 238d70c3).
    /// pr-train d1a8b140 stood at `collect` 28 minutes on 2026-10-09,
    /// orphaned by a conductor restart, and this list drew it exactly
    /// like a board still in progress. Past the conductor's orphan bound
    /// — the same predicate its reconcile cancels by — the line says
    /// TROUBLED and names the recovery; inside it, the line is unchanged.
    #[test]
    fn a_train_stuck_before_its_pr_past_the_orphan_bound_reads_troubled() {
        use serde_json::json;
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let train = json!({
            "id": "d1a8b140-57e2-4cec-ada0-3c8dcba8fc08",
            "title": "PR train 2026-10-09 09:19",
            "opened_at": "2026-10-09T09:21:24.472813Z",
            "steps": [
                {"spec_slug": "collect", "title": "Collect what is ready to board", "status": "ready"},
                {"spec_slug": "pr", "title": "Open the batched PR", "status": "pending"},
            ],
        });
        let line = super::before_the_track_line(&train, at("2026-10-09T09:49:00Z"));
        assert!(
            line.starts_with(&super::in_transit_line(&train)),
            "the troubled line extends the plain one: {line}"
        );
        assert!(
            line.contains("TROUBLED: stuck before its PR for 27m (bound 10m)"),
            "{line}"
        );
        assert!(line.contains("boss train cancel d1a8b140"), "{line}");
        assert_eq!(
            super::before_the_track_line(&train, at("2026-10-09T09:22:00Z")),
            super::in_transit_line(&train),
            "a train a board is still opening reads as it always did"
        );
    }

    /// IN TRANSIT and the map's track ask ONE question of a train —
    /// `boss_jobs::yard::in_transit`, merged (backlog 3eddffc4: on
    /// 2026-10-01 this list named PR train 02:41 at its CI verdict while
    /// the track, holding it at the gates, read "no train in transit"). A
    /// train at CI or being made up is not in transit; a merged one is;
    /// steps that do not read keep it listed.
    #[test]
    fn in_transit_is_the_maps_predicate_a_merged_train() {
        use serde_json::json;
        let at_ci = json!({
            "title": "PR train 2026-10-01 02:41",
            "steps": [
                {"spec_slug": "collect", "title": "Collect", "status": "completed"},
                {"spec_slug": "pr", "title": "Open the batched PR", "status": "completed"},
                {"spec_slug": "ci", "title": "Yard inspection — CI verdict", "status": "ready"},
                {"spec_slug": "merged", "title": "Merged into main", "status": "pending"},
            ],
        });
        assert!(!super::in_transit(&at_ci), "under test at the gates");
        let merged = json!({
            "title": "PR train merged",
            "steps": [
                {"spec_slug": "pr", "title": "Open the batched PR", "status": "completed"},
                {"spec_slug": "ci", "title": "Yard inspection — CI verdict", "status": "completed"},
                {"spec_slug": "merged", "title": "Merged into main", "status": "completed"},
                {"spec_slug": "deployed", "title": "Deployed", "status": "ready"},
            ],
        });
        assert!(super::in_transit(&merged));
        let made_up = json!({
            "title": "PR train being made up",
            "steps": [
                {"spec_slug": "collect", "title": "Collect", "status": "active"},
                {"spec_slug": "pr", "title": "Open the batched PR", "status": "pending"},
            ],
        });
        assert!(!super::in_transit(&made_up));
        assert!(super::in_transit(&json!({"title": "no steps read"})));
    }

    /// Train f7bd1e9d, 2026-09-24 17:20Z: CI red on a named `CI / web`,
    /// `merged` READY, main unmoved — and this line still read "DEPARTED
    /// — merged into main (ready, not yet done)" (a2d4d842). At the merge
    /// the line is spelled from the completed `ci` step and its verdict,
    /// in the yard's words (`boss_jobs::yard::awaiting_merge`).
    #[test]
    fn a_red_train_at_its_merge_reads_red_and_never_departed() {
        use serde_json::json;
        let train = json!({
            "title": "PR train 2026-09-24 17:17",
            "metadata": {},
            "steps": [
                {"spec_slug": "ci", "title": "Yard inspection — CI verdict", "status": "completed",
                 "metadata": {"result": "failing",
                              "checks": "CI / build-image (pull_request):SUCCESS, CI / locomotive (pull_request):SUCCESS, CI / web (pull_request):FAILURE, CI / reclaim (pull_request):SUCCESS",
                              "train_gate": "train gate: running"}},
                {"spec_slug": "merged", "title": "DEPARTED — merged into main", "status": "ready"},
                {"spec_slug": "deployed", "title": "In transit — deployed to the playground", "status": "pending"},
            ],
        });
        assert_eq!(
            super::in_transit_line(&train),
            "    PR train 2026-09-24 17:17  at: CI verdict RED (CI / web (pull_request) failed) — not merged"
        );
        let mut green = train.clone();
        green["metadata"]["ci_verdict_latest"] = json!("green");
        assert_eq!(
            super::in_transit_line(&green),
            "    PR train 2026-09-24 17:17  at: CI verdict green — not merged yet"
        );
    }

    /// A GATING LINE READS TWO AGES AND THE MEDIAN (backlog 4d088a7e).
    /// Gate-run 6d5d85fb opened 01:44Z, waited 46 minutes and ran 14, and
    /// read "going for an hour" everywhere; the answer took kubectl. The
    /// line takes the yard's own reading of the bay, so the terminal and
    /// the floor cannot disagree about which run is troubled.
    #[test]
    fn a_gating_line_reads_queued_and_running_apart_beside_the_median() {
        use boss_jobs::yard::{ActiveGate, Gates};
        let id = "6d5d85fb-df15-4de2-9bc3-5fe6be8f499e";
        let bay = ActiveGate {
            branch: "fix/drift-names-unpublished-protocol-versions".into(),
            packet_id: id.into(),
            since: "2026-09-28T01:44:10Z".into(),
            launched_at: Some("2026-09-28T02:30:00Z".into()),
            queued_seconds: Some(46 * 60),
            running_seconds: Some(14 * 60),
            ..Default::default()
        };
        let gates = |bay: ActiveGate| Gates {
            capacity: 4,
            active: vec![bay],
            queued: vec![],
            typical_seconds: Some(18 * 60),
            floor: None,
        };
        assert_eq!(
            super::gate_times(id, &Ok(gates(bay.clone()))),
            "  queued 46m · running 14m · median 18m"
        );
        // Past twice the median, the line says so — the same word the
        // gates region uses.
        let slow = ActiveGate {
            running_seconds: Some(41 * 60),
            troubled: true,
            ..bay.clone()
        };
        assert_eq!(
            super::gate_times(id, &Ok(gates(slow))),
            "  queued 46m · running 41m · median 18m — TROUBLED: running past 2× the median"
        );
        // A run filed before the launch stamp: its wait is unknown, not
        // zero; and nothing measured is said, not invented.
        let old = ActiveGate {
            launched_at: None,
            queued_seconds: None,
            ..bay.clone()
        };
        let unmeasured = Gates {
            typical_seconds: None,
            ..gates(old)
        };
        assert_eq!(
            super::gate_times(id, &Ok(unmeasured)),
            "  wait unrecorded · running 14m · no median measured"
        );
        // Not in the yard's bays (it settled between the reads): nothing.
        assert_eq!(super::gate_times("other", &Ok(gates(bay))), "");
        // The yard unread: said, never silent.
        assert_eq!(
            super::gate_times(id, &Err("HTTP 503".into())),
            "  (times unavailable: HTTP 503)"
        );
    }

    /// A queued run says how long it has stood in line, from its own
    /// stamp against the clock.
    #[test]
    fn a_queued_line_says_how_long_it_has_waited() {
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-28T02:30:10Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let run = json!({"metadata": {
            "branch": "fix/x",
            boss_jobs::yard::QUEUED_AT: "2026-09-28T01:44:10Z",
        }});
        assert_eq!(super::queued_for(&run, now), "  (waiting 46m)");
        let blank = json!({"metadata": { "branch": "fix/x" }});
        assert_eq!(super::queued_for(&blank, now), "");
    }

    /// A TRAIN's gate-run (128b5496) in the GATING lane is the train being
    /// tested, not a car being gated. On 2026-09-14 `boss orient` listed
    /// `train/20260914-1641` and a car branch as two indistinguishable
    /// runs, the afternoon David asked three times why a PR train was in
    /// the gates (b96a878f). The yard learned to say so in three lanes
    /// that day; the terminal says the same thing in the same words — the
    /// predicate is `boss_jobs::stranded::is_train_gate`, never the
    /// branch name, and the title comes from the trains IN TRANSIT
    /// already fetched, so no extra read. A car's line does not change.
    #[test]
    fn a_train_gate_in_the_gating_lane_is_named_as_the_trains_test() {
        use serde_json::json;
        let trains = vec![json!({
            "id": "9a3af298-0000-4000-8000-000000000000",
            "title": "PR train 2026-09-14 16:41",
        })];
        let car =
            json!({"metadata": {"branch": "fix/a-dark-registry-does-not-widen-what-a-host-runs"}});
        let train_gate = json!({"metadata": {
            "branch": "train/20260914-1641",
            "train_gate": true,
            "train": "9a3af298-0000-4000-8000-000000000000",
        }});
        assert_eq!(
            super::gating_line(&car, &trains),
            "fix/a-dark-registry-does-not-widen-what-a-host-runs",
            "a car's line is its branch, as before"
        );
        assert_eq!(
            super::gating_line(&train_gate, &trains),
            "train/20260914-1641  (train gate — testing train 9a3af298, PR train 2026-09-14 16:41)"
        );
        // The QUEUED FOR A SLOT lane says the same thing in the same
        // words, with its place-in-line stamp kept: until 90ee6fcd a
        // train gate waiting for a bay printed as a bare branch there,
        // indistinguishable from a queued car, while GATING named it.
        let queued_train_gate = json!({"metadata": {
            "branch": "train/20260914-1641",
            "train_gate": true,
            "train": "9a3af298-0000-4000-8000-000000000000",
            boss_jobs::yard::QUEUED_AT: "2026-09-14T20:01:00Z",
        }});
        assert_eq!(
            super::queued_lane_line(&queued_train_gate, &trains),
            "train/20260914-1641  (train gate — testing train 9a3af298, PR train 2026-09-14 16:41)  since 2026-09-14T20:01:00Z"
        );
        let queued_car = json!({"metadata": {
            "branch": "fix/a-dark-registry-does-not-widen-what-a-host-runs",
            boss_jobs::yard::QUEUED_AT: "2026-09-14T20:02:00Z",
        }});
        assert_eq!(
            super::queued_lane_line(&queued_car, &trains),
            "fix/a-dark-registry-does-not-widen-what-a-host-runs  since 2026-09-14T20:02:00Z",
            "a queued car's line is its branch and its stamp, as before"
        );
    }

    /// THE QUEUED FOR A SLOT LANE LISTS GATE-RUN PACKETS (backlog
    /// e1943ef0, the item's second check). Observed verbatim on
    /// bcb6d8a18 at 2026-10-19T03:49Z: "QUEUED FOR A SLOT — 1 place(s)
    /// held by a live process", with packet-owned requests in a second
    /// lane. One lane now: every packet in the yard's order, packet-owned
    /// ones plain, a legacy place still beaten marked as the drain, a dead
    /// legacy place left to the ABANDONED lane, an unplaced request said
    /// to be unplaced — and no line about a process holding anything.
    #[test]
    fn the_queued_lane_lists_gate_run_packets_in_the_lines_order() {
        use boss_jobs::yard::QueuedGate;
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-19T05:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        const HELD: &str = "11111111-1111-4111-8111-111111111111";
        const DEAD: &str = "22222222-2222-4222-8222-222222222222";
        const RESIDENT: &str = "33333333-3333-4333-8333-333333333333";
        const UNPLACED: &str = "44444444-4444-4444-8444-444444444444";
        let legacy_held = json!({"id": HELD, "metadata": {
            "branch": "fix/legacy-held", "queued_at": "2026-10-19T04:40:00Z"}});
        let legacy_dead = json!({"id": DEAD, "metadata": {
            "branch": "fix/legacy-dead", "queued_at": "2026-10-19T04:00:00Z"}});
        let resident = json!({"id": RESIDENT, "metadata": {
            "branch": "fix/resident", "queued_at": "2026-10-19T04:50:00Z",
            "gate_submission": {"contract_version": 1}}});
        let unplaced = json!({"id": UNPLACED, "metadata": {
            "branch": "fix/unplaced", "queued_at": "2026-10-19T04:55:00Z",
            "gate_submission": {}}});
        let place = |packet: &str, branch: &str, position: i32| QueuedGate {
            branch: branch.into(),
            packet_id: packet.into(),
            next_owner: None,
            queued_at: String::new(),
            position,
            waiting_seconds: None,
            estimated_wait_seconds: None,
            train: None,
        };
        let yard = vec![
            place(HELD, "fix/legacy-held", 1),
            place(RESIDENT, "fix/resident", 2),
            place(UNPLACED, "fix/unplaced", 0),
        ];
        let lines = super::queued_lane(
            &[&legacy_dead, &unplaced, &resident, &legacy_held],
            &[HELD.to_string()],
            Some(&yard),
            &[],
            now,
            None,
            true,
        );
        assert_eq!(
            lines,
            vec![
                "  GATE QUEUE PRESSURE — oldest wait or policy bound unread".to_string(),
                "\n  QUEUED FOR A SLOT — 3 gate-run packet(s), in line order; a waiter only \
                 reads: re-attach any of them with `boss gate <packet> --wait`"
                    .to_string(),
                format!(
                    "    #1  fix/legacy-held  since 2026-10-19T04:40:00Z  packet {HELD}  \
                     (waiting 20m) — legacy place: its --wait process holds it until it launches"
                ),
                format!(
                    "    #2  fix/resident  since 2026-10-19T04:50:00Z  packet {RESIDENT}  \
                     (waiting 10m)"
                ),
                format!(
                    "    #?  fix/unplaced  since 2026-10-19T04:55:00Z  packet {UNPLACED}  \
                     (waiting 5m) — position UNKNOWN: its original acceptance receipt or \
                     source is unreadable"
                ),
            ]
        );
        assert!(
            lines.iter().all(|line| !line.contains("live process")),
            "no line says a process holds the place"
        );
        // An unread yard still lists every packet, oldest legacy place
        // first, and states no position it cannot read.
        let unread = super::queued_lane(
            &[&resident, &legacy_held],
            &[HELD.to_string()],
            None,
            &[],
            now,
            None,
            false,
        );
        assert_eq!(unread.len(), 4);
        assert!(
            unread[2].starts_with("    #?  fix/legacy-held"),
            "{unread:?}"
        );
        assert!(unread[3].starts_with("    #?  fix/resident"), "{unread:?}");
        // A lone dead legacy place belongs only to the ABANDONED lane.
        let dead = [place(DEAD, "fix/legacy-dead", 1)];
        assert_eq!(
            super::queued_lane(&[&legacy_dead], &[], Some(&dead), &[], now, None, true),
            ["  GATE QUEUE PRESSURE — no queued gate-runs"]
        );
    }

    /// Backlog 9f510bcf: a queued run the resident supervisor keeps in
    /// line says why, beside the wait, in the supervisor's own words off
    /// the packet; a run carrying no reason prints as before.
    #[test]
    fn a_queued_run_the_supervisor_retains_names_its_reason_beside_the_wait() {
        use boss_jobs::yard::QueuedGate;
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T02:40:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        const RETAINED: &str = "55555555-5555-4555-8555-555555555555";
        let run = json!({"id": RETAINED, "metadata": {
            "branch": "fix/older-run", "queued_at": "2026-11-08T00:00:00Z",
            "gate_submission": {"contract_version": 1},
            crate::gate::QUEUE_RETAINED: {
                "reason": "original parent step no longer links this source run",
                "since": "2026-11-08T00:01:00Z"}}});
        let yard = vec![QueuedGate {
            branch: "fix/older-run".into(),
            packet_id: RETAINED.into(),
            next_owner: None,
            queued_at: String::new(),
            position: 1,
            waiting_seconds: None,
            estimated_wait_seconds: None,
            train: None,
        }];
        let lines = super::queued_lane(&[&run], &[], Some(&yard), &[], now, None, true);
        assert_eq!(
            lines[2],
            format!(
                "    #1  fix/older-run  since 2026-11-08T00:00:00Z  packet {RETAINED}  \
                 (waiting 2h) — RETAINED since 2026-11-08T00:01:00Z (2h): original parent \
                 step no longer links this source run"
            )
        );
    }

    #[test]
    fn gate_queue_pressure_names_the_oldest_waiter_instead_of_the_front() {
        use boss_jobs::yard::QueuedGate;
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T03:10:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let front = json!({"id": "front", "metadata": {
            "branch": "fix/front", "gate_submission": {"contract_version": 1}}});
        let older = json!({"id": "older", "metadata": {
            "branch": "fix/older", "gate_submission": {"contract_version": 1}}});
        let place = |packet: &str, position, age| QueuedGate {
            branch: format!("fix/{packet}"),
            packet_id: packet.into(),
            next_owner: None,
            queued_at: String::new(),
            position,
            waiting_seconds: Some(age),
            estimated_wait_seconds: None,
            train: None,
        };
        let yard = [place("front", 1, 3600), place("older", 2, 7200)];
        let lines = super::queued_lane(
            &[&front, &older],
            &[],
            Some(&yard),
            &[],
            now,
            Some(120),
            true,
        );
        let pressure = lines
            .iter()
            .find(|line| line.contains("GATE QUEUE PRESSURE"))
            .expect("gate queue pressure must be visible");
        assert!(pressure.contains("older"), "{pressure}");
        assert!(
            pressure.contains("AT OR PAST the 120-minute bound"),
            "{pressure}"
        );
    }

    /// Two waits of one age (review 2504a449 F1): the oldest named is the
    /// one whose ORIGINAL sorts first, and it is named as the packet that
    /// waits now. Two that never moved keep the lower packet id.
    #[test]
    fn gate_queue_pressure_breaks_a_tie_by_the_original_of_a_moved_request() {
        use boss_jobs::{gate_move, yard::QueuedGate};
        use serde_json::json;
        use uuid::Uuid;
        let [first, peer] = [1, 2].map(Uuid::from_u128);
        let next = gate_move::successor_of(first);
        assert!(next > peer);
        let run = |id: Uuid, submitter: &str, source: Value| {
            let submission = json!({
                "contract_version": 1, "command": Uuid::from_u128(9),
                "submitted_by": submitter, "supervisor": gate_move::SUPERVISOR,
                "intent": {"contract_version": 1, "packet": id, "namespace": "boss-dev",
                    "name": "gate-x", "head": "0".repeat(40), "mode": "--auto",
                    "file_id": "f", "sha256": "0".repeat(64), "size_bytes": 1},
                "source": source,
            });
            json!({"id": id, "metadata": {"branch": "fix/a", "gate_submission": submission,
                "_immutable_metadata": {"gate_submission": submission}}})
        };
        let moved = json!({"branch": "fix/a", gate_move::KEY: {
            "contract_version": 1, "from": first, "from_node": "w-1",
            "to": next, "to_node": "w-4", "accepted_at": "2026-12-14T19:17:00Z"}});
        let plain = json!({"branch": "fix/a"});
        let peers = run(peer, "agent-test", plain.clone());
        for (row, id) in [
            (run(first, "agent-test", plain), first),
            (run(next, gate_move::SUPERVISOR, moved), next),
        ] {
            let place = |packet: Uuid, position| QueuedGate {
                branch: "fix/a".into(),
                packet_id: packet.to_string(),
                next_owner: None,
                queued_at: String::new(),
                position,
                waiting_seconds: Some(3600),
                estimated_wait_seconds: None,
                train: None,
            };
            let yard = [place(peer, 1), place(id, 2)];
            let now = chrono::DateTime::UNIX_EPOCH;
            let rows = [&peers, &row];
            let lines = super::queued_lane(&rows, &[], Some(&yard), &[], now, Some(120), true);
            assert!(
                lines[0].contains(&format!("oldest waiter {id} at 3600s")),
                "{}",
                lines[0]
            );
        }
    }

    #[test]
    fn gate_queue_pressure_distinguishes_empty_scoped_and_incomplete_reads() {
        use boss_jobs::yard::QueuedGate;
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T03:10:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let waiting = json!({"id": "first", "metadata": {
            "branch": "fix/first", "gate_submission": {"contract_version": 1}}});
        let missing = json!({"id": "second", "metadata": {
            "branch": "fix/second", "gate_submission": {"contract_version": 1}}});
        let place = QueuedGate {
            branch: "fix/first".into(),
            packet_id: "first".into(),
            next_owner: None,
            queued_at: String::new(),
            position: 1,
            waiting_seconds: Some(3600),
            estimated_wait_seconds: None,
            train: None,
        };
        let yard = [place];
        let unread = "  GATE QUEUE PRESSURE — oldest wait or policy bound unread";
        for (jobs, yard, whole) in [
            (vec![&waiting], Some(yard.as_slice()), false),
            (vec![&waiting, &missing], Some(yard.as_slice()), true),
            (vec![], Some(yard.as_slice()), true),
            (vec![], None, true),
        ] {
            assert_eq!(
                super::queued_lane(&jobs, &[], yard, &[], now, Some(120), whole)[0],
                unread
            );
        }
        assert_eq!(
            super::queued_lane(&[], &[], Some(&[]), &[], now, None, true)[0],
            "  GATE QUEUE PRESSURE — no queued gate-runs"
        );
        assert!(!super::whole_gate_queue(&json!({"gates": {"queued": []}})));
        assert!(!super::whole_gate_queue(
            &json!({"read_scope": "scoped", "gates": {"queued": []}})
        ));
        assert!(!super::whole_gate_queue(
            &json!({"read_scope": "all", "gates": {}})
        ));
        assert!(super::whole_gate_queue(
            &json!({"read_scope": "all", "gates": {"queued": []}})
        ));
    }

    #[test]
    fn gate_queue_pressure_uses_the_policy_boundary_and_rejects_unread_ages() {
        use crate::gate::{GateQueueAge, gate_queue_age};
        use boss_jobs::yard::QueuedGate;

        let mut gate = QueuedGate {
            branch: "fix/gate".into(),
            packet_id: "gate".into(),
            next_owner: None,
            queued_at: String::new(),
            position: 1,
            waiting_seconds: None,
            estimated_wait_seconds: None,
            train: None,
        };
        for (seconds, at_or_past_bound) in [(7199, false), (7200, true), (7201, true)] {
            gate.waiting_seconds = Some(seconds);
            assert_eq!(
                gate_queue_age(Some(&[(&gate, "gate".into())]), Some(120)),
                GateQueueAge::Measured {
                    packet: "gate",
                    seconds,
                    bound_mins: 120,
                    at_or_past_bound,
                }
            );
        }
        assert_eq!(
            gate_queue_age(Some(&[(&gate, "gate".into())]), None),
            GateQueueAge::Unread
        );
        let aged = gate.clone();
        for seconds in [None, Some(-1)] {
            gate.waiting_seconds = seconds;
            assert_eq!(
                gate_queue_age(
                    Some(&[(&aged, "gate".into()), (&gate, "gate".into())]),
                    Some(120)
                ),
                GateQueueAge::Unread
            );
        }
    }

    /// Backlog 7c2ad89b: a car gate that has waited past the delivery
    /// policy's bound says, beside its wait, that it now goes before the
    /// dock's re-gates; one inside the bound, a train's gate, and any
    /// run when the policy was not read say nothing extra.
    #[test]
    fn a_queued_car_gate_past_its_bound_says_it_goes_before_the_dock() {
        use serde_json::json;
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-18T19:20:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let starved = json!({"id": "476673fa", "metadata": {
            "branch": "fix/ui-step-1", "queued_at": "2026-11-18T17:07:00Z"}});
        let fresh = json!({"id": "8df30bcc", "metadata": {
            "branch": "fix/ui-step-1", "queued_at": "2026-11-18T19:00:00Z"}});
        let train = json!({"id": "4a7b9a6e", "metadata": {
            "branch": "train/20261118-1822", "train_gate": true,
            "queued_at": "2026-11-18T17:00:00Z"}});
        assert_eq!(
            super::past_bound_for(&starved, now, Some(60)),
            " — PAST the 60-minute bound: goes before the dock's re-gates"
        );
        assert_eq!(super::past_bound_for(&fresh, now, Some(60)), "");
        assert_eq!(super::past_bound_for(&train, now, Some(60)), "");
        assert_eq!(super::past_bound_for(&starved, now, None), "");
    }

    /// The IN TRANSIT fetch is capped at ten trains; a train gate whose
    /// train is not among them still says WHICH train, by id, and does
    /// not invent a title. And a `train/…` branch WITHOUT the flag is a
    /// car (the predicate is the metadata, not the name).
    #[test]
    fn a_train_gate_whose_train_was_not_fetched_names_the_id_alone() {
        use serde_json::json;
        let train_gate = json!({"metadata": {
            "branch": "train/20260914-1641",
            "train_gate": true,
            "train": "9a3af298-0000-4000-8000-000000000000",
        }});
        assert_eq!(
            super::gating_line(&train_gate, &[]),
            "train/20260914-1641  (train gate — testing train 9a3af298)"
        );
        let named_like_a_train = json!({"metadata": {"branch": "train/20260914-1641"}});
        assert_eq!(
            super::gating_line(&named_like_a_train, &[]),
            "train/20260914-1641",
            "the branch name is not the predicate"
        );
    }

    #[test]
    fn a_stranded_rerail_head_names_the_car_and_the_finishing_verb() {
        let cars: std::collections::BTreeMap<String, String> = [(
            "feat/x".to_string(),
            "abcdef12-0000-4000-8000-000000000000".to_string(),
        )]
        .into_iter()
        .collect();
        let line = super::half_done_rerail("feat/x-rerail", &cars).expect("a half-done rerail");
        assert!(
            line.contains("feat/x") && line.contains("boss rerail abcdef12 --finish"),
            "{line}"
        );
        assert!(line.contains("never re-gate"), "{line}");
    }

    #[test]
    fn a_plain_stranded_green_gets_no_rerail_advice() {
        let cars: std::collections::BTreeMap<String, String> = [(
            "feat/x".to_string(),
            "abcdef12-0000-4000-8000-000000000000".to_string(),
        )]
        .into_iter()
        .collect();
        assert_eq!(super::half_done_rerail("feat/y", &cars), None);
        // a -rerail head whose base has no car is just stranded
        assert_eq!(super::half_done_rerail("feat/z-rerail", &cars), None);
    }

    #[test]
    fn a_bounded_orphan_list_names_the_flag_that_shows_the_rest() {
        let orphans: Vec<String> = (0..46).map(|i| format!("feat/b{i}")).collect();
        let lines = super::orphan_lines(&orphans, 12, false);
        assert_eq!(lines.len(), 13, "12 entries plus one tail line");
        assert_eq!(lines[0], "    feat/b0");
        assert_eq!(lines[11], "    feat/b11");
        assert!(
            lines[12].contains("34 more") && lines[12].contains("boss orient --all"),
            "the tail must say how many are hidden AND how to see them: {}",
            lines[12]
        );
    }

    #[test]
    fn all_lists_every_orphan_with_no_tail() {
        let orphans: Vec<String> = (0..46).map(|i| format!("feat/b{i}")).collect();
        let lines = super::orphan_lines(&orphans, 12, true);
        assert_eq!(lines.len(), 46);
        assert!(lines.iter().all(|l| l.starts_with("    feat/b")));
    }

    #[test]
    fn a_list_within_the_bound_has_no_tail_either_way() {
        let orphans: Vec<String> = (0..5).map(|i| format!("feat/b{i}")).collect();
        assert_eq!(super::orphan_lines(&orphans, 12, false).len(), 5);
        assert_eq!(super::orphan_lines(&orphans, 12, true).len(), 5);
    }

    /// A publish packet's open-pr step records the mirror PR's head as
    /// `<owner>:<branch>` beside the pr_url; the forge holds the branch
    /// under its bare name. The owner was a personal fork's until backlog
    /// d2b7c947 and is the organisation's since, and closed packets keep
    /// the head they recorded — this one is #239's, as recorded — so the
    /// claim reads the branch after the colon, whoever the owner. A
    /// skipped open-pr (declined, superseded, held) names no head and
    /// claims nothing.
    #[test]
    fn a_publish_packet_claims_the_branch_after_the_colon() {
        use serde_json::json;
        let opened = json!({"status": "closed", "steps": [{
            "spec_slug": "open-pr", "status": "completed",
            "metadata": {"head": "dauld:publish/2026-09-19",
                         "pr_url": "https://github.com/algedonic-dev/boss/pull/239"}}]});
        let skipped = json!({"status": "closed", "steps": [{
            "spec_slug": "open-pr", "status": "skipped", "metadata": {}}]});
        let heads = super::published_heads(&[opened, skipped]);
        assert_eq!(
            heads.into_iter().collect::<Vec<_>>(),
            vec![(
                "publish/2026-09-19".to_string(),
                "https://github.com/algedonic-dev/boss/pull/239".to_string()
            )]
        );
    }

    /// One car branch, one publish branch, one true orphan: the car is
    /// claimed, the publish head is drawn under PUBLISHED with its PR,
    /// and only the third is an orphan (01915167: the daily mirror
    /// snapshot read as 'a forge head no packet claims').
    #[test]
    fn a_published_head_is_not_an_orphan() {
        let ls = "aaa\trefs/heads/main\n\
                  bbb\trefs/heads/feat/claimed\n\
                  ccc\trefs/heads/publish/2026-09-19\n\
                  ddd\trefs/heads/docs/lost-work\n";
        let claimed: BTreeSet<String> = ["feat/claimed".to_string()].into_iter().collect();
        let published: std::collections::BTreeMap<String, String> = [(
            "publish/2026-09-19".to_string(),
            "https://github.com/algedonic-dev/boss/pull/239".to_string(),
        )]
        .into_iter()
        .collect();
        let (orphans, on_forge) = super::orphans_and_published(ls, &claimed, &published);
        assert_eq!(orphans, vec!["docs/lost-work".to_string()]);
        assert_eq!(
            on_forge,
            vec![(
                "publish/2026-09-19".to_string(),
                "https://github.com/algedonic-dev/boss/pull/239".to_string()
            )]
        );
        // a publish head the forge no longer holds (swept after the merge)
        // is not drawn: the line says what is ON the forge
        let (_, gone) =
            super::orphans_and_published("aaa\trefs/heads/main\n", &claimed, &published);
        assert!(gone.is_empty());
    }

    use super::*;
    use serde_json::json;

    /// [`super::carried_items`] for cars none of which stands at its gate,
    /// so no gate-run is read. `car_gate`'s own tests cover those.
    fn carried_items(cars: &[Value]) -> crate::top_board::Carried {
        super::carried_items(cars, &car_gate::GateReads::new(), &[])
    }

    /// [`super::my_work_section`] over the same reading of `cars`.
    fn my_work_section(
        identities: Option<&[String]>,
        rows: &[Value],
        cars: &[Value],
        alarms: &[Value],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Vec<String> {
        super::my_work_section(identities, rows, &carried_items(cars), alarms, now)
    }

    /// A car packet as the jobs API serves it: a branch, a status, and a
    /// review step carrying whatever the operator wrote on it.
    fn car(branch: &str, status: &str, review: &str, review_md: serde_json::Value) -> Value {
        serde_json::json!({
            "id": branch,
            "kind": "ship-a-change",
            "status": status,
            "title": branch,
            "metadata": { "branch": branch },
            "steps": [{
                "spec_slug": "review",
                "title": "Open for review",
                "status": review,
                "metadata": review_md,
            }],
        })
    }

    fn heads(bs: &[&str]) -> std::collections::BTreeSet<String> {
        bs.iter().map(|s| s.to_string()).collect()
    }

    fn landed(branch: &str, md: Value) -> Value {
        let mut m = md;
        m["branch"] = json!(branch);
        json!({
            "status": "open",
            "metadata": m,
            "steps": [
                { "title": "Boarded", "status": "completed" },
                { "title": "Proven in prod", "status": "ready" }
            ]
        })
    }

    #[test]
    fn a_probe_wins_over_an_event_and_a_failed_attempt_is_named() {
        assert_eq!(
            shed_place(&landed(
                "fix/a",
                json!({ "proof_probe": "bash x.sh", "proof_event": "the next red train" })
            )),
            Shed::ProbePending { last: None }
        );
        assert_eq!(
            shed_place(&landed(
                "fix/b",
                json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 1, "why": "exit 1: grep found nothing" } })
            )),
            Shed::ProbePending {
                last: Some("exit 1: grep found nothing".into())
            }
        );
        assert_eq!(
            shed_place(&landed(
                "fix/c",
                json!({ "proof_event": "the next red train" })
            )),
            Shed::WaitingOn("the next red train".into())
        );
        assert_eq!(shed_place(&landed("fix/d", json!({}))), Shed::Unproven);
    }

    /// Exit 75 is "not yet": early, not wrong — a different word from
    /// FAILING, and the probe's own reason rides the line.
    #[test]
    fn a_probe_that_said_not_yet_is_not_failing() {
        let early = landed(
            "fix/early",
            json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 75, "not_yet": true, "why": "NOT YET: no disk-report request yet — the sweeps fire daily" } }),
        );
        assert!(matches!(shed_place(&early), Shed::ProbeNotYet { .. }));
        let line = &shed_lines(&[early])[0];
        assert!(
            line.contains("probe says NOT YET — NOT YET: no disk-report"),
            "{line}"
        );
        assert!(!line.contains("FAILING"), "{line}");
        // An attempt written before the flag existed, exit 75 alone, reads the same.
        let bare = landed(
            "fix/bare",
            json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 75, "why": "later" } }),
        );
        assert!(matches!(shed_place(&bare), Shed::ProbeNotYet { .. }));
    }

    /// A NOT-YET THAT HAS LASTED DAYS IS NAMED AS SUCH (backlog adef5ddf):
    /// the line carries the streak and says the probe is ours to read,
    /// because exit 75 from a probe that can never pass reads exactly like
    /// a patient one. A short streak keeps the plain line.
    #[test]
    fn a_not_yet_streak_past_the_bound_is_named_on_the_line() {
        let streak = |since: &str, runs: u64| {
            landed(
                "fix/starved",
                json!({ "proof_probe": "bash x.sh", "proof_attempt": {
                    "at": "2026-09-23T07:00:00Z", "exit": 75, "not_yet": true,
                    "probe": "bash x.sh", "why": "NOT YET: grep found 0",
                    "not_yet_since": since, "not_yet_runs": runs,
                } }),
            )
        };
        let line = &shed_lines(&[streak("2026-09-19T05:50:00Z", 86)])[0];
        assert!(
            line.contains("NOT YET for 97h straight (86 runs)") && line.contains("read the probe"),
            "{line}"
        );
        let line = &shed_lines(&[streak("2026-09-23T01:00:00Z", 7)])[0];
        assert!(
            line.contains("probe says NOT YET — NOT YET: grep"),
            "{line}"
        );
        assert!(!line.contains("straight"), "{line}");
    }

    /// A DECLARED WAIT (backlog b461341d): the same 97h streak reads as
    /// the world's, naming what it waits on — and as ours once the
    /// declared event was seen while the probe still said not yet.
    #[test]
    fn a_declared_wait_names_what_it_waits_on_and_is_ours_once_seen() {
        let declared = |seen_at: Value| {
            landed(
                "fix/declared",
                json!({ "proof_probe": "bash x.sh",
                    "waits_on": {"on": "a cut-a-release packet David opens", "seen": "true"},
                    "proof_attempt": {
                    "at": "2026-09-23T07:00:00Z", "exit": 75, "not_yet": true,
                    "probe": "bash x.sh", "why": "NOT YET: no tag",
                    "not_yet_since": "2026-09-19T05:50:00Z", "not_yet_runs": 86,
                    "waits_on_exit": if seen_at.is_null() { 1 } else { 0 },
                    "waits_on_observation": if seen_at.is_null() { json!("unseen") } else { Value::Null },
                    "waits_on_seen_at": seen_at,
                } }),
            )
        };
        let line = &shed_lines(&[declared(Value::Null)])[0];
        assert!(
            line.contains("probe says NOT YET, waiting on a cut-a-release packet David opens"),
            "{line}"
        );
        assert!(!line.contains("straight"), "{line}");
        for outcome in [None, Some(Value::Null), Some(json!("1")), Some(json!(true))] {
            let mut unread = declared(Value::Null);
            let attempt = unread["metadata"]["proof_attempt"].as_object_mut().unwrap();
            attempt.remove("waits_on_exit");
            if let Some(outcome) = outcome {
                attempt.insert("waits_on_exit".into(), outcome);
            }
            assert!(shed_lines(&[unread])[0].contains("outcome unread"));
        }
        let mut legacy_negative = declared(Value::Null);
        legacy_negative["metadata"]["proof_attempt"]
            .as_object_mut()
            .unwrap()
            .remove("waits_on_observation");
        assert!(shed_lines(&[legacy_negative])[0].contains("outcome unread"));
        let line = &shed_lines(&[declared(json!("2026-09-23T06:00:00Z"))])[0];
        assert!(
            line.contains("was seen in the record at 2026-09-23T06:00:00Z"),
            "{line}"
        );
        assert!(!line.contains("no seen check"), "{line}");
    }

    /// A DECLARED WAIT WITH NO OBSERVER SAYS SO (backlog e9b164a1): a
    /// `seen` of null exempts the car from the streak bound and hands
    /// the judgement to nothing, so the line names the missing check
    /// and the verb that writes one, rather than reading as patience.
    #[test]
    fn a_declared_wait_with_no_seen_check_names_the_missing_observer() {
        let line = &shed_lines(&[landed(
            "fix/unobserved",
            json!({ "proof_probe": "bash x.sh",
                "waits_on": {"on": "a new Stripe sponsorship charge", "seen": null},
                "proof_attempt": {
                "at": "2026-09-23T07:00:00Z", "exit": 75, "not_yet": true,
                "probe": "bash x.sh", "why": "NOT YET: no charge",
                "not_yet_since": "2026-09-19T05:50:00Z", "not_yet_runs": 86,
            } }),
        )])[0];
        assert!(
            line.contains("waiting on a new Stripe sponsorship charge")
                && line.contains("no seen check")
                && line.contains("boss car waits-on"),
            "{line}"
        );
    }

    /// A NAMED ACTOR'S ACT IS THAT ACTOR'S MOVE (backlog 3881f5c9): the
    /// same line the shed's region reads — `boss_jobs::car::owned_wait`
    /// — so an act declared on `emp-david` names him, with or without a
    /// probe, and is not accused of missing an observer. The dev-door
    /// car (no probe, a prose event) was the one car the live shed
    /// called ours on 2026-09-24.
    #[test]
    fn a_named_actors_act_names_the_actor_and_asks_for_no_observer() {
        let waits = json!({"on": "the Access SSH CA ceremony", "owner": "emp-david"});
        let probed = landed(
            "fix/probed",
            json!({ "proof_probe": "bash x.sh", "waits_on": waits.clone(),
                "proof_attempt": {
                "at": "2026-09-23T07:00:00Z", "exit": 75, "not_yet": true,
                "probe": "bash x.sh", "why": "NOT YET: no CA",
            } }),
        );
        let prose = landed(
            "fix/dev-door",
            json!({ "proof_event": "David completes the ceremony", "waits_on": waits }),
        );
        let lines = shed_lines(&[probed, prose]);
        for line in &lines {
            assert!(
                line.contains("waiting on emp-david: the Access SSH CA ceremony")
                    && !line.contains("no seen check"),
                "{line}"
            );
        }
    }

    #[test]
    fn the_shed_lists_only_open_cars_at_proven_and_says_what_each_waits_on() {
        let mut closed = landed("fix/closed", json!({}));
        closed["status"] = json!("closed");
        let mut gating = landed("fix/gating", json!({}));
        gating["steps"] = json!([{ "title": "Gated", "status": "ready" }]);
        let cars = vec![
            landed("fix/event", json!({ "proof_event": "the next red train" })),
            landed("fix/probe", json!({ "proof_probe": "bash x.sh" })),
            landed(
                "fix/failing",
                json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 1, "why": "exit 1" } }),
            ),
            landed("fix/forgot", json!({})),
            closed,
            gating,
        ];
        let lines = shed_lines(&cars);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0], "    fix/event: waiting on: the next red train");
        assert_eq!(
            lines[1],
            "    fix/probe: probe pending (the forge runs it on arrival)"
        );
        assert_eq!(lines[2], "    fix/failing: probe FAILING — exit 1");
        assert!(
            lines[3].starts_with("    fix/forgot: UNPROVEN — no probe, no event"),
            "{}",
            lines[3]
        );
    }

    #[test]
    fn a_paragraph_long_verdict_is_clipped_to_one_line_and_says_so() {
        let long = "x ".repeat(400);
        let lines = shed_lines(&[landed(
            "fix/long",
            json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 1, "why": long } }),
        )]);
        let line = &lines[0];
        assert!(line.ends_with('…'), "{line}");
        assert!(
            line.chars().count() < SHED_TEXT_CHARS + 40,
            "{}",
            line.chars().count()
        );
        assert_eq!(clipped("short  and\n spaced"), "short and spaced");
    }

    #[test]
    fn residue_is_an_open_car_whose_branch_vanished_mid_flight() {
        let open = vec![
            ("fix/gone".to_string(), "Open for review".to_string()),
            ("fix/live".to_string(), "Gate green".to_string()),
        ];
        // fix/gone is not among the forge heads and is not
        // landed-awaiting-proof -> residue; fix/live still has a head.
        assert_eq!(residue_cars(&open, &heads(&["fix/live"])), vec!["fix/gone"]);
    }

    #[test]
    fn a_landed_awaiting_proof_car_with_a_swept_branch_is_not_residue() {
        let open = vec![("fix/landed".to_string(), "Proven in prod".to_string())];
        // Its branch was swept by the train — the normal state, not residue.
        assert!(residue_cars(&open, &heads(&[])).is_empty());
    }

    /// A shed line names the backlog-item the car is holding open, so
    /// the residue is readable from the one verb a session runs first.
    ///
    /// Measured 2026-09-19 (a7837d81): twelve cars stood in the shed,
    /// the oldest landed 58 h earlier, holding ten open backlog-items —
    /// and two of those items had each already cost a dispatched agent
    /// run at high effort re-deriving a landed fix. A car with no item
    /// holds nothing open and says nothing extra.
    #[test]
    fn a_shed_line_names_the_item_the_unproven_car_is_holding_open() {
        let mut holding = landed("fix/holding", json!({ "proof_probe": "bash x.sh" }));
        holding["metadata"]["backlog_item"] = json!("f47861a5-2a86-4b8e-bb01-6491377b9499");
        let lines = shed_lines(&[holding, landed("fix/no-item", json!({}))]);
        assert_eq!(
            lines[0],
            "    fix/holding (holds f47861a5): probe pending (the forge runs it on arrival)"
        );
        assert!(
            lines[1].starts_with("    fix/no-item: UNPROVEN"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn a_car_that_never_pushed_a_branch_is_not_residue() {
        let open = vec![(String::new(), "Publishing".to_string())];
        assert!(residue_cars(&open, &heads(&[])).is_empty());
    }

    #[test]
    fn bases_behind_flags_only_the_not_ancestor_code() {
        let checks = vec![
            ("fresh/a".to_string(), Some(0)),  // main is an ancestor — fresh
            ("stale/b".to_string(), Some(1)),  // not an ancestor — behind
            ("gone/c".to_string(), Some(128)), // bad/missing ref — not flagged
            ("err/d".to_string(), None),       // git could not run — not flagged
        ];
        assert_eq!(bases_behind(&checks), vec!["stale/b"]);
    }

    #[test]
    fn bases_behind_is_empty_when_all_fresh() {
        let checks = vec![("a".to_string(), Some(0)), ("b".to_string(), Some(0))];
        assert!(bases_behind(&checks).is_empty());
    }

    /// A held car is ON the dock and cannot board, so the queue lens
    /// stops listing it (36c3d4ca taught the loading-dock row that a
    /// held car does not board). `boss orient` is the first verb a
    /// session runs, so a car that vanishes from the dock vanishes from
    /// the one read that was meant to un-blind the session. It is named
    /// from the car packets orient has already fetched — no second read,
    /// and the predicate is the shared one (`car::is_parked`) plus the
    /// shared marker reading (`stranded::marked`).
    #[test]
    fn a_held_car_is_named_with_its_reason() {
        let cars = vec![
            car("fix/free", "open", "ready", json!({})),
            car(
                "fix/held",
                "open",
                "ready",
                json!({ "hold": "waiting on an operator action" }),
            ),
        ];
        assert_eq!(
            held_dock_cars(&cars, &[]),
            vec![(
                "fix/held".to_string(),
                "waiting on an operator action".to_string()
            )]
        );
    }

    #[test]
    fn malformed_review_gate_envelope_does_not_hide_the_dock_brake() {
        for poison in [json!({}), json!(null)] {
            let mut held = car("fix/held", "open", "ready", json!({"hold":"David only"}));
            assert_eq!(dock_hold(&held).as_deref(), Some("David only"));
            let review = held["steps"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|s| s["spec_slug"] == "review")
                .unwrap();
            review["metadata"]["gate_submission"] = poison;
            assert_eq!(dock_hold(&held).as_deref(), Some("David only"));
        }
    }

    /// A HELD CAR CARRIES ITS ITEM AS HELD, WITH ITS REASON (backlog
    /// e7f3ed8c). Every section that prints a claim reads this clause —
    /// MY WORK, and since that item OUTRANKS and NEEDS YOU — and "IN
    /// FLIGHT ... at Open for review" read alike for a car about to board
    /// and one that cannot board until an operator releases it: the
    /// reason is the dock's own reading (`held_dock_cars`), not a second.
    #[test]
    fn a_held_car_carries_its_item_as_held_with_its_reason() {
        let held_item = "1e50e66b-0000-4000-8000-000000000000";
        let free_item = "75198b15-0000-4000-8000-000000000000";
        let mut held = car(
            "fix/held",
            "open",
            "ready",
            json!({ "hold": "awaiting an adversarial review" }),
        );
        held["metadata"]["backlog_item"] = json!(held_item);
        let mut free = car("fix/free", "open", "ready", json!({}));
        free["metadata"]["backlog_item"] = json!(free_item);
        let carried = carried_items(&[held, free]);
        assert_eq!(
            carried.whole[held_item],
            "HELD at the dock (car fix/held): awaiting an adversarial review"
        );
        assert_eq!(
            carried.whole[free_item],
            "IN FLIGHT (car fix/free at Open for review)"
        );
    }

    #[test]
    fn open_partial_components_are_named_without_discharging_the_parent() {
        let item = "11111111-0000-4000-8000-000000000000";
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T06:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut row = asg(
            item,
            "backlog-item",
            "build",
            "parent remains",
            "2026-11-01",
            item,
        );
        row["step"]["status"] = json!("active");
        row["run"] = json!({"state":"no-run"});
        let mut held = car(
            "fix/component-held",
            "open",
            "ready",
            json!({"hold":"review owed"}),
        );
        held["id"] = json!("22222222-0000-4000-8000-000000000000");
        held["metadata"][boss_jobs::car::PARTIAL_ITEM] = json!(item);
        let mut proof = owing(
            "33333333-0000-4000-8000-000000000000",
            "fix/component-proof",
            "2026-11-23T05:00:00Z",
            "ready",
            "ready",
            json!({}),
        );
        proof["metadata"][boss_jobs::car::PARTIAL_ITEM] = json!(item);
        let mut old = held.clone();
        old["status"] = json!("closed");
        old["metadata"]["branch"] = json!("fix/historical");
        let cars = vec![proof, old, held];
        let carried = carried_items(&cars);
        let ids = vec!["agent-codex".to_string()];
        let section = my_work_section(Some(&ids), &[row.clone()], &cars, &[], now).join("\n");
        assert!(section.contains("PARTIAL components (2)"), "{section}");
        assert!(section.contains("remaining parent work"), "{section}");
        assert!(
            section.contains("fix/component-held") && section.contains("review owed"),
            "{section}"
        );
        assert!(
            section.contains("fix/component-proof") && section.contains("awaiting proof"),
            "{section}"
        );
        assert!(
            section.contains("landed review (boss dispatch 33333333 --step landed-review)"),
            "{section}"
        );
        assert!(
            section.contains("remaining parent claim(s) with no working run"),
            "{section}"
        );
        assert!(!section.contains("fix/historical"), "{section}");
        assert!(!section.contains("item closes itself"), "{section}");
        let board = json!({"outranks":[{
            "id":item,"kind":"backlog-item","title":"parent remains","priority":"urgent",
            "age_minutes":60,"at":{"slug":"build","status":"active","assignee_id":"agent-codex","run":{"state":"no-run"}}
        }]});
        let outranks = crate::top_board::outranks_lines(&board, &carried).join("\n");
        assert!(
            outranks.contains("PARTIAL components (2)")
                && outranks.contains("remaining parent work"),
            "{outranks}"
        );
        let own = json!({"data":[row],"for":{"ids":ids,"roles":[]}});
        let needs = crate::top_board::needs_you_lines(&Ok(own), &carried).join("\n");
        assert!(
            needs.contains("PARTIAL components (2)") && needs.contains("remaining parent work"),
            "{needs}"
        );
        let mut reverse = cars.clone();
        reverse.reverse();
        assert_eq!(
            my_work_section(Some(&ids), &[row.clone()], &cars, &[], now),
            my_work_section(Some(&ids), &[row.clone()], &reverse, &[], now)
        );
        let closed = cars
            .iter()
            .filter(|c| c["status"] == "closed")
            .cloned()
            .collect::<Vec<_>>();
        let after = my_work_section(Some(&ids), &[row], &closed, &[], now).join("\n");
        assert!(after.contains("STALLED: claimed, no open run"), "{after}");
        assert!(!after.contains("PARTIAL"), "{after}");
    }

    /// A RED DOCK RE-GATE IS NAMED AS NOT BOARDABLE (backlog 2fccbfd6).
    /// Measured 2026-09-27 15:10Z: this verb printed "HELD — none: every
    /// car on the dock can board" while three dock cars had been held
    /// for hours on red re-gates. The car's re-gate stamp carries the
    /// red now, and the line names its gate-run and failing check in the
    /// sentence the yard and the conductor print (`dock_red`).
    #[test]
    fn a_car_whose_dock_regate_is_red_is_named_as_not_boardable() {
        let red = boss_jobs::dock_red::RegateRed {
            gate_run: "48490860-0000-0000-0000-000000000000".into(),
            head: "6919df09aaaa".into(),
            main: "892c1644bbbb".into(),
            verdict: "failed".into(),
            checks: vec!["test".into()],
            garaged: false,
            returned: false,
        };
        let mut reds = car("fix/one-step-changed-refusal", "open", "ready", json!({}));
        reds["metadata"][boss_jobs::dock_red::BASE_REGATE] =
            json!({ "main": red.main, "head": red.head, boss_jobs::dock_red::RED: red.to_value() });
        let cars = vec![car("fix/free", "open", "ready", json!({})), reds];
        let held = held_dock_cars(&cars, &[]);
        assert_eq!(
            held,
            vec![("fix/one-step-changed-refusal".to_string(), red.reason())]
        );
        assert!(
            held[0].1.contains("48490860") && held[0].1.contains("on test"),
            "{}",
            held[0].1
        );
    }

    #[test]
    fn a_phased_dock_red_uses_the_shared_release_phase_line() {
        let branch = "fix/phased";
        let mut car = car(
            branch,
            "open",
            "completed",
            json!({ "hold": "old review hold" }),
        );
        car["steps"].as_array_mut().unwrap().push(json!({
            "spec_slug": "release",
            "status": "active",
            "metadata": {}
        }));
        car["metadata"][boss_jobs::dock_red::BASE_REGATE] = json!({
            boss_jobs::dock_red::RED: {
                "gate_run": "48490860-0000-0000-0000-000000000000",
                "verdict": "failed",
                "checks": ["test"]
            }
        });
        let red = boss_jobs::dock_red::regate_red(&car["metadata"])
            .unwrap()
            .reason();
        let phase = boss_jobs::yard::DockReleaseRow {
            car: boss_jobs::yard::DockCar {
                id: branch.into(),
                title: branch.into(),
                branch: Some(branch.into()),
                parked_since: "2026-12-17".into(),
                red_trains: 0,
            },
            reasons: vec![red.clone()],
        };
        let cars = [car];
        let review = "Review step still held: old review hold".to_string();

        assert_eq!(
            held_dock_cars(&cars, &[]),
            vec![(branch.into(), red), (branch.into(), review.clone())]
        );
        assert_eq!(
            held_dock_cars(&cars, std::slice::from_ref(&phase)),
            vec![(branch.into(), review.clone())]
        );
        let mut phase = phase;
        phase.reasons.push(review);
        assert!(held_dock_cars(&cars, &[phase]).is_empty());
    }

    /// The query string as `(key, value)` pairs — what the server reads,
    /// not what the string looks like.
    fn params(query: &str) -> Vec<(&str, &str)> {
        query
            .split_once('?')
            .map(|(_, q)| q)
            .unwrap_or_default()
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .collect()
    }

    /// A held green is read by its HOLD, a stranded one by a window in
    /// DAYS — neither by a recency COUNT. David, 2026-09-15: the dev-pod
    /// car (gate-run 3164b0d5, green on `--hold` since 17:56Z 09-14)
    /// vanished from every surface after 80 newer gate-runs, because the
    /// approach read the newest N and cross-referenced those. A limit is
    /// not a filter (backlog 2fa96d34): the held read narrows on
    /// `metadata_has=hold` (the `metadata ? $n` door, 4d9aa761) and the
    /// stranded read keeps every run closed inside the retention window
    /// (`closed_within`, the same field the boards use), so a count only
    /// bounds the page and is checked against `total`.
    #[test]
    fn the_held_read_narrows_on_the_hold_and_the_stranded_read_on_days() {
        let held_q = held_gate_runs_query();
        let held = params(&held_q);
        assert!(held.contains(&("kind", "gate-run")), "{held_q}");
        assert!(
            held.contains(&("metadata_has", "hold")),
            "the held lane reads BY THE HOLD: {held_q}"
        );

        let stranded_q = stranded_gate_runs_query();
        let stranded = params(&stranded_q);
        assert!(stranded.contains(&("kind", "gate-run")), "{stranded_q}");
        assert!(
            stranded
                .iter()
                .any(|(k, v)| *k == "closed_within" && v.parse::<u32>().is_ok_and(|d| d >= 7)),
            "the stranded lane is windowed in DAYS, a week or more: {stranded_q}"
        );
        // The page bound is the server's ceiling, not a recency window:
        // the read is judged against `total`, and a count below the
        // ceiling would silently be one.
        for q in [&held_q, &stranded_q] {
            let limit = params(q)
                .iter()
                .find(|(k, _)| *k == "limit")
                .and_then(|(_, v)| v.parse::<i64>().ok());
            assert_eq!(limit, Some(GATE_RUN_PAGE), "{q}");
        }
    }

    /// Backlog 36cc4913: the flakiest check is a number, not a memory.
    /// The FLAKES line is read over the SAME week of gate-runs the
    /// stranded lane reads — one query, one window — counting the
    /// checks on runs a green-after-red stamped `flake_of`, and it is
    /// one line either way.
    #[test]
    fn the_flakes_line_counts_checks_over_the_weeks_gate_runs_and_says_none() {
        let runs = vec![
            gate_run(
                "fix/a",
                json!({ "flake_of": "p1", "flaky_checks": ["test"] }),
                "green",
            ),
            gate_run(
                "fix/b",
                json!({ "flake_of": "p2", "flaky_checks": ["test", "fmt"] }),
                "green",
            ),
            gate_run(
                "fix/c",
                json!({ "regate_of": "p3", "prior_failed": ["clippy"] }),
                "failed",
            ),
            gate_run("fix/d", json!({}), "green"),
        ];
        let line = flakes_line(&runs);
        let none_moved = "\n    FLAKES AT A NEW HEAD — none: no dock re-gate went red then green \
                          at the next main in the last 7 days";
        assert_eq!(
            line,
            format!(
                "\n  FLAKES — 2 check(s) red then green at the same head in the last 7 days: \
                 test: 2, fmt: 1{none_moved}"
            )
        );
        assert_eq!(
            flakes_line(&[]),
            format!(
                "\n  FLAKES — none: no gate went red then green at the same head in the last 7 \
                 days{none_moved}"
            )
        );
        // The window the line names is the window the read narrows on.
        let q = stranded_gate_runs_query();
        assert!(params(&q).contains(&("closed_within", "7")), "{q}");
        assert!(line.contains("last 7 days"), "{line}");
    }

    /// A closed gate-run as the dock's re-gate files it: `dock_regate`
    /// names the car (train/dock_regate.rs `marks`), the verdict and the
    /// receipt ride the `record-verdict` step as the gate writes them.
    fn dock_run(
        car: &str,
        branch: &str,
        sha: &str,
        at: &str,
        verdict: &str,
        fails: &[&str],
    ) -> Value {
        let checks: Vec<Value> = fails
            .iter()
            .map(|n| json!({ "name": n, "result": "fail" }))
            .chain(std::iter::once(json!({ "name": "fmt", "result": "pass" })))
            .collect();
        let receipt = json!({ "verdict": verdict, "head": sha, "checks": checks }).to_string();
        json!({
            "id": format!("{car}-{sha}"),
            "kind": "gate-run",
            "status": "closed",
            "metadata": {
                "branch": branch,
                "sha": sha,
                "opened_at": at,
                "dock_regate": { "car": car, "main": "m" },
            },
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": { "verdict": verdict, "receipt": receipt },
            }],
        })
    }

    /// A FLAKE RE-GATED AT A NEW HEAD IS COUNTED (backlog 4d928d0a, part
    /// 2). Dock re-gate 7b2acdc4 on
    /// feat/experiments-page-shows-what-decides-trust went red on
    /// web-suite, on a spec the car does not touch, and the dock's
    /// re-gate at the next main came back green — a new head, because
    /// the dock replays the car onto main, so the same-head relation
    /// (`flake_of`) never formed and FLAKES did not count it. Two dock
    /// re-gates of one car on one branch are the same parked change
    /// replayed onto two mains; red then green between them is counted
    /// on its own line, because a flake and main's own fix look alike
    /// from here. A red then a builder's green is not counted (the author
    /// may have changed the car), nor a refusal (it judged nothing), nor
    /// a same-head flake already counted above.
    #[test]
    fn a_dock_regate_red_then_green_at_the_next_main_is_counted_on_its_own_line() {
        let mut refused = dock_run(
            "car-4",
            "fix/w",
            "h7",
            "2026-09-27T10:00:00Z",
            "failed",
            &[],
        );
        refused["steps"][0]["metadata"]["receipt"] =
            json!(json!({ "verdict": "refused", "refused_because": "disk floor" }).to_string());
        let mut builder_green =
            dock_run("car-2", "fix/y", "h4", "2026-09-27T11:00:00Z", "green", &[]);
        builder_green["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("dock_regate");
        let mut same_head = dock_run("car-3", "fix/z", "h6", "2026-09-27T11:00:00Z", "green", &[]);
        same_head["metadata"]["flake_of"] = json!("car-3-h5");
        let runs = vec![
            // Newest first, as the jobs API answers: the order is the
            // reader's to establish.
            dock_run(
                "car-1",
                "feat/experiments-page-shows-what-decides-trust",
                "h2",
                "2026-09-27T23:40:00Z",
                "green",
                &[],
            ),
            dock_run(
                "car-1",
                "feat/experiments-page-shows-what-decides-trust",
                "h1",
                "2026-09-27T22:50:00Z",
                "failed",
                &["web-suite"],
            ),
            dock_run(
                "car-2",
                "fix/y",
                "h3",
                "2026-09-27T10:00:00Z",
                "failed",
                &["test"],
            ),
            builder_green,
            dock_run(
                "car-3",
                "fix/z",
                "h5",
                "2026-09-27T10:00:00Z",
                "failed",
                &["clippy"],
            ),
            same_head,
            refused,
            dock_run("car-4", "fix/w", "h8", "2026-09-27T11:00:00Z", "green", &[]),
            // A builder's gate between two dock re-gates: the change may
            // have moved there, so the dock's green is not a replay of
            // the red's change.
            dock_run(
                "car-5",
                "fix/v",
                "h9",
                "2026-09-27T10:00:00Z",
                "failed",
                &["test"],
            ),
            {
                let mut b = dock_run(
                    "car-5",
                    "fix/v",
                    "h10",
                    "2026-09-27T10:30:00Z",
                    "green",
                    &[],
                );
                b["metadata"].as_object_mut().unwrap().remove("dock_regate");
                b
            },
            dock_run(
                "car-5",
                "fix/v",
                "h11",
                "2026-09-27T11:00:00Z",
                "green",
                &[],
            ),
        ];
        let tally = rebased_flakes(&runs);
        // A measurement between the two is no gate of the change.
        let mut measured = runs.clone();
        measured.push({
            let mut m = dock_run("", "fix/v", "m", "", "green", &[]);
            m["metadata"] = crate::gate::measurement::accepted(
                "feat/experiments-page-shows-what-decides-trust",
                &"a".repeat(40),
            );
            m["metadata"]["opened_at"] = json!("2026-09-27T22:55:00Z");
            m
        });
        assert_eq!(rebased_flakes(&measured), tally, "a measurement between");
        assert_eq!(
            tally,
            BTreeMap::from([("web-suite".to_string(), 1usize)]),
            "{tally:?}"
        );
        assert_eq!(
            rebased_flakes_line(&tally, GATE_RUN_WINDOW_DAYS),
            "    FLAKES AT A NEW HEAD — 1 check(s) red then green when the dock re-gated the \
             same car onto the next main in the last 7 days (a flake or main's own fix; the \
             car's change did not move): web-suite: 1"
        );
        assert_eq!(
            rebased_flakes_line(&BTreeMap::new(), GATE_RUN_WINDOW_DAYS),
            "    FLAKES AT A NEW HEAD — none: no dock re-gate went red then green at the next \
             main in the last 7 days"
        );
        assert!(
            flakes_line(&runs).contains("FLAKES AT A NEW HEAD — 1 check(s)"),
            "the FLAKES section carries both counts: {}",
            flakes_line(&runs)
        );
    }

    /// The truncation note is a reading of `total` against the page, and
    /// silent when the page held everything.
    #[test]
    fn a_cut_read_says_how_much_it_read() {
        assert_eq!(cut_note(Some(1200), 1000), Some("1000 of 1200".to_string()));
        assert_eq!(cut_note(Some(415), 415), None);
        assert_eq!(cut_note(None, 415), None, "no total is no claim");
    }

    fn gate_run(branch: &str, md: Value, verdict: &str) -> Value {
        let mut m = md;
        m["branch"] = json!(branch);
        json!({
            "id": branch,
            "kind": "gate-run",
            "status": "closed",
            "metadata": m,
            "steps": [{ "spec_slug": "gate", "metadata": { "verdict": verdict } }],
        })
    }

    /// The held-green lane: a green no car claims WITH a hold, named with
    /// the operator's reason. A stranded green (no hold) is the other
    /// lane's; a train's own gate-run carries a hold too (128b5496) and
    /// is neither — the shared predicate (`stranded::unparked_green`)
    /// decides, not this lane.
    #[test]
    fn a_held_green_is_named_with_its_reason_and_a_train_gate_is_not() {
        let runs = vec![
            gate_run(
                "feat/held",
                json!({ "hold": "lands at the next restart" }),
                "green",
            ),
            gate_run("feat/stranded", json!({}), "green"),
            gate_run(
                "train/20260915-1427",
                json!({ "hold": "train gate", "train_gate": true }),
                "green",
            ),
            gate_run("feat/red-held", json!({ "hold": "x" }), "failed"),
            gate_run("feat/parked", json!({ "hold": "x" }), "green"),
        ];
        assert_eq!(
            held_greens(&runs, &heads(&["feat/parked"])),
            vec![(
                "feat/held".to_string(),
                "lands at the next restart".to_string()
            )]
        );
    }

    /// THE TRAP. `hold: false` is a RELEASED hold, and a `truthy`/`is_some`
    /// reading of the marker would hold the car in this list forever. The
    /// marker semantics live once, in `stranded::marked`; a
    /// hold/no-hold test alone passes with that bug.
    #[test]
    fn a_released_hold_is_not_a_held_car() {
        for released in [json!({ "hold": false }), json!({ "hold": "" })] {
            let cars = vec![car("fix/released", "open", "ready", released.clone())];
            assert!(
                held_dock_cars(&cars, &[]).is_empty(),
                "{released} is a released hold, not a held car"
            );
        }
    }

    /// Only a car still AT the dock can be held there. A boarded car
    /// (review completed, or a train stamp) and a closed one are gone
    /// from the dock, and a hold left on their record is history.
    /// A TROUBLED PACKET MUST LOOK TROUBLED (CLAUDE.md §Diagnosis;
    /// 76d41004). A queued gate-run whose waiter died has no launcher at
    /// all, and until this split it rendered in this verb's QUEUED FOR A
    /// SLOT lane identically to a run waiting its turn — "since
    /// <stamp>", indefinitely. The report must name the packet, how long
    /// nobody has held it, and the recovery that keeps the park intent.
    #[test]
    fn a_stale_filing_is_reported_without_legacy_relaunch_advice() {
        let now = boss_clock_client::wall_now();
        let row = serde_json::json!({"id": "gate-one", "status": "open",
        "opened_at": "2000-01-01T00:00:00Z", "metadata": {
            "gate_filing_pending": true, "branch": "fix/x",
            "queued_at": "2000-01-01T00:00:00Z", "queue_heartbeat_at": "2000-01-01T00:00:00Z"
        }});
        let all = unsubmitted_filing_report(&row, now).unwrap();
        assert!(abandoned_places(&[row], now, crate::gate::QUEUE_PLACE_TTL_SECS).is_empty());
        assert!(
            all.contains("boss gate --withdraw gate-one --reason"),
            "{all}"
        );
        assert!(!all.contains("--rebase"), "{all}");
    }

    #[test]
    fn an_abandoned_place_is_reported_as_troubled_with_its_recovery() {
        let lines = abandoned_report(
            &[AbandonedPlace {
                packet: "fafe8ba4-0000-0000-0000-000000000000".to_string(),
                branch: "fix/two-operator-verbs-stop-lying".to_string(),
                sha: "0448698fcfef9aa8728f9b3381c1de2a89911447".to_string(),
                queued_at: "2026-09-10T22:40:00Z".to_string(),
                idle_secs: Some(11 * 60),
                owed_car: Some("--park-backlog-item 'x'".to_string()),
            }],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let all = lines.join("\n");
        assert!(all.contains("ABANDONED"), "{all}");
        assert!(all.contains("fix/two-operator-verbs-stop-lying"), "{all}");
        assert!(all.contains("fafe8ba4"), "{all}");
        assert!(all.contains("11m"), "how long nobody has held it: {all}");
        assert!(
            all.contains("boss gate fix/two-operator-verbs-stop-lying --wait"),
            "the recovery is a verb the operator can run: {all}"
        );
        assert!(
            all.contains("park intent"),
            "a strand that also owes a car must say so: {all}"
        );
    }

    /// THE RECOVERY REBASES IN THE SAME VERB (backlog e9cdd83f). A waiter
    /// that died has usually been dead long enough for main to move, and
    /// the bare re-gate this line used to print was then refused for its
    /// base. Rebasing by hand moved the head, and the next `boss gate`
    /// matched no open packet (`reusable_packet` keys on the head), so it
    /// filed a NEW gate-run with no `park_*` keys beside the old one —
    /// measured 2026-09-24 on 91594262 and 03af83b4, repaired by hand.
    /// `--rebase` replays inside the verb AFTER the packet is matched on
    /// the head it queued at, so that packet is the one that runs. Its
    /// saved car text is not: the submission writes only what the command
    /// states, so a place that owes a car asks for it (backlog 94b19ac0).
    #[test]
    fn a_recovery_rebases_inside_the_verb_and_asks_for_the_car_text_it_would_drop() {
        let report = |owed_car: Option<&str>| {
            abandoned_report(
                &[AbandonedPlace {
                    packet: "91594262-0000-0000-0000-000000000000".to_string(),
                    branch: "fix/x".to_string(),
                    sha: "0448698fcfef9aa8728f9b3381c1de2a89911447".to_string(),
                    queued_at: "2026-09-24T01:26:24Z".to_string(),
                    idle_secs: Some(160 * 60),
                    owed_car: owed_car.map(str::to_string),
                }],
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .join("\n")
        };
        let (owed, plain) = (report(Some("--park-partial-item 'x'")), report(None));
        for all in [&owed, &plain] {
            assert!(
                all.contains("recover: boss gate fix/x --wait --rebase"),
                "the recovery replays onto main in the verb, never by hand: {all}"
            );
            assert!(!all.contains("keeps its park intent"), "{all}");
        }
        assert!(
            owed.contains("--rebase --park-partial-item 'x' --park-file <file>")
                && owed.contains("GET /api/jobs/91594262-0000-0000-0000-000000000000"),
            "a car is owed: its text is asked for, and where to read it is named: {owed}"
        );
        assert!(!plain.contains("--park-file"), "no car is owed: {plain}");
    }

    /// A VOUCHED STRAND IS WITHDRAWN, NOT RECOVERED (backlog b1c82a82).
    /// Measured 2026-09-28 00:45Z on gate-run 8c2f644a: this line printed
    /// `boss gate <branch> --wait --rebase`, and the verb REFUSED it —
    /// the head already had a current green, carried by car 59e1f436,
    /// and re-gating it would file a twin. The condition is checked
    /// FIRST, and the line names the withdraw door and what closes the
    /// packet on its own, never the recovery the verb refuses.
    #[test]
    fn an_abandoned_place_a_car_already_vouches_for_names_the_withdraw_door() {
        let place = AbandonedPlace {
            packet: "8c2f644a-1b71-4a5a-bb46-cb2f340d59d4".to_string(),
            branch: "feat/credential-broker-mints-github-app-installation-tokens".to_string(),
            sha: "1c82e857aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            queued_at: "2026-09-28T00:20:00Z".to_string(),
            idle_secs: Some(25 * 60),
            owed_car: Some("--park-backlog-item 'x'".to_string()),
        };
        let vouched = BTreeMap::from([(
            place.packet.clone(),
            crate::gate::Vouch {
                car: "59e1f436-0000-4000-8000-000000000000".to_string(),
                head: place.sha.clone(),
                where_it_is: "parked at the dock".to_string(),
            },
        )]);
        // Even a place main also holds reads as vouched: the check is first.
        let landed = BTreeMap::from([(place.packet.clone(), "merged".to_string())]);
        let all = abandoned_report(&[place], &landed, &vouched).join("\n");
        assert!(all.contains("8c2f644a"), "still reported: {all}");
        assert!(all.contains("car 59e1f436"), "names the car: {all}");
        assert!(
            all.contains("boss gate --withdraw 8c2f644a"),
            "names the door: {all}"
        );
        assert!(!all.contains("recover:"), "no refused recovery: {all}");
        assert!(!all.contains("LANDED"), "the vouch is read first: {all}");
        assert!(
            all.contains(&format!("{} min", crate::train::ORPHAN_GATE_RUN_MINUTES)),
            "names what closes it on its own: {all}"
        );
    }

    /// A LANDED STRAND IS SUPERSEDED, NOT RECOVERABLE (backlog e9cdd83f).
    /// On 2026-09-24 orient went on advising a re-gate of 91594262 and
    /// 03af83b4 after both branches had landed; following that line with
    /// park intent is how a twin car is filed (610537b2). The place is
    /// still reported — it is an open packet — but as superseded, with
    /// what closes it, and no verb to run.
    #[test]
    fn an_abandoned_place_whose_work_landed_is_superseded_with_no_recovery() {
        let place = AbandonedPlace {
            packet: "03af83b4-0000-0000-0000-000000000000".to_string(),
            branch: "fix/a-car-names-every-item-it-answers".to_string(),
            sha: "27ebe999aaaa".to_string(),
            queued_at: "2026-09-24T01:24:28Z".to_string(),
            idle_secs: Some(160 * 60),
            owed_car: Some("--park-backlog-item 'x'".to_string()),
        };
        let landed = BTreeMap::from([(
            place.packet.clone(),
            "main already holds its version of every file it changed".to_string(),
        )]);
        let all = abandoned_report(&[place], &landed, &BTreeMap::new()).join("\n");
        assert!(all.contains("03af83b4"), "still reported: {all}");
        assert!(all.contains("LANDED"), "{all}");
        assert!(
            all.contains("main already holds its version of every file it changed"),
            "names how it was judged landed: {all}"
        );
        assert!(
            !all.contains("recover:"),
            "no re-gate for landed work: {all}"
        );
        // What closes it is the orphan settle now (backlog 137c176d), a
        // window after its last beat — not the three-hour clock.
        assert!(
            all.contains(&format!("{} min", crate::train::ORPHAN_GATE_RUN_MINUTES)),
            "names what closes it: {all}"
        );
        assert!(
            !all.contains(&format!("{}h old", crate::train::GATE_DEADLINE_HOURS)),
            "and no longer the Job-deadline clock: {all}"
        );
    }

    /// LANDED IS JUDGED BY `boss merged`'s RULES, on the head the place
    /// queued at and then on the branch — never re-derived here. The
    /// queued head is asked first because a branch deleted by the train
    /// that landed it reads Unknown by ref; the branch second because a
    /// head that moved on and landed supersedes the one queued. Only a
    /// Merged answer supersedes: NotMerged and Unknown leave the recovery
    /// in place, where the gate's own landed guard still stands.
    #[test]
    fn superseded_asks_the_queued_head_then_the_branch_and_only_merged_counts() {
        use crate::merged::{How, Verdict};
        let place = AbandonedPlace {
            packet: "p".to_string(),
            branch: "fix/x".to_string(),
            sha: "0448698f".to_string(),
            queued_at: String::new(),
            idle_secs: None,
            owed_car: Some("--park-backlog-item 'x'".to_string()),
        };
        let asked = std::cell::RefCell::new(Vec::new());
        let by_head = superseded_by_main(&place, |t| {
            asked.borrow_mut().push(t.to_string());
            if t == "0448698f" {
                Verdict::Merged(How::ContentPresent)
            } else {
                Verdict::NotMerged
            }
        });
        assert!(by_head.is_some());
        assert_eq!(asked.borrow().as_slice(), ["0448698f"]);

        let by_branch = superseded_by_main(&place, |t| {
            if t == "fix/x" {
                Verdict::Merged(How::Ancestor)
            } else {
                Verdict::Unknown("branch absent".into())
            }
        });
        assert!(by_branch.is_some());

        assert_eq!(
            superseded_by_main(&place, |_| Verdict::Unknown("no main".into())),
            None
        );
        assert_eq!(superseded_by_main(&place, |_| Verdict::NotMerged), None);

        // A symbolic head (`origin/<branch>`, what `resolve_sha` records
        // when the forge could not answer) is not a head to ask about.
        let symbolic = AbandonedPlace {
            sha: "origin/fix/x".to_string(),
            ..place.clone()
        };
        let asked = std::cell::RefCell::new(Vec::new());
        let _ = superseded_by_main(&symbolic, |t| {
            asked.borrow_mut().push(t.to_string());
            Verdict::NotMerged
        });
        assert_eq!(asked.borrow().as_slice(), ["fix/x"]);
    }

    /// NO STRAND, NO SECTION — and no alarm language for a healthy
    /// queue. An empty report prints nothing: the queue lane above
    /// already says how many places are held.
    #[test]
    fn a_healthy_queue_reports_no_abandoned_section() {
        assert!(abandoned_report(&[], &BTreeMap::new(), &BTreeMap::new()).is_empty());
    }

    /// A RECOVERY LINE THAT NAMES NO BRANCH IS NOT ADVICE. A packet with
    /// no `branch` cannot be re-gated by name, so the strand is still
    /// reported — an operator has to see it — but without a verb that
    /// would run `boss gate  --wait` and fail on an empty argument.
    #[test]
    fn a_place_with_no_branch_is_named_without_a_verb_to_run() {
        let lines = abandoned_report(
            &[AbandonedPlace {
                packet: "c0ffee00-0000-0000-0000-000000000000".to_string(),
                branch: String::new(),
                sha: String::new(),
                queued_at: "2026-09-10T22:40:00Z".to_string(),
                idle_secs: Some(600),
                owed_car: None,
            }],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let all = lines.join("\n");
        assert!(
            all.contains("c0ffee00"),
            "the strand is still reported: {all}"
        );
        assert!(!all.contains("recover:"), "no verb without a branch: {all}");
    }

    /// AN UNREADABLE STAMP IS STILL A STRAND. A place whose `queued_at`
    /// does not parse can never be launched (the queue cannot order it),
    /// so it is reported — with its idle time named as unknown rather
    /// than guessed.
    #[test]
    fn an_unreadable_place_is_reported_without_inventing_an_age() {
        let lines = abandoned_report(
            &[AbandonedPlace {
                packet: "deadbeef-0000-0000-0000-000000000000".to_string(),
                branch: "fix/x".to_string(),
                sha: String::new(),
                queued_at: "yesterday".to_string(),
                idle_secs: None,
                owed_car: None,
            }],
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let all = lines.join("\n");
        assert!(
            all.contains("unreadable") || all.contains("unknown"),
            "{all}"
        );
        assert!(!all.contains("0m"), "never an invented age: {all}");
    }

    #[test]
    fn a_car_that_left_the_dock_is_not_held_on_it() {
        let held = json!({ "hold": "x" });
        let boarded = car("fix/boarded", "open", "completed", held.clone());
        let closed = car("fix/closed", "closed", "ready", held.clone());
        assert!(held_dock_cars(&[boarded, closed], &[]).is_empty());
    }

    // ---- SKIPPED REPEATEDLY (94896e74) ---------------------------------

    fn skipped_car(branch: &str, status: &str, review: &str, skips: Value, reason: &str) -> Value {
        let mut c = car(branch, status, review, json!({}));
        c["metadata"] = json!({ "branch": branch, "skips": skips, "skip_reason": reason });
        c
    }

    /// ITEM 10 OF BACKLOG 7919fdcc — THE PIN. The dock's streak is read at
    /// the conductor's own threshold, and a car appears on this list
    /// exactly when the conductor owes it a left-behind alarm (for a car
    /// that names none yet): one threshold, two readers, held equal here
    /// across the boundary rather than by a comment. `skips` is a
    /// different counter and moves nothing on this list.
    #[test]
    fn the_left_behind_list_is_exactly_the_cars_the_alarm_is_due_for() {
        let left = |trains: Value, skips: u64| {
            let mut c = car("fix/held", "open", "ready", json!({}));
            c["metadata"] = json!({
                "branch": "fix/held",
                boss_jobs::car::LEFT_BEHIND_TRAINS: trains,
                "skips": skips,
                "skip_reason": "its dock re-gate is red on test",
            });
            c
        };
        for n in 0..=crate::train::LEFT_BEHIND_ALARM_TRAINS + 3 {
            let c = left(json!(n), 0);
            assert_eq!(
                !left_behind_dock_cars(std::slice::from_ref(&c)).is_empty(),
                crate::train::left_behind_alarm_due(&c, n),
                "at {n} departures the list and the alarm disagree"
            );
        }
        assert!(
            left_behind_dock_cars(&[left(json!(null), 40)]).is_empty(),
            "assembly's skips are not the dock's streak"
        );
        assert_eq!(
            left_behind_dock_cars(&[left(json!(4), 0)]),
            vec![(
                "fix/held".to_string(),
                4,
                "its dock re-gate is red on test".to_string()
            )]
        );
        assert!(
            left_behind_dock_cars(&[{
                let mut c = left(json!(9), 0);
                c["status"] = json!("closed");
                c
            }])
            .is_empty(),
            "a car that left the dock is not left behind on it"
        );
    }

    /// ONE SKIP IS ROUTINE. 39% of trains carry a skipped branch and
    /// depart anyway, so a car refused once — or four times — prints
    /// nothing. A line on a normal occurrence is how a surface becomes
    /// noise and then becomes unread, which is the defect this lane
    /// exists to fix, not to repeat.
    #[test]
    fn a_dock_whose_cars_are_skipped_now_and_then_says_nothing() {
        let cars = vec![
            skipped_car("fix/a", "open", "ready", json!(1), "conflict: a.rs"),
            skipped_car("fix/b", "open", "ready", json!(4), "conflict: b.rs"),
            car("fix/clean", "open", "ready", json!({})),
        ];
        assert!(troubled_dock_cars(&cars).is_empty());
    }

    /// REPETITION IS THE SIGNAL. At the threshold the car is named with
    /// its count and the reason the last window gave — the two facts the
    /// conductor already recorded and no read carried.
    #[test]
    fn a_car_refused_over_and_over_is_named_with_its_count_and_reason() {
        let cars = vec![
            skipped_car("fix/a", "open", "ready", json!(5), "conflict: steps.rs"),
            skipped_car("fix/deep", "open", "ready", json!(23), "conflict: a.rs"),
        ];
        assert_eq!(
            troubled_dock_cars(&cars),
            vec![
                ("fix/deep".to_string(), 23, "conflict: a.rs".to_string()),
                ("fix/a".to_string(), 5, "conflict: steps.rs".to_string()),
            ],
            "deepest first: the car nobody can land is the one being decided about"
        );
    }

    /// Only a car still AT the dock can be refused there. A boarded car
    /// has its `skips` cleared in the same write that stamps the train,
    /// but a stale stamp on a car that left must not paint trouble
    /// either — the dock predicate answers that, not the stamp.
    #[test]
    fn a_car_that_left_the_dock_is_not_troubled_on_it() {
        let cars = vec![
            skipped_car(
                "fix/boarded",
                "open",
                "completed",
                json!(9),
                "conflict: a.rs",
            ),
            skipped_car("fix/closed", "closed", "ready", json!(9), "conflict: a.rs"),
        ];
        assert!(troubled_dock_cars(&cars).is_empty());
    }

    /// A MALFORMED COUNT IS NOT A STALL, and a missing reason is not a
    /// blank line. Neither may invent trouble, and neither may hide a
    /// car that has one.
    #[test]
    fn a_count_that_is_not_a_count_paints_nothing_and_a_missing_reason_says_so() {
        for stamp in [json!("many"), json!(-9), json!(null), json!(9.5)] {
            let cars = vec![skipped_car("fix/a", "open", "ready", stamp.clone(), "x")];
            assert!(
                troubled_dock_cars(&cars).is_empty(),
                "{stamp} is not a count of anything"
            );
        }
        let cars = vec![skipped_car("fix/a", "open", "ready", json!(7), "")];
        assert_eq!(
            troubled_dock_cars(&cars),
            vec![("fix/a".to_string(), 7, "no reason recorded".to_string())],
            "seven refusals are still seven refusals with no reason on the car"
        );
    }

    // ---- CANNOT BOTH BOARD (5c567c27) ---------------------------------

    /// A parked car carrying the conductor's merge preview as
    /// `preview_dock` writes it: `(branch, files)` it conflicts with,
    /// measured over the parked set `set`.
    fn previewed(branch: &str, review: &str, set: &str, co: &[(&str, &[&str])]) -> Value {
        let mut c = car(branch, "open", review, json!({}));
        let co: Vec<Value> = co
            .iter()
            .map(|(b, f)| json!({ "branch": b, "files": f }))
            .collect();
        // The car vouches for DOCK_HEAD and the preview measured it —
        // the steady state; `repointed` below moves the car off it.
        c["metadata"]["regate_receipt"] =
            json!(format!(r#"{{"verdict":"green","head":"{DOCK_HEAD}"}}"#));
        c["metadata"]["merge_preview"] = json!({
            "vs_main": { "clean": true },
            "conflicts_with": co,
            "anchored": { "main": "m", "head": DOCK_HEAD, "parked_set": set },
            "checked_at": "2026-09-23T10:10:55Z",
        });
        c
    }

    const DOCK_HEAD: &str = "ad0f99f6aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const REPOINTED_HEAD: &str = "b1ec12e8bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// The car after `boss rerail --finish` moved it to a new head, its
    /// preview not yet rewritten — the conductor's next tick does that.
    fn repointed(mut c: Value) -> Value {
        c["metadata"]["regate_receipt"] = json!(format!(
            r#"{{"verdict":"green","head":"{REPOINTED_HEAD}"}}"#
        ));
        c
    }

    /// A PAIR IS READ ONLY OFF PREVIEWS MEASURED AGAINST THE HEADS THE
    /// CARS CARRY (backlog 43a7fc47). The parked-set anchor moves only
    /// when the conductor next measures, so after a rerail every car
    /// still carries the old set, and the set check alone passes a pair
    /// computed against a head one of them no longer has.
    #[test]
    fn a_pair_measured_against_a_head_one_car_no_longer_carries_is_not_named() {
        let cars = vec![
            repointed(previewed(
                "fix/b",
                "ready",
                "s1",
                &[("fix/a", &["WorldMap.svelte"])],
            )),
            previewed("fix/a", "ready", "s1", &[("fix/b", &["WorldMap.svelte"])]),
        ];
        assert!(unboardable_pairs(&cars).is_empty());
    }

    /// THE PAIR IS NAMED ONCE, with its files. On 2026-09-20 three cars
    /// each green alone could not board together (WorldMap.svelte in two
    /// of them) and the pipeline stopped nine and a half hours; the
    /// conductor's merge preview had been measuring exactly that pair on
    /// every tick since 12a25f3e and nothing read it. A conflict is
    /// symmetric, so both cars carry it — one line, not two.
    #[test]
    fn two_dock_cars_that_conflict_with_each_other_are_one_named_pair() {
        let cars = vec![
            previewed("fix/b", "ready", "s1", &[("fix/a", &["WorldMap.svelte"])]),
            previewed("fix/a", "ready", "s1", &[("fix/b", &["WorldMap.svelte"])]),
            previewed("fix/clean", "ready", "s1", &[]),
        ];
        assert_eq!(
            unboardable_pairs(&cars),
            vec![(
                "fix/a".to_string(),
                "fix/b".to_string(),
                vec!["WorldMap.svelte".to_string()],
            )]
        );
    }

    /// A PREVIEW IS STALE, NOT WRONG, WHEN ITS SET MOVED. The conductor
    /// rewrites only the cars still parked-ready, so a car that boarded,
    /// or is held, keeps the preview of the dock it last saw. Only two
    /// previews measured over the SAME parked set (one tick) may pair,
    /// and only two cars still at the dock — a pair with a car that has
    /// left is a conflict nobody will meet. Measured live 2026-09-23:
    /// five cars stamped at 09:50 still named a branch whose own 10:10
    /// preview no longer named them.
    #[test]
    fn a_pair_from_another_tick_or_with_a_car_that_left_is_not_named() {
        let cars = vec![
            previewed("fix/a", "ready", "s1", &[("fix/b", &["x.rs"])]),
            previewed("fix/b", "ready", "s2", &[("fix/a", &["x.rs"])]),
            previewed("fix/c", "ready", "s3", &[("fix/gone", &["y.rs"])]),
            previewed("fix/gone", "completed", "s3", &[("fix/c", &["y.rs"])]),
        ];
        assert!(unboardable_pairs(&cars).is_empty());
    }

    /// No preview is no verdict — a car the conductor never measured
    /// pairs with nothing, rather than reading as either side of one.
    #[test]
    fn a_car_without_a_preview_pairs_with_nothing() {
        let cars = vec![
            previewed("fix/a", "ready", "s1", &[("fix/b", &["x.rs"])]),
            car("fix/b", "open", "ready", json!({})),
        ];
        assert!(unboardable_pairs(&cars).is_empty());
    }

    // ---- CONFLICTS WITH MAIN (20d0d717) -------------------------------

    /// A parked car whose preview, measured over `set` at `at`, says it no
    /// longer merges onto main on `files`.
    const DOCK_MAIN: &str = "1d917084aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn dock_replay_conflicts_require_a_witness_and_both_exact_forge_refs() {
        const BRANCH: &str = "fix/replay-conflict";
        let mut car = previewed(BRANCH, "ready", "s1", &[]);
        // The witness's main can differ from the dock's earlier read.
        let stamp = json!({
            "main": "earlier-main",
            "head": "",
            "gate_run": "",
            "refused": "replay hit a conflict",
            "conflict": { "main": DOCK_MAIN, "head": DOCK_HEAD },
        });
        let key = crate::train::dock_regate::BASE_REGATE;
        car["metadata"][key] = stamp.clone();
        let refs = BTreeMap::from([("main", DOCK_MAIN), (BRANCH, DOCK_HEAD)]);
        let rows = |car: &Value, refs: &BTreeMap<&str, &str>| {
            witnessed_dock_replay_conflicts(std::slice::from_ref(car), refs)
                .into_iter()
                .map(|(_, line)| line)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&car, &refs),
            vec!["    fix/replay-conflict  —  head ad0f99f6 onto main@1d917084"]
        );
        for refs in [
            BTreeMap::from([("main", DOCK_MAIN)]),
            BTreeMap::from([(BRANCH, DOCK_HEAD)]),
            BTreeMap::from([("main", "1d917084"), (BRANCH, DOCK_HEAD)]),
            BTreeMap::from([("main", DOCK_MAIN), (BRANCH, "ad0f99f6")]),
            BTreeMap::from([("main", DOCK_MAIN), (BRANCH, REPOINTED_HEAD)]),
            BTreeMap::from([("main", REPOINTED_HEAD), (BRANCH, DOCK_HEAD)]),
        ] {
            assert!(rows(&car, &refs).is_empty(), "{refs:?}");
        }
        assert!(rows(&repointed(car.clone()), &refs).is_empty());
        for status in ["closed", "completed"] {
            let mut departed = car.clone();
            if status == "closed" {
                departed["status"] = json!(status);
            } else {
                departed["steps"][0]["status"] = json!(status);
            }
            assert!(rows(&departed, &refs).is_empty(), "{status}");
        }
        // The writer puts both fields on a refused stamp. The general
        // stamp reader's legacy defaults cannot qualify missing fields.
        for field in ["head", "gate_run"] {
            let mut malformed = car.clone();
            malformed["metadata"][key][field] = json!(42);
            assert!(rows(&malformed, &refs).is_empty(), "numeric {field}");
            malformed["metadata"][key]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(rows(&malformed, &refs).is_empty(), "missing {field}");
        }
        car["metadata"][key]["gate_run"] = json!("another-gate");
        assert!(rows(&car, &refs).is_empty());
        car["metadata"][key] = stamp;
        car["metadata"][key]["conflict"] = Value::Null;
        assert!(rows(&car, &refs).is_empty());
    }

    #[test]
    fn a_current_dock_replay_conflict_requires_the_conductors_actual_stamp_write() {
        use crate::identity::CONDUCTOR;
        use crate::train::dock_regate::{BASE_REGATE, conductor_replay_conflict_event};
        use ReplayStampAttribution::{
            Conductor, InconclusiveHistory, MissingPredecessor, OtherWriter, SameHeadsRestamp,
        };

        let branch = "fix/replay-conflict";
        let id = "777774ad-6300-4af7-897c-11fd602b6f6d";
        let stamp_id = "8d33c426-38d0-4255-8b37-ad04f0189ef8";
        let mut car = previewed(branch, "ready", "s1", &[]);
        car["id"] = json!(id);
        car["kind"] = json!("ship-a-change");
        let before = car["metadata"].clone();
        car["metadata"][BASE_REGATE] = json!({
            "main": "earlier-main",
            "head": "",
            "gate_run": "",
            "refused": "replay hit a conflict",
            "conflict": { "main": DOCK_MAIN, "head": DOCK_HEAD },
        });
        let event = |event_id: &str, actor: &str, metadata: &Value| {
            json!({
                "event_id": event_id,
                "actor": actor,
                "source": "jobs",
                "kind": "jobs.job.updated",
                "job_id": id,
                "payload": {
                    "_actor": actor, "id": id, "kind": "ship-a-change", "status": "open",
                    "metadata": metadata,
                },
            })
        };
        let earlier = event("0f14faf8-27c9-4d31-b01b-d49269987dd7", CONDUCTOR, &before);
        let stamped = event(stamp_id, CONDUCTOR, &car["metadata"]);
        let copied = event(
            "c67ad934-2861-40c3-8452-f54791b9ddee",
            "agent-someone",
            &car["metadata"],
        );
        let refs = BTreeMap::from([("main", DOCK_MAIN), (branch, DOCK_HEAD)]);
        let read = |events: &[Value]| conductor_replay_conflict_event(&car, &refs, events);
        let expected = uuid::Uuid::parse_str(stamp_id).unwrap();
        assert_eq!(
            read(&[earlier.clone(), stamped.clone(), copied.clone()]),
            Conductor(expected)
        );

        // A later conductor write of something else does not authenticate
        // an operator's conflict stamp inherited in that snapshot.
        let other_writer = read(&[earlier.clone(), copied.clone(), stamped.clone()]);
        let other_event = uuid::Uuid::parse_str(copied["event_id"].as_str().unwrap()).unwrap();
        assert_eq!(
            other_writer,
            OtherWriter {
                actor: "agent-someone".into(),
                event: other_event,
            }
        );
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&Ok(other_writer))),
            format!("stamp written by \"agent-someone\" in event {other_event}")
        );
        // Writing an unrelated field on the stamp still carries the same
        // unattributed conflict and must never launder it.
        let mut copied_and_rewritten = stamped.clone();
        copied_and_rewritten["payload"]["metadata"][BASE_REGATE]["at"] = json!("later");
        let mut rewritten_car = car.clone();
        rewritten_car["metadata"][BASE_REGATE]["at"] = json!("later");
        assert_eq!(
            conductor_replay_conflict_event(
                &rewritten_car,
                &refs,
                &[earlier.clone(), copied.clone(), copied_and_rewritten],
            ),
            SameHeadsRestamp
        );
        // Dropping an unrecognized field on the conflict still retains
        // the same two heads. Compare the witness those fields name.
        let mut extra = copied;
        extra["payload"]["metadata"][BASE_REGATE]["conflict"]["note"] = json!("copied");
        assert_eq!(
            read(&[earlier.clone(), extra, stamped.clone()]),
            SameHeadsRestamp
        );
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&Ok(SameHeadsRestamp))),
            "same-head restamp, original writer unverified"
        );
        // A truncated tail cannot identify the writer.
        let bounded_tail = read(std::slice::from_ref(&stamped));
        assert_eq!(bounded_tail, MissingPredecessor);
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&Ok(bounded_tail))),
            "audit window (up to 12 rows) has no snapshot before the stamp"
        );
        assert_eq!(
            read(&[stamped.clone(), earlier.clone()]),
            InconclusiveHistory
        );
        let mut malformed = stamped.clone();
        malformed["payload"]["_actor"] = json!("agent-someone");
        assert_eq!(read(&[earlier.clone(), malformed]), InconclusiveHistory);
        let mut foreign = stamped.clone();
        foreign["job_id"] = json!("another-car");
        assert_eq!(read(&[earlier.clone(), foreign]), InconclusiveHistory);
        let mut stale = car.clone();
        stale["metadata"][BASE_REGATE]["at"] = json!("replacement");
        assert_eq!(
            conductor_replay_conflict_event(&stale, &refs, &[earlier.clone(), stamped.clone()],),
            InconclusiveHistory
        );
        let moved_refs = BTreeMap::from([("main", REPOINTED_HEAD), (branch, DOCK_HEAD)]);
        assert_eq!(
            conductor_replay_conflict_event(&car, &moved_refs, &[earlier, stamped]),
            InconclusiveHistory
        );
    }

    #[tokio::test]
    async fn dock_replay_audit_reads_only_the_bounded_job_history() {
        use crate::sor_client::{api_at, machine_client, stub::one_response};

        let id = "777774ad-6300-4af7-897c-11fd602b6f6d";
        let car = json!({ "id": id });
        let http = machine_client().unwrap();
        let (base, request) = one_response("403 Forbidden", "{}").await;
        let read = dock_replay_stamp_event(&car, &BTreeMap::new(), async |path| {
            api_at(&http, &base, reqwest::Method::GET, path, None).await
        })
        .await;
        assert!(
            request
                .await
                .unwrap()
                .unwrap()
                .starts_with(&format!("GET /api/jobs/{id}/events?limit=12 HTTP/1.1"))
        );
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&read)),
            "stamp audit unavailable (request failed)"
        );

        let oversized = dock_replay_stamp_event(&car, &BTreeMap::new(), async |_| {
            Ok(Some(json!({ "data": vec![Value::Null; 13] })))
        })
        .await;
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&oversized)),
            "stamp audit unavailable (response exceeded the row limit)"
        );
        assert_eq!(
            dock_replay_stamp_diagnostic(None),
            "stamp audit skipped (car lookup limit)"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn dock_replay_audit_names_a_timed_out_read() {
        let car = json!({ "id": "777774ad-6300-4af7-897c-11fd602b6f6d" });
        let start = tokio::time::Instant::now();
        let read = dock_replay_stamp_event(&car, &BTreeMap::new(), async |_| {
            std::future::pending::<Result<Option<Value>>>().await
        })
        .await;
        assert_eq!(start.elapsed(), std::time::Duration::from_secs(8));
        assert_eq!(
            dock_replay_stamp_diagnostic(Some(&read)),
            "stamp audit unavailable (read timed out)"
        );
    }

    fn off_main(branch: &str, review: &str, set: &str, at: &str, files: &[&str]) -> Value {
        let mut c = previewed(branch, review, set, &[]);
        c["metadata"]["merge_preview"]["vs_main"] = json!({ "clean": false, "files": files });
        c["metadata"]["merge_preview"]["anchored"]["main"] = json!(DOCK_MAIN);
        c["metadata"]["merge_preview"]["checked_at"] = json!(at);
        c
    }

    /// THE VERDICT THE CONDUCTOR ALREADY MEASURED IS NAMED, with its
    /// files and the main it was measured on. Car 5fba0bda carried
    /// `vs_main.clean=false` on 2026-09-23 while orient called it only
    /// FRESHNESS-stale — a re-gate cannot fix a conflict with main.
    #[test]
    fn a_dock_car_that_conflicts_with_main_is_named_with_its_files() {
        let cars = vec![
            off_main(
                "fix/my-work",
                "ready",
                "s1",
                "2026-09-23T10:10:55Z",
                &["orient.rs"],
            ),
            previewed("fix/clean", "ready", "s1", &[]),
        ];
        assert_eq!(
            conflicts_with_main(&cars, Some(DOCK_MAIN)),
            vec![MainConflict {
                branch: "fix/my-work".to_string(),
                files: vec!["orient.rs".to_string()],
                main: "1d917084".to_string(),
                observed_main: Some("1d917084".to_string()),
                measured: Some("ad0f99f6".to_string()),
                carries: Some("ad0f99f6".to_string()),
                checked_at: "2026-09-23T10:10:55Z".to_string(),
                current: true,
            }]
        );
    }

    /// A VERDICT ON A HEAD THE CAR NO LONGER CARRIES IS STALE, NOT A
    /// CONFLICT (backlog 43a7fc47). Measured 2026-09-27 20:57Z: car
    /// fix/it-registry-read-failures-provenance-and-shadow-list was
    /// repointed to its -rerail head b1ec12e8 (merges clean) at ~20:51Z,
    /// and orient still named it under CONFLICTS WITH MAIN off a preview
    /// computed at 20:50:27Z against ad0f99f6 — the sweep rewrote it at
    /// 21:00:29Z. The operator re-planned around it; a second instance
    /// at 22:58Z cost a needless rerail. The row now says which head the
    /// verdict was measured against and that the car carries another.
    #[test]
    fn a_main_conflict_measured_against_a_head_the_car_no_longer_carries_is_stale() {
        let cars = vec![repointed(off_main(
            "fix/it-registry-read-failures-provenance-and-shadow-list",
            "ready",
            "s1",
            "2026-09-27T20:50:27Z",
            &["registry.rs"],
        ))];
        let rows = conflicts_with_main(&cars, Some(DOCK_MAIN));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(!rows[0].current, "{rows:?}");
        assert_eq!(rows[0].measured.as_deref(), Some("ad0f99f6"));
        assert_eq!(rows[0].carries.as_deref(), Some("b1ec12e8"));
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-27T20:57:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let line = main_conflict_line(&rows[0], now);
        assert!(
            line.contains("preview stale")
                && line.contains("ad0f99f6")
                && line.contains("b1ec12e8")
                && line.contains("6 min ago"),
            "{line}"
        );
        assert!(
            !line.contains("registry.rs"),
            "a stale verdict names no files: {line}"
        );
    }

    /// A preview that names no head — written before the head was part of
    /// the anchor — cannot say which head it judged, so its conflict is
    /// stale too rather than a verdict; the conductor's next tick
    /// rewrites it with the head.
    #[test]
    fn a_main_conflict_whose_preview_names_no_head_is_stale() {
        let mut c = off_main(
            "fix/old-writer",
            "ready",
            "s1",
            "2026-09-23T10:10:55Z",
            &["a.rs"],
        );
        c["metadata"]["merge_preview"]["anchored"]
            .as_object_mut()
            .unwrap()
            .remove("head");
        let rows = conflicts_with_main(&[c], Some(DOCK_MAIN));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(!rows[0].current);
        assert_eq!(rows[0].measured, None);
    }

    /// The current verdict carries its head and its age beside main, so
    /// the row can be judged without re-deriving when it was measured
    /// (the second 2026-09-27 instance asked for exactly this).
    #[test]
    fn a_current_main_conflict_row_names_its_files_head_main_and_age() {
        let cars = vec![off_main(
            "fix/my-work",
            "ready",
            "s1",
            "2026-09-23T10:10:55Z",
            &["orient.rs"],
        )];
        let rows = conflicts_with_main(&cars, Some(DOCK_MAIN));
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-23T10:40:55Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(
            main_conflict_line(&rows[0], now),
            "    fix/my-work  —  orient.rs  (head ad0f99f6 onto main@1d917084, checked 30 min ago)"
        );
    }

    /// Only the dock's CURRENT measurement is read: a car whose preview
    /// carries an older parked set (held, or measured before the dock
    /// moved) and a car no longer at the dock are both silent — the
    /// same rule the pairs above obey (5c567c27).
    #[test]
    fn a_stale_or_departed_main_conflict_is_not_named() {
        // `previewed` stamps 10:10:55, so fix/now carries the newest set.
        let cars = vec![
            previewed("fix/now", "ready", "s2", &[]),
            off_main(
                "fix/old-set",
                "ready",
                "s1",
                "2026-09-23T09:50:00Z",
                &["a.rs"],
            ),
            off_main(
                "fix/boarded",
                "completed",
                "s2",
                "2026-09-23T10:10:55Z",
                &["b.rs"],
            ),
        ];
        assert!(conflicts_with_main(&cars, Some(DOCK_MAIN)).is_empty());
    }

    #[test]
    fn a_main_conflict_needs_an_exact_current_main_anchor() {
        let mut car = off_main(
            "fix/waiting",
            "ready",
            "s1",
            "2026-09-23T10:10:55Z",
            &["orient.rs"],
        );
        let moved_main = "1d917084bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-23T10:20:55Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for head in [Some(moved_main), Some("1d917084"), None] {
            let rows = conflicts_with_main(std::slice::from_ref(&car), head);
            assert_eq!(rows.len(), 1);
            assert!(!rows[0].current, "main {head:?}: {rows:?}");
            let line = main_conflict_line(&rows[0], now);
            assert!(line.contains("preview stale"), "{line}");
            assert!(!line.contains("orient.rs"), "{line}");
            if head.is_none() {
                assert!(line.contains("observed main unavailable"), "{line}");
            }
        }
        car["metadata"]["merge_preview"]["anchored"]
            .as_object_mut()
            .unwrap()
            .remove("main");
        let rows = conflicts_with_main(&[car], Some(DOCK_MAIN));
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].current, "missing main anchor: {rows:?}");
    }

    // ---- MY WORK (65a89769) --------------------------------------------

    /// One assignment row as `/api/jobs/assignments` answers it (the
    /// measured shape, 2026-09-18): the packet's identity beside the
    /// step, and the admission date this car adds to the row.
    fn asg(job: &str, workflow: &str, slug: &str, title: &str, opened: &str, step: &str) -> Value {
        json!({
            "job_id": job,
            "job_title": title,
            "workflow": workflow,
            "opened_on": opened,
            "priority": "standard",
            "recovery_window": null,
            "step": { "id": step, "spec_slug": slug, "kind": "task", "status": "ready" },
        })
    }

    #[test]
    fn my_work_shows_a_blocker_after_actionable_work() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T02:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut blocked = asg(
            "11111111-0000-4000-8000-000000000000",
            "backlog-item",
            "build",
            "Waiting for merge",
            "2026-11-23",
            "blocked",
        );
        blocked["priority"] = json!("urgent");
        blocked["step"]["status"] = json!("active");
        blocked["run"] = json!({"state": "no-run"});
        blocked["blocked_on"] = json!("33333333:merged");
        let mut deferred = asg(
            "44444444-0000-4000-8000-000000000000",
            "backlog-item",
            "build",
            "Waiting for a week of readings",
            "2026-11-22",
            "deferred",
        );
        deferred["deferred"] = json!("deferred until 2027-01-05");
        let ready = asg(
            "22222222-0000-4000-8000-000000000000",
            "backlog-item",
            "build",
            "Available to build",
            "2026-11-24",
            "ready",
        );

        let lines = my_work_section(
            Some(&["agent-claude".to_string()]),
            &[blocked, deferred, ready],
            &[],
            &[],
            now,
        );
        let all = lines.join("\n");
        assert!(
            lines[0].contains("1 ready/active step(s) and 2 blocked"),
            "{all}"
        );
        assert!(!all.contains("STALLED"), "{all}");
        assert!(lines[2].contains("Available to build"), "{all}");
        assert!(all.contains("blocked-on 33333333:merged"), "{all}");
        assert!(all.contains("— deferred until 2027-01-05"), "{all}");
    }

    #[test]
    fn my_work_shows_the_backlog_outcome_only_when_the_server_reports_it() {
        let row = |kind, step| {
            asg(
                "11111111-0000-4000-8000-000000000000",
                kind,
                "build",
                "An item",
                "2026-11-29",
                step,
            )
        };
        let mut tagged = row("backlog-item", "tagged");
        tagged["company_outcome"] = json!("public-front-door");
        let mut upkeep = row("backlog-item", "upkeep");
        upkeep["company_outcome"] = json!("upkeep");
        let legacy = row("backlog-item", "legacy");
        let mut generic = row("ship-a-change", "generic");
        generic["company_outcome"] = json!("upkeep");
        let now = "2026-11-29T23:00:00Z".parse().expect("instant");
        let render = |row: &Value| {
            my_work_lines(std::slice::from_ref(row), &Default::default(), now).join("\n")
        };
        assert!(render(&tagged).contains("[public-front-door]"));
        assert!(render(&upkeep).contains("[upkeep]"));
        assert!(!render(&legacy).contains("[upkeep]"));
        assert!(!render(&generic).contains("[upkeep]"));
    }

    /// Readers first (design 67f17da0 D3, 2026-12-08): MY WORK names a
    /// row served with its priority as the NUMBER as with the word. A
    /// string read ranked the row urgent and printed no word for it.
    #[test]
    fn my_work_names_a_served_priority_number_as_its_word() {
        let now = "2026-11-29T23:00:00Z".parse().expect("instant");
        let render = |p: Value| {
            let mut row = asg(
                "11111111-0000-4000-8000-000000000000",
                "backlog-item",
                "build",
                "An item",
                "2026-11-29",
                "s",
            );
            row["priority"] = p;
            my_work_lines(std::slice::from_ref(&row), &Default::default(), now).join("\n")
        };
        let word = render(json!("urgent"));
        assert!(word.contains(" build urgent An item"), "{word}");
        assert_eq!(render(json!(800)), word);
    }

    /// Readers before writers (backlog 9ca42fe5, note_rank_readers_left):
    /// MY WORK ranks by the NUMBER, as `dispatch --next` takes work since
    /// car b1a0a277, and names any priority that drains ahead of
    /// standard. On the old four-step rank a 650 sorted by age among the
    /// 200s and printed no priority at all.
    #[test]
    fn my_work_ranks_and_names_a_priority_between_the_legacy_numbers() {
        let now = "2026-11-29T23:00:00Z".parse().expect("instant");
        let row = |job: &str, title: &str, opened: &str, p: Value| {
            let mut row = asg(job, "backlog-item", "build", title, opened, job);
            row["priority"] = p;
            row
        };
        let older = row(
            "11111111-0000-4000-8000-000000000000",
            "Older standard",
            "2026-11-20",
            json!(200),
        );
        let raised = row(
            "22222222-0000-4000-8000-000000000000",
            "Raised item",
            "2026-11-28",
            json!(650),
        );
        let lines = my_work_lines(&[older.clone(), raised.clone()], &Default::default(), now);
        let all = lines.join("\n");
        let at = |t: &str| lines.iter().position(|l| l.contains(t)).expect(t);
        assert!(at("Raised item") < at("Older standard"), "{all}");
        assert!(all.contains(" build 650 Raised item"), "{all}");
        let later = row(
            "33333333-0000-4000-8000-000000000000",
            "Scheduled chore",
            "2026-11-01",
            json!("scheduled"),
        );
        let lines = my_work_lines(&[later, older], &Default::default(), now);
        let all = lines.join("\n");
        let at = |t: &str| lines.iter().position(|l| l.contains(t)).expect(t);
        assert!(at("Older standard") < at("Scheduled chore"), "{all}");
        assert!(all.contains(" build Scheduled chore"), "{all}");
    }

    /// The order is the live one: the jobs API's login door rewrites an
    /// alias the actor_aliases table maps to the registered agent's id
    /// BEFORE resolve_me runs, so `for.ids` leads with the REGISTERED id
    /// and the alias the CLI asserted follows it. Measured 2026-12-03 as
    /// `claude@algedonic.dev`: ids ["agent-claude","claude@algedonic.dev"]
    /// on both reads. Binding the caller to `ids[0]` printed NEEDS YOU,
    /// MY WORK and SHARED ROLE WORK "unread" for that session (review
    /// accec8a8 on car 03df1d61); the caller is bound as a MEMBER of the
    /// attested set, which still refuses another viewer's answer.
    #[tokio::test]
    async fn orient_uses_the_strict_personal_scope() {
        let paths = std::sync::Mutex::new(Vec::new());
        let read = read_personal_assignments(
            |path| {
                paths.lock().unwrap().push(path);
                async {
                    Ok(Some(json!({
                    "for": {"ids": ["registered", "actor-alias"], "roles": [], "held": "own"},
                        "data": [], "total": 0, "truncated": false, "offset": 0, "limit": 1000,
                        "has_more": false, "snapshot": "a".repeat(64),
                    })))
                }
            },
            "actor-alias",
        )
        .await;
        assert!(read.is_ok(), "{read:?}");
        assert_eq!(
            *paths.lock().unwrap(),
            ["/api/jobs/assignments?for=me&held=own&limit=1000&offset=0"]
        );

        // The role-inclusive read the SHARED ROLE WORK section prints is
        // bound the same way, and a viewer outside the set is refused.
        let role_page = json!({
            "for": {"ids": ["registered", "actor-alias"], "roles": ["platform-admin"]},
            "data": [], "total": 0, "truncated": false, "offset": 0, "limit": 1000,
            "has_more": false, "snapshot": "a".repeat(64),
        });
        let role = crate::top_board::read_display_queue(
            |_| std::future::ready(Ok(Some(role_page.clone()))),
            "actor-alias",
            false,
        )
        .await;
        assert!(role.is_ok(), "{role:?}");
        let other = crate::top_board::read_display_queue(
            |_| std::future::ready(Ok(Some(role_page.clone()))),
            "agent-different",
            false,
        )
        .await;
        assert!(other.is_err(), "{other:?}");
    }

    /// A release reserved for the person is in NEEDS YOU and MY WORK,
    /// though the review step is its reviewer's (backlog ee9a627a); a
    /// peer's review without the act, or with another's, still fails the
    /// strict personal read.
    #[tokio::test]
    async fn a_reserved_release_is_in_needs_you_and_my_work_of_its_releaser() {
        let on = "your release: RELEASE stands at a0a97f0c. Held: one restart";
        let mut row = asg(
            "7e0a5c09-7265-4452-bd62-45a07c97a7f4",
            "ship-a-change",
            "review",
            "Restart production Postgres",
            "2026-12-15",
            "s-review",
        );
        row["step"]["job_id"] = row["job_id"].clone();
        row["step"]["assignee_id"] = json!("agent-claude-b");
        row["step"]["status"] = json!("active");
        row["step"]["metadata"] = json!({"authority_role": "platform-admin"});
        row[boss_jobs::owned_wait_queue::ROW_KEY] = json!({
            "owner": "emp-david", "on": on, "car": row["job_id"],
            "release": {"waits_on": "release"},
        });
        let page = |row: &Value| {
            json!({
                "for": {"ids": ["emp-david"], "roles": [], "held": "own"},
                "data": [row], "total": 1, "truncated": false, "offset": 0, "limit": 1000,
                "has_more": false, "snapshot": "a".repeat(64),
            })
        };
        let read = |body: Value| async move {
            read_personal_assignments(|_| std::future::ready(Ok(Some(body.clone()))), "emp-david")
                .await
        };
        let mut plain = row.clone();
        plain[boss_jobs::owned_wait_queue::ROW_KEY] = Value::Null;
        let mut others = row.clone();
        others[boss_jobs::owned_wait_queue::ROW_KEY]["owner"] = json!("emp-other");
        for refused in [plain, others] {
            assert!(read(page(&refused)).await.is_err(), "{refused}");
        }

        let personal = read(page(&row)).await;
        let needs = crate::top_board::needs_you_lines(&personal, &Default::default()).join("\n");
        let body = personal.expect("the releaser's read is valid");
        let work = my_work_lines(
            body["data"].as_array().unwrap(),
            &Default::default(),
            chrono::DateTime::parse_from_rfc3339("2026-12-16T00:00:00Z")
                .unwrap()
                .to_utc(),
        )
        .join("\n");
        for output in [&needs, &work] {
            assert!(
                output.contains("7e0a5c09") && output.contains(on),
                "{output}"
            );
        }
        assert!(needs.contains("1 ready/active step(s)"), "{needs}");
    }

    #[tokio::test]
    async fn orient_assignment_views_keep_their_own_counts() {
        fn row(id: &str, name: &str, holder: Option<&str>, status: &str) -> Value {
            let mut row = asg(id, "backlog-item", "build", name, "2026-11-10", id);
            row["step"]["job_id"] = json!(id);
            row["step"]["assignee_id"] = json!(holder);
            row["step"]["status"] = json!(status);
            row["step"]["metadata"] = json!({"authority_role": "platform-admin"});
            row
        }

        fn page(rows: &[Value], own: bool) -> Value {
            let mut body = json!({
                "for": {"ids": ["agent-current", "actor-alias"], "roles": []},
                "data": rows, "total": rows.len(), "truncated": false, "offset": 0, "limit": 1000,
                "has_more": false, "snapshot": "a".repeat(64),
            });
            if own {
                body["for"]["held"] = json!("own");
            } else {
                body["for"]["roles"] = json!(["platform-admin"]);
            }
            body
        }

        let mine = row("j-1", "Direct work", Some("agent-current"), "ready");
        let alias = row("j-2", "Alias work", Some("actor-alias"), "ready");
        let unassigned = row("j-3", "Available role work", None, "ready");
        let mut peer = row("j-4", "Peer work", Some("agent-peer"), "active");
        peer["run"] = json!({"state": "no-run"});
        peer["priority"] = json!("urgent");
        let own_page = page(&[mine.clone(), alias.clone()], true);
        let personal = read_personal_assignments(
            |_| std::future::ready(Ok(Some(own_page.clone()))),
            "agent-current",
        )
        .await;
        let needs = crate::top_board::needs_you_lines(&personal, &Default::default()).join("\n");
        let body = personal.expect("the own read is valid");
        let ids = crate::top_board::for_ids(&body);
        let work = super::my_work_section(
            Some(&ids),
            body["data"].as_array().unwrap(),
            &Default::default(),
            &[],
            chrono::DateTime::parse_from_rfc3339("2026-11-11T00:00:00Z")
                .unwrap()
                .to_utc(),
        )
        .join("\n");
        for output in [needs, work] {
            assert!(output.contains("2 ready/active step(s)"), "{output}");
            assert!(
                output.contains("Direct work") && output.contains("Alias work"),
                "{output}"
            );
            assert!(
                !output.contains("STALLED") && !output.contains("Peer work"),
                "{output}"
            );
            assert!(!output.contains("outranking regular order"), "{output}");
        }

        let role_page = page(&[mine, alias, unassigned, peer], false);
        let role = crate::top_board::read_display_queue(
            |_| std::future::ready(Ok(Some(role_page.clone()))),
            "agent-current",
            false,
        )
        .await;
        let shared = shared_role_lines(&role, false).join("\n");
        assert!(
            shared.contains("1 unassigned role step(s), 1 active step(s) held by peers"),
            "{shared}"
        );
        assert!(
            shared.contains("Available role work") && shared.contains("active with agent-peer"),
            "{shared}"
        );
        assert!(
            !shared.contains("Direct work") && !shared.contains("Alias work"),
            "{shared}"
        );

        let failed = crate::top_board::read_display_queue(
            |_| std::future::ready(Err(anyhow::anyhow!("HTTP 503"))),
            "agent-current",
            false,
        )
        .await;
        assert!(shared_role_lines(&failed, false)[0].contains("SHARED ROLE WORK — unread"));
        for bad in [
            ("agent-different", own_page.clone()),
            ("agent-current", role_page),
            ("agent-current", {
                let mut unread = own_page.clone();
                unread["snapshot"] = Value::Null;
                unread
            }),
            ("agent-current", {
                let mut cut = own_page.clone();
                cut["total"] = json!(3);
                cut["has_more"] = json!(true);
                cut["truncated"] = json!(true);
                cut
            }),
        ] {
            let read =
                read_personal_assignments(|_| std::future::ready(Ok(Some(bad.1.clone()))), bad.0)
                    .await;
            assert!(read.is_err(), "{read:?}");
            assert!(
                crate::top_board::needs_you_lines(&read, &Default::default())[0]
                    .starts_with("  NEEDS YOU — unread:")
            );
        }
    }

    #[test]
    fn my_work_explains_observation_without_refusing_work_taking() {
        let mut row = serde_json::json!({
            "job_id":"85940e9c-6736-452c-adc1-22e4ba641260",
            "job_title":"Recovered alarm", "workflow":"backlog-item",
            "priority":"scheduled", "opened_on":"2026-11-19",
            "step":{"id":"step", "spec_slug":"triage", "status":"ready"},
            "recovery_window":{"state":"waiting", "until":"2099-01-08T00:00:00Z"}
        });
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let carried = crate::top_board::Carried::default();
        let far = boss_jobs::recovery_hold::observation(&serde_json::json!({
            "recovered_at":"9999-12-31T00:00:00Z", "held_days":7,
        }))
        .unwrap()
        .reading(Some(now));
        println!("canonical extended-year wire: {far}");
        assert_eq!(far["state"], "waiting");
        let lines = my_work_lines(&[row.clone()], &carried, now).join("\n");
        assert!(
            lines.contains("Recovery observation until 2099-01-08T00:00:00Z"),
            "{lines}"
        );
        assert!(lines.contains("work-taking may end it"), "{lines}");
        row.as_object_mut().unwrap().remove("recovery_window");
        let lines = my_work_lines(&[row.clone()], &carried, now).join("\n");
        assert!(
            lines.contains("Recovery observation unavailable from this server"),
            "{lines}"
        );
        row["recovery_window"] = serde_json::Value::Null;
        assert!(
            !my_work_lines(&[row.clone()], &carried, now)
                .join("\n")
                .contains("Recovery observation")
        );
        row["recovery_window"] = serde_json::json!({"state":"unknown", "reason":"unread clock"});
        let lines = my_work_lines(&[row.clone()], &carried, now).join("\n");
        assert!(lines.contains("Recovery observation unknown"), "{lines}");
        row["recovery_window"] = far.clone();
        assert!(
            my_work_lines(&[row.clone()], &carried, now)
                .join("\n")
                .contains(far["until"].as_str().unwrap())
        );
        row["recovery_window"] = serde_json::json!({"state":"waiting", "until":"not-an-instant"});
        assert!(
            my_work_lines(&[row], &carried, now)
                .join("\n")
                .contains("Recovery observation unknown")
        );
    }

    /// A ready step that could not get its resources says so on its MY
    /// WORK line, and a claimed one does not (design 44e1e770 C3).
    #[test]
    fn my_work_names_what_a_ready_step_is_held_for() {
        let mut row = asg(
            "1aefb9c0-0000-4000-8000-000000000000",
            "ship-a-change",
            "landed-review",
            "A car",
            "2026-11-30",
            "s",
        );
        row["step"]["metadata"] = json!({"held_for_resources": {"pool": "host:w-1",
            "needs": "2.5", "asked_of": "engineering", "since": "2026-12-01T01:00:00Z"}});
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T02:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let said = |row: &Value| {
            my_work_lines(std::slice::from_ref(row), &Default::default(), now).join("\n")
        };
        assert!(
            said(&row).contains(
                "— held for resources: host:w-1, needs 2.5, asked of engineering, since \
                 2026-12-01T01:00:00Z"
            ),
            "{}",
            said(&row)
        );
        row["step"]["status"] = json!("active");
        assert!(!said(&row).contains("held for resources"), "{}", said(&row));
    }

    /// URGENT LEADS AGE. On 2026-10-18 the second session drained a
    /// standard queue while the five oldest urgent items sat, because
    /// this list read age and kind but never priority — the order
    /// `dispatch --next` and NEEDS YOU already keep. An urgent row opened
    /// later leads a standard row opened earlier, inside its kind and
    /// across kinds, and says it is urgent.
    #[test]
    fn my_work_leads_with_urgent_before_older_standard_work() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-18T04:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let with_priority = |mut row: Value, p: &str| {
            row["priority"] = json!(p);
            row
        };
        let rows = vec![
            asg(
                "aaaa0001-0000-4000-8000-000000000000",
                "maintenance-sweep",
                "inspect",
                "An old sweep",
                "2026-09-01",
                "s-sweep",
            ),
            asg(
                "aaaa0002-0000-4000-8000-000000000000",
                "backlog-item",
                "build",
                "An old build",
                "2026-09-02",
                "s-old",
            ),
            with_priority(
                asg(
                    "aaaa0003-0000-4000-8000-000000000000",
                    "backlog-item",
                    "build",
                    "A newer build",
                    "2026-10-15",
                    "s-urgent",
                ),
                "urgent",
            ),
        ];
        let lines = my_work_lines(&rows, &carried_items(&[]), now);
        let all = lines.join("\n");
        let at = |needle: &str| {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("no line with {needle:?}:\n{all}"))
        };
        assert_eq!(
            at("backlog-item —"),
            0,
            "the kind holding urgent work leads:\n{all}"
        );
        assert!(
            at("A newer build") < at("An old build"),
            "urgent leads age inside its kind:\n{all}"
        );
        assert!(
            at("An old build") < at("An old sweep"),
            "groups after the urgent one keep age order:\n{all}"
        );
        // No title carries a rank word (backlog 4ace31d6): the label is
        // asserted where the row format puts it, between slug and title,
        // so a row that lost its label cannot pass on its own title.
        assert!(
            lines[at("A newer build")].contains(" build urgent A newer build "),
            "an urgent row says so, before its title:\n{all}"
        );
        assert!(
            lines[at("An old build")].contains(" build An old build "),
            "a standard row carries no priority word:\n{all}"
        );
    }

    #[test]
    fn my_work_groups_by_kind_oldest_first_with_one_hint_per_group() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-18T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let rows = vec![
            asg(
                "2604d814-0000-4000-8000-000000000000",
                "backlog-item",
                "build",
                "DECISION: 37 orphan forge branches are provably landed (forge PR ancestry); 13 have no merged PR",
                "2026-09-16",
                "s-build",
            ),
            asg(
                "9e627310-0000-4000-8000-000000000000",
                "backlog-item",
                "triage",
                "CADENCE SILENT: maintenance-conservation-invariants",
                "2026-09-11",
                "s-triage",
            ),
            asg(
                "f827bd78-0000-4000-8000-000000000000",
                "maintenance-sweep",
                "inspect",
                "Disk headroom sweep",
                "2026-09-17",
                "s-inspect",
            ),
            asg(
                "3c1f843f-0000-4000-8000-000000000000",
                "ship-a-change",
                "proven",
                "The Stripe sensor adapter",
                "2026-09-18",
                "s-proven",
            ),
            // The same step answered under a second identity: one line.
            asg(
                "f827bd78-0000-4000-8000-000000000000",
                "maintenance-sweep",
                "inspect",
                "Disk headroom sweep",
                "2026-09-17",
                "s-inspect",
            ),
        ];
        let lines = my_work_lines(&rows, &carried_items(&[]), now);
        let all = lines.join("\n");
        assert_eq!(
            lines.len(),
            3 + 4 + 3,
            "3 headers + 4 rows + 3 hints:\n{all}"
        );
        // Groups oldest-first, rows oldest-first inside each.
        let header_at = |kind: &str| {
            lines
                .iter()
                .position(|l| l.starts_with(&format!("    {kind} — ")))
                .unwrap()
        };
        assert!(header_at("backlog-item") < header_at("maintenance-sweep"));
        assert!(header_at("maintenance-sweep") < header_at("ship-a-change"));
        assert_eq!(lines[0], "    backlog-item — 2");
        assert_eq!(
            lines[1],
            "      9e627310 backlog-item triage CADENCE SILENT: maintenance-conservation-invariants (7d)"
        );
        // The title is cut at 60 characters; the age is whole days.
        assert_eq!(
            lines[2],
            "      2604d814 backlog-item build DECISION: 37 orphan forge branches are provably landed (forg (2d)"
        );
        // One hint line per group, naming what the step IS.
        assert!(lines[3].contains("triage = a decision"), "{}", lines[3]);
        assert!(lines[3].contains("build = "), "{}", lines[3]);
        assert!(all.contains("inspect = a measurement to record"), "{all}");
        assert!(all.contains("run-car-probe"), "{all}");
        // A step with no opened_on (an older server) reads as unknown,
        // never as 0d.
        let mut bare = asg(
            "aaaaaaaa-0000-4000-8000-000000000000",
            "user-feedback",
            "design-review",
            "Feedback on /it/estate",
            "2026-09-18",
            "s-dr",
        );
        bare.as_object_mut().unwrap().remove("opened_on");
        let l = my_work_lines(&[bare], &carried_items(&[]), now).join("\n");
        assert!(l.contains("(age ?)"), "{l}");
        assert!(l.contains("--answers"), "{l}");
    }

    #[test]
    fn my_work_carries_an_answered_bundle_member_without_a_live_run() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-13T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let primary = "11111111-0000-4000-8000-000000000000";
        let member = "22222222-0000-4000-8000-000000000000";
        let unrelated = "33333333-0000-4000-8000-000000000000";
        let only_member = "44444444-0000-4000-8000-000000000000";
        let rows = [primary, member, unrelated, only_member].map(|job| {
            let mut row = asg(job, "backlog-item", "build", "A build", "2026-12-10", job);
            row["step"]["status"] = json!("active");
            row["run"] = json!({"state": "no-run"});
            row
        });
        let cars = [
            json!({
                "id": "bbbbbbbb-0000-4000-8000-000000000000",
                "status": "open",
                "metadata": {
                    "branch": "fix/bundle",
                    "backlog_item": primary,
                    "also_answers": [member],
                },
                "steps": [{"title": "Ready to board", "status": "ready", "sort_order": 1}],
            }),
            json!({
                "id": "cccccccc-0000-4000-8000-000000000000",
                "status": "open",
                "metadata": {"branch": "fix/member-only", "also_answers": [only_member]},
                "steps": [{"title": "Ready to board", "status": "ready", "sort_order": 1}],
            }),
        ];
        let ids = ["agent-codex".to_string()];
        let section = my_work_section(Some(&ids), &rows, &cars, &[], now);
        let report = section.join("\n");
        let row = |id: &str| {
            section
                .iter()
                .find(|line| line.trim_start().starts_with(id))
                .unwrap()
        };
        assert!(
            row("11111111").contains("IN FLIGHT (car fix/bundle"),
            "{report}"
        );
        assert!(
            row("22222222").contains("IN FLIGHT (car fix/bundle"),
            "{report}"
        );
        assert!(
            row("33333333").contains("STALLED: claimed, no open run"),
            "{report}"
        );
        assert!(
            row("44444444").contains("IN FLIGHT (car fix/member-only"),
            "{report}"
        );
        assert!(section[0].contains("1 STALLED:"), "{report}");
        assert!(
            section[0].contains("3 already carried by a car"),
            "{report}"
        );
    }

    /// MY WORK SAYS WHETHER ANYONE IS ON A CLAIM (backlog e2519eca item
    /// 2), in the words OUTRANKS uses — one formatter, over the `run` the
    /// server computed with the board's one predicate. A stalled claim
    /// leads its group and the heading counts it; a claim with a run
    /// names it; an unread run says so. A row whose item a car carries
    /// prints the car, which already names a car HELD at the dock, and
    /// is not counted stalled: the car is who is on it.
    #[test]
    fn my_work_names_a_claims_run_and_leads_each_group_with_the_stalled() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-10T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let claimed = |job: &str, title: &str, opened: &str, run: Value| {
            let mut row = asg(job, "backlog-item", "build", title, opened, job);
            row["step"]["status"] = json!("active");
            row["run"] = run;
            row
        };
        let rows = vec![
            claimed(
                "11111111-0000-4000-8000-000000000000",
                "worked",
                "2026-10-01",
                json!({"state": "building", "run": "086d9793-92d8-402f"}),
            ),
            claimed(
                "22222222-0000-4000-8000-000000000000",
                "gone",
                "2026-10-05",
                json!({"state": "no-run"}),
            ),
            claimed(
                "33333333-0000-4000-8000-000000000000",
                "dark",
                "2026-10-06",
                json!({"state": "unread"}),
            ),
            claimed(
                "44444444-0000-4000-8000-000000000000",
                "parked",
                "2026-09-30",
                json!({"state": "no-run"}),
            ),
        ];
        let cars = vec![json!({
            "id": "2c628718-0000",
            "status": "open",
            "metadata": {
                "backlog_item": "44444444-0000-4000-8000-000000000000",
                "branch": "fix/parked",
            },
            "steps": [{"title": "Ready to board", "status": "ready", "sort_order": 1}],
        })];
        let ids = vec!["agent-claude".to_string()];
        let section = my_work_section(Some(&ids), &rows, &cars, &[], now);
        assert_eq!(
            section[0],
            "  MY WORK — 4 ready/active step(s) for agent-claude — yours to move, grouped by kind, \
             each urgent first, then oldest; 1 STALLED: claimed, nobody on it, first in its rank; \
             1 already carried by a car, last in its kind"
        );
        assert_eq!(
            section[1],
            "    backlog-item — 4 (1 already carried by a car)"
        );
        assert_eq!(
            section[2],
            "      22222222 backlog-item build gone (5d) STALLED: claimed, no open run"
        );
        assert_eq!(
            section[3],
            "      11111111 backlog-item build worked (9d, run 086d9793)"
        );
        assert_eq!(
            section[4],
            "      33333333 backlog-item build dark (4d, run unread)"
        );
        assert!(
            section[5].starts_with(
                "      44444444 backlog-item build parked — IN FLIGHT (car fix/parked"
            ),
            "{section:#?}"
        );
    }

    /// A car's proof waiting on the caller's own act prints the act's
    /// words in place of the probe hint (backlog fb286c15): the server
    /// hands the owner that row with `owned_wait` on it, and "the forge
    /// runs it" is exactly wrong for an act only the owner can do.
    #[test]
    fn my_work_prints_an_owned_wait_as_the_act_it_waits_on() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-26T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut row = asg(
            "4b05fe3e-39e7-45b2-92d2-ea575b1804fa",
            "ship-a-change",
            "proven",
            "boss tenant publish leaves an audit trail",
            "2026-09-24",
            "s-proven",
        );
        row[boss_jobs::owned_wait_queue::ROW_KEY] = json!({
            "owner": "emp-david",
            "on": "a tenant publish run (David runs it)",
            "car": "4b05fe3e-39e7-45b2-92d2-ea575b1804fa",
        });
        let lines = my_work_lines(&[row.clone()], &carried_items(&[]), now);
        let all = lines.join("\n");
        assert_eq!(
            lines[1],
            "      4b05fe3e ship-a-change proven boss tenant publish leaves an audit trail — \
             the act this car waits on is yours: a tenant publish run (David runs it) (2d)"
        );
        assert!(!all.contains("run-car-probe"), "{all}");
        assert!(all.contains("waits on you = "), "{all}");
        let mut component = car(
            "fix/owned-component",
            "open",
            "ready",
            json!({"hold":"review owed"}),
        );
        component["id"] = json!("22222222-component");
        component["metadata"][boss_jobs::car::PARTIAL_ITEM] = row["job_id"].clone();
        let lines = my_work_lines(&[row], &carried_items(&[component]), now);
        assert!(
            lines[1].contains("the act this car waits on is yours"),
            "{lines:#?}"
        );
        assert!(
            lines[1].contains("PARTIAL components (1)") && lines[1].contains("fix/owned-component"),
            "{lines:#?}"
        );
    }

    /// The whole section, as printed: the count and who it read for;
    /// "nothing" when empty; a loud refusal when nobody is named —
    /// a MY WORK read under `operator:unidentified` would answer 0
    /// and read as an empty queue (CLAUDE.md §Doors: a wrong target
    /// answers instead of erroring).
    #[test]
    fn my_work_section_counts_says_nothing_and_refuses_the_unnamed() {
        let now = chrono::Utc::now();
        let ids = vec![
            "claude@algedonic.dev".to_string(),
            "agent-claude".to_string(),
        ];
        let one = vec![asg(
            "f827bd78-0000-4000-8000-000000000000",
            "maintenance-sweep",
            "inspect",
            "Disk headroom sweep",
            "2026-09-17",
            "s",
        )];
        let full = my_work_section(Some(&ids), &one, &[], &[], now).join("\n");
        assert!(
            full.starts_with(
                "  MY WORK — 1 ready/active step(s) for claude@algedonic.dev (+ agent-claude)"
            ),
            "{full}"
        );
        let empty = my_work_section(Some(&ids), &[], &[], &[], now).join("\n");
        assert!(empty.contains("MY WORK — nothing"), "{empty}");
        assert!(empty.contains("claude@algedonic.dev"), "{empty}");
        let refused = my_work_section(None, &[], &[], &[], now).join("\n");
        assert!(refused.contains("MY WORK — REFUSED"), "{refused}");
        assert!(refused.contains("BOSS_ACTOR"), "{refused}");
        assert!(
            refused.contains(&crate::identity::actor_file_display()),
            "{refused}"
        );
    }

    /// An item a car already carries is not unstarted work, and MY WORK
    /// must not draw it as its filing age (bc416f60). Measured
    /// 2026-09-22: of the twelve oldest steps on the agent, six were
    /// build steps whose cars had merged days earlier and stood in the
    /// shed, their probes honestly answering "not yet" — and they read
    /// as 3-to-5-day-old unstarted builds, first in an oldest-first
    /// queue. The car already says so; the queue now reads it: landed
    /// (with what the proof waits on) or in flight (with where), listed
    /// after the group's unstarted rows, counted in the heading.
    #[test]
    fn an_item_a_car_already_carries_reads_as_carried_not_as_its_age() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-22T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let landed_item = "ea67ad87-0000-4000-8000-000000000000";
        let flight_item = "75198b15-0000-4000-8000-000000000000";
        let fresh_item = "a12736b1-0000-4000-8000-000000000000";
        let rows = vec![
            asg(
                landed_item,
                "backlog-item",
                "build",
                "Old and landed",
                "2026-09-17",
                "s1",
            ),
            asg(
                flight_item,
                "backlog-item",
                "build",
                "Old and parked",
                "2026-09-18",
                "s2",
            ),
            asg(
                fresh_item,
                "backlog-item",
                "build",
                "Newer, untouched",
                "2026-09-20",
                "s3",
            ),
        ];
        let mut shed = landed(
            "fix/landed",
            json!({ "proof_probe": "bash x.sh", "proof_attempt": { "exit": 75, "not_yet": true, "why": "not yet: no real prune since convergence" } }),
        );
        shed["metadata"]["backlog_item"] = json!(landed_item);
        let mut parked = car("fix/parked", "open", "ready", json!({}));
        parked["metadata"]["backlog_item"] = json!(flight_item);
        // A closed car carries nothing: its item's step is the chain's.
        let mut gone = landed("fix/gone", json!({}));
        gone["status"] = json!("closed");
        gone["metadata"]["backlog_item"] = json!(fresh_item);
        let cars = vec![shed, parked, gone];

        let carried = carried_items(&cars);
        assert_eq!(carried.whole.len(), 2, "{carried:?}");
        let lines = my_work_lines(&rows, &carried, now);
        let all = lines.join("\n");
        assert_eq!(
            lines[0],
            "    backlog-item — 3 (2 already carried by a car)"
        );
        // The untouched item leads, with its age; the carried follow.
        assert_eq!(
            lines[1],
            "      a12736b1 backlog-item build Newer, untouched (2d)"
        );
        assert_eq!(
            lines[2],
            "      ea67ad87 backlog-item build Old and landed — LANDED (car fix/landed), \
             awaiting proof: probe says NOT YET — not yet: no real prune since convergence"
        );
        assert_eq!(
            lines[3],
            "      75198b15 backlog-item build Old and parked — IN FLIGHT (car fix/parked at Open for review)"
        );
        // A carried row carries no age: its filing date is not its state.
        assert!(!lines[2].contains("(5d)"), "{}", lines[2]);
        assert!(all.contains("carried = "), "{all}");

        // The section says how many of its count are carried.
        let ids = vec!["claude@algedonic.dev".to_string()];
        let section = my_work_section(Some(&ids), &rows, &cars, &[], now).join("\n");
        assert!(
            section.starts_with(
                "  MY WORK — 3 ready/active step(s) for claude@algedonic.dev — \
                 yours to move, grouped by kind, each urgent first, then oldest; \
                 2 already carried by a car, last in its kind"
            ),
            "{section}"
        );
        // A group with nothing carried reads exactly as before.
        let plain = my_work_lines(&rows[2..], &carried_items(&[]), now);
        assert_eq!(plain[0], "    backlog-item — 1");
        assert!(!plain.join("\n").contains("carried"), "{plain:?}");
    }

    /// An open overdue alarm as the dispatcher's `jobs.agent_step_overdue`
    /// files it — built from the handler's own key constants, so a
    /// renamed key breaks this before it prints `?` at an operator.
    fn overdue_alarm(id: &str, packet: &str, assignee: &str, waited: f64) -> Value {
        use boss_dispatcher_handlers::handlers::jobs_agent_step_overdue as od;
        json!({
            "id": id, "kind": "backlog-item", "status": "open",
            "metadata": {
                od::STEP_KEY: format!("{packet}-post"),
                od::PACKET_KEY: packet,
                od::WORKFLOW_KEY: "receive-a-payout",
                od::SLUG_KEY: "post",
                od::ASSIGNEE_KEY: assignee,
                od::TITLE_KEY: "Stripe reported a payout",
                od::WAITED_KEY: waited,
                od::BOUND_KEY: 4,
            },
        })
    }

    /// MY WORK LEADS with real work an agent has held past its declared
    /// bound (078ddcb0): measured 2026-09-23, a receive-a-payout `post`
    /// waited 63.6h on the agent while this section listed it flat among
    /// ~180 ready steps, oldest first — behind days-old backlog builds.
    /// The alarm is the definition of late; the section reads it, names
    /// the caller's alarms above every group, and leaves another actor's
    /// alone.
    #[test]
    fn my_work_leads_with_the_callers_overdue_real_work() {
        let now = chrono::Utc::now();
        let ids = vec![
            "claude@algedonic.dev".to_string(),
            "agent-claude".to_string(),
        ];
        let rows = vec![
            asg(
                "75198b15-0000-4000-8000-000000000000",
                "backlog-item",
                "build",
                "Old backlog build",
                "2026-09-01",
                "s-old",
            ),
            asg(
                "931c3bfe-e483-4d89-a89c-f2062d4dff16",
                "receive-a-payout",
                "post",
                "Stripe reported a payout",
                "2026-09-21",
                "931c3bfe-e483-4d89-a89c-f2062d4dff16-post",
            ),
        ];
        let alarms = vec![
            overdue_alarm(
                "a1a1a1a1-0000",
                "931c3bfe-e483-4d89-a89c-f2062d4dff16",
                "agent-claude",
                63.6,
            ),
            overdue_alarm("b2b2b2b2-0000", "someone-else", "emp-other", 9.0),
        ];
        let section = my_work_section(Some(&ids), &rows, &[], &alarms, now);
        assert!(
            section[0].starts_with("  MY WORK — 2 ready/active"),
            "{section:?}"
        );
        assert_eq!(
            section[1],
            "    OVERDUE — 1 real-work step(s) held past the wait its workflow declares — \
             move these FIRST:"
        );
        assert_eq!(
            section[2],
            "      931c3bfe receive-a-payout post Stripe reported a payout — waited 63.6h \
             on agent-claude, bound 4h (alarm a1a1a1a1)"
        );
        assert_eq!(section[3], "    backlog-item — 1", "{section:?}");
        let all = section.join("\n");
        assert!(
            !all.contains("someone-else"),
            "another actor's alarm: {all}"
        );

        // No alarm for the caller: the section reads exactly as before.
        let quiet = my_work_section(Some(&ids), &rows, &[], &alarms[1..], now);
        assert_eq!(quiet[1], "    backlog-item — 1", "{quiet:?}");
        // A closed alarm is not late work.
        let mut closed = alarms[0].clone();
        closed["status"] = json!("closed");
        assert!(overdue_lines(&[closed], &ids).is_empty());
    }

    /// `boss orient` reads the map from the server rather than deriving
    /// the numbers itself (design 0524fc95): the fixture is built with
    /// the SERVER's own types, so a renamed field on `boss_jobs::regions`
    /// breaks this before it can print `?` at an operator.
    #[test]
    fn the_regions_header_prints_the_servers_cards() {
        use boss_jobs::region_states::Decided;
        use boss_jobs::regions::{
            BoundKind, Machine, MachineState, Measure, Region, RegionState, Regions, Trend,
        };
        let trend = |metric: &str, unit: &str, cur: Option<f64>, prev: Option<f64>| Trend {
            metric: metric.into(),
            unit: unit.into(),
            current: cur,
            previous: prev,
            samples: usize::from(cur.is_some()),
            previous_samples: usize::from(prev.is_some()),
        };
        let region =
            |name: &str, count: Option<usize>, bound: Option<usize>, state, why: &str, trend| {
                Region {
                    name: name.into(),
                    count,
                    waiting: None,
                    waits: Vec::new(),
                    judged: None,
                    alarms: None,
                    bound,
                    bound_kind: bound.map(|_| BoundKind::Capacity),
                    unit: "things".into(),
                    state,
                    why: why.into(),
                    band: None,
                    trend,
                    kpi: Vec::new(),
                    // orient prints a region as a LINE — its count, its
                    // bound and its why. The machinery (car 5) is a
                    // drawing, so this reader takes none of it.
                    machines: Vec::new(),
                    places: Vec::new(),
                    undeclared: None,
                    plan: None,
                }
            };
        let map = Regions {
            window_hours: 24,
            regions: vec![
                region(
                    "dock",
                    Some(2),
                    Some(4),
                    RegionState::Clear,
                    "2 cars parked",
                    trend("dock wait", "hours", Some(1.5), Some(2.0)),
                ),
                region(
                    "gates",
                    Some(3),
                    Some(3),
                    RegionState::Attention,
                    "3 of 3 bays in use — at the bound",
                    trend("gate duration", "minutes", Some(14.0), None),
                ),
                region(
                    "track",
                    Some(1),
                    Some(1),
                    RegionState::Troubled,
                    "blocked: train #470",
                    trend("time at CI", "minutes", None, None),
                ),
                region(
                    "shed",
                    Some(0),
                    None,
                    RegionState::Clear,
                    "every landed car is proven",
                    trend("proven", "per day", Some(17.0), Some(12.0)),
                ),
                region(
                    "arrivals",
                    Some(17),
                    None,
                    RegionState::Clear,
                    "17 arrivals in 24h",
                    trend("arrivals", "per day", Some(17.0), Some(12.0)),
                ),
                region(
                    "garage",
                    Some(0),
                    None,
                    RegionState::Clear,
                    "nothing held, stranded or red",
                    trend("reds", "per day", Some(0.0), Some(1.0)),
                ),
                region(
                    "receiving",
                    None,
                    None,
                    RegionState::Troubled,
                    "the workflow registry that names the inbound kinds could not be read",
                    trend("inbound", "per day", None, None),
                ),
                region(
                    "marshalling",
                    Some(4),
                    None,
                    RegionState::Clear,
                    "4 packets standing at 2 stations",
                    trend("served", "per day", Some(6.0), Some(6.0)),
                ),
            ],
            // Reading the stuck block is car 3's (backlog 4142d821); these
            // lines print the regions alone — the thirds and the machine
            // cell print through `third_lines` (design 00774ca8).
            stuck: Vec::new(),
            thirds: Vec::new(),
            machines: None,
            // OUTRANKS and NEXT UP print through `top_board` (design
            // ea906603); these lines print the regions alone.
            outranks: None,
            next_up: None,
            // THE PLANT (design 62de32ae, decision 11): machinery that
            // serves every region, printed on a line of its own after
            // them — a failed one names its failure, since no region's
            // state carries it.
            plant: vec![
                Machine {
                    id: "runner:host:forge".into(),
                    name: "forge runner".into(),
                    state: MachineState::Failed,
                    why: "the last converge request was refused".into(),
                },
                Machine {
                    id: "runner:host:boss-gcp".into(),
                    name: "boss-gcp runner".into(),
                    state: MachineState::Idle,
                    why: "last df answered exit 0".into(),
                },
            ],
        };
        // The dock's bound is a threshold, the gates' state was decided
        // by a declared band that has held 42 minutes, and both carry
        // their KPI in its units (design 62de32ae).
        let mut map = map;
        map.regions[0].bound_kind = Some(BoundKind::Threshold);
        map.regions[0].unit = "cars parked".into();
        map.regions[1].unit = "bays in use".into();
        map.regions[1].band = Some(Decided {
            id: "gates-at-bound".into(),
            reads: "every bay in use for 30m".into(),
            hold_minutes: 30,
            since: Some("2026-09-24T11:18:00+00:00".into()),
            held_minutes: Some(42),
            held: Some("42m".into()),
        });
        map.regions[1].kpi = vec![Measure {
            name: "bays in use".into(),
            value: Some(3.0),
            unit: "bays".into(),
            text: "3 of 3 bays in use".into(),
        }];
        let lines = region_lines(&serde_json::to_value(&map).unwrap());
        assert_eq!(
            lines.len(),
            10,
            "a heading, a card per region and the plant:\n{}",
            lines.join("\n")
        );
        assert_eq!(
            lines[9],
            "    plant        2 machines serving every region: forge runner FAILED \
             (the last converge request was refused) · boss-gcp runner idle",
        );
        // ALARMS APART (backlog 40cbb7ec): a region that carries the
        // figure prints it beside its count, zero included; the rest, and
        // an older server's, print nothing.
        assert!(!lines.iter().any(|l| l.contains("alarms")));
        let mut counted = map.clone();
        counted.regions[6].count = Some(413);
        counted.regions[6].unit = "packets standing".into();
        for (n, said) in [
            (46, "413 packets standing + 46 alarms "),
            (0, " + 0 alarms "),
        ] {
            counted.regions[6].alarms = Some(n);
            let lines = region_lines(&serde_json::to_value(&counted).unwrap());
            assert!(lines[7].contains(said), "{}", lines[7]);
        }
        // An older server sends no plant, and no line is invented for it.
        let mut older = serde_json::to_value(&map).unwrap();
        older.as_object_mut().unwrap().remove("plant");
        assert_eq!(region_lines(&older).len(), 9);
        assert!(lines[0].contains("last 24h"), "{}", lines[0]);
        assert!(
            lines[1].starts_with("    dock ")
                && lines[1].contains(" 2 cars parked · threshold 4 ")
                && lines[1].contains("clear")
                && lines[1].contains("dock wait 1.5h (was 2.0h)"),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].contains(" 3 of 3 bays in use ")
                && lines[2].contains("ATTENTION for 42m")
                && lines[2].contains("3 of 3 bays in use · gate duration 14m (was —)")
                && lines[2].contains("— [every bay in use for 30m] 3 of 3 bays"),
            "the state, how long it held, the KPI and the band that decided it: {}",
            lines[2]
        );
        assert!(
            !lines.iter().any(|l| l.contains("BUSY")),
            "busy is gone from the vocabulary:\n{}",
            lines.join("\n")
        );
        assert!(
            lines[3].contains("TROUBLED")
                && lines[3].contains("blocked: train #470")
                && lines[3].contains("time at CI — (was —)"),
            "{}",
            lines[3]
        );
        assert!(
            lines[5].contains("arrivals 17.0/day (was 12.0/day)"),
            "{}",
            lines[5]
        );
        assert!(
            lines[7].contains("    receiving        ?") && lines[7].contains("TROUBLED"),
            "{}",
            lines[7]
        );
    }

    /// THE HUD'S BLOCK, PRINTED (design 00774ca8, decision 9): one line
    /// per third in the payload's order, the net with its two rates and
    /// unit, stuck beside waiting — a floor as `≥ n ?`, an unread edge as
    /// `?` with its reason, never 0 — then the machine cell naming every
    /// failed and unjudged machine. An older server says so.
    #[test]
    fn the_thirds_header_prints_the_huds_rows_and_machine_cell() {
        let map = serde_json::json!({
            "window_hours": 24,
            "regions": [],
            "thirds": [
                {
                    "third": "queue-management", "regions": ["receiving", "marshalling"],
                    "balance": { "unit": "inbound packets", "in": 40.0, "out": 28.0, "net": 12.0,
                                 "in_count": 40, "out_count": 28, "in_means": "", "out_means": "" },
                    "stuck": { "third": "queue-management", "stuck": 3, "waiting": 0,
                               "unknown": ["station q: blind"], "oldest_hours": 170, "regions": [] }
                },
                {
                    "third": "actors-building", "regions": ["shop-floor", "gates", "garage"],
                    "balance": { "unit": "runs", "in": null, "out": null, "net": null,
                                 "in_count": null, "out_count": null, "in_means": "", "out_means": "",
                                 "why": "the agent-run packets could not be read" },
                    "stuck": { "third": "actors-building", "stuck": 0, "waiting": 0,
                               "unknown": [], "oldest_hours": null, "regions": [] }
                }
            ],
            "machines": { "running": 12, "idle": 11, "failed": 0, "unknown": 1, "total": 24,
                          "failed_or_unknown": [
                              { "region": "marshalling", "id": "station:x", "name": "x",
                                "state": "unknown", "why": "the flow cube is blind" } ] }
        });
        let lines = third_lines(&map);
        assert!(lines[0].contains("last 24h"), "{}", lines[0]);
        assert!(
            lines[1].contains("queue-management")
                && lines[1].contains("+12.0/day (40.0 in · 28.0 out inbound packets)")
                && lines[1].contains("stuck ≥3 ?")
                && lines[1].contains("waiting 0"),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].contains("?/day (? in · ? out runs)")
                && lines[2].contains("stuck 0 ")
                && lines[2].contains("— the agent-run packets could not be read"),
            "an unread edge is ?, never 0: {}",
            lines[2]
        );
        assert_eq!(
            lines[3],
            "  MACHINES — 0 failed · 1 unjudged of 24 (12 running, 11 idle)"
        );
        assert!(
            lines[4].contains("UNKNOWN") && lines[4].contains("marshalling"),
            "{}",
            lines[4]
        );
        let older = third_lines(&serde_json::json!({ "window_hours": 24, "regions": [] }));
        assert_eq!(older.len(), 1);
        assert!(older[0].contains("unavailable"), "{}", older[0]);
    }

    /// Backlog 4db21aaf: a station whose membership projection went
    /// stale is counted STALE in the header and printed STALE with the
    /// generation it stopped at, never folded into the unjudged.
    #[test]
    fn the_machine_cell_counts_and_prints_a_stale_station_as_stale() {
        let map = serde_json::json!({
            "window_hours": 24,
            "regions": [],
            "thirds": [
                {
                    "third": "queue-management", "regions": ["marshalling"],
                    "balance": { "unit": "inbound packets", "in": 1.0, "out": 1.0, "net": 0.0,
                                 "in_count": 1, "out_count": 1, "in_means": "", "out_means": "" },
                    "stuck": { "third": "queue-management", "stuck": 0, "waiting": 0,
                               "unknown": [], "oldest_hours": null, "regions": [] }
                }
            ],
            "machines": { "running": 5, "idle": 6, "failed": 0, "unknown": 0, "stale": 1,
                          "total": 12,
                          "failed_or_unknown": [
                              { "region": "marshalling", "id": "station:gates", "name": "gates",
                                "state": "stale",
                                "why": "1 standing — stale since 2026-10-30T16:58:57Z: membership projection is stale" } ] }
        });
        let lines = third_lines(&map);
        assert_eq!(
            lines[2],
            "  MACHINES — 0 failed · 0 unjudged · 1 stale of 12 (5 running, 6 idle)"
        );
        assert!(
            lines[3].starts_with("    STALE")
                && lines[3].contains("gates")
                && lines[3].contains("stale since 2026-10-30T16:58:57Z"),
            "{}",
            lines[3]
        );
    }

    /// AN ACTOR-WORKED BORDER MUST NOT READ AS A DEAD RULE.
    ///
    /// `receiving -> marshalling` has `machine_kind: Actors` — a person
    /// or an agent does the crossing, there is no rule to fire — and it
    /// printed "(no firing recorded)", the phrase this surface uses for
    /// a machine that should have fired and did not. On the most
    /// backed-up border in the yard (217 standing, the oldest four days
    /// past the triage band) that is the pairing most likely to send a
    /// reader hunting for a broken automation that does not exist
    /// (beec1130).
    ///
    /// §Diagnosis says a troubled packet must look troubled. The
    /// inverse is load-bearing too: a healthy mechanism that looks
    /// broken spends someone's attention on a non-problem, and teaches
    /// them to discount the phrase on the borders where it is a real
    /// finding.
    #[test]
    fn an_actor_worked_border_says_who_works_it_rather_than_that_nothing_fired() {
        let map = serde_json::json!({
            "window_hours": 24,
            "borders": [
                {
                    "from": "receiving", "to": "marshalling",
                    "rate": { "current": 58.0, "previous": 87.0 },
                    "waiting": 217, "state": "BUSY", "holds": [],
                    "machine": {
                        "name": "the receiving desk", "kind": "actors",
                        "last_fired": null, "silent_for_minutes": null,
                        "expected_every_minutes": null, "silent": null,
                        "why": "no machine moves this hop — an actor does; \
                                the last crossing is the stamp"
                    }
                },
                {
                    "from": "gates", "to": "track",
                    "rate": { "current": 3.0, "previous": 5.0 },
                    "waiting": 0, "state": "clear", "holds": [],
                    "machine": {
                        "name": "train-board-on-dock-depth", "kind": "cadence",
                        "last_fired": null, "silent_for_minutes": null,
                        "expected_every_minutes": 30, "silent": null,
                        "why": "the cadence firing record could not be read"
                    }
                }
            ]
        });
        let lines = border_lines(&map);
        let actors = &lines[1];
        assert!(
            actors.contains("worked by actors"),
            "the actor-worked rail must name who works it:\n{actors}"
        );
        assert!(
            !actors.contains("no firing recorded"),
            "an actor-worked rail must not report a firing it could never have:\n{actors}"
        );
        // THE CONTROL, on the same map: a machine that really does fire
        // and has no record must STILL say so. Without it, a change
        // that dropped the phrase everywhere would pass the two
        // assertions above.
        let cadence = &lines[2];
        assert!(
            cadence.contains("(no firing recorded)"),
            "a cadence rule with no firing record is a finding and must keep saying so:\n{cadence}"
        );
    }

    /// The BORDERS section (design d2154293, car 2): a line per border
    /// with what crosses it, what stands at it and which machine moves
    /// it. Every unknown reads as unknown — the CLI's version of the
    /// rule that a rail whose flow could not be computed must not draw
    /// as a quiet one.
    #[test]
    fn border_lines_print_the_rate_the_queue_and_the_machine() {
        let map = serde_json::json!({
            "window_hours": 24,
            "borders": [
                {
                    "from": "gates", "to": "track",
                    "crossing": "a car boarded a train",
                    "rate": { "metric": "crossings", "unit": "per day",
                              "current": 3.0, "previous": 5.0,
                              "samples": 3, "previous_samples": 5 },
                    "last_crossed": "2026-09-19T11:00:00+00:00",
                    "waiting": 2,
                    "holds": [{ "what": "fix/a", "why": "parked, waiting for the boarding depth" }],
                    "machine": { "name": "train-board-on-dock-depth", "kind": "cadence",
                                 "last_fired": "2026-09-19T09:00:00+00:00",
                                 "silent_for_minutes": 180, "expected_every_minutes": 30,
                                 "silent": true, "why": "its own firing in cadence_firings" },
                    "state": "troubled",
                    "why": "2 packets waiting and train-board-on-dock-depth silent for 180m — it declares every 30m"
                },
                {
                    "from": "receiving", "to": "marshalling",
                    "crossing": "an inbound packet triaged",
                    "rate": { "metric": "crossings", "unit": "per day",
                              "current": null, "previous": null,
                              "samples": 0, "previous_samples": 0 },
                    "last_crossed": null,
                    "waiting": null,
                    "holds": [],
                    // A CADENCE RULE whose firing record could not be
                    // read — which is what this rail is for. It used to
                    // be `kind: actors`, and that made the
                    // "(no firing recorded)" assertion below test the
                    // wrong thing: an actor-worked hop has no rule to
                    // fire, so the phrase was never a finding there
                    // (beec1130). The unknown-record case needs a
                    // machine that really does fire.
                    "machine": { "name": "train-reconcile", "kind": "cadence",
                                 "last_fired": null, "silent_for_minutes": null,
                                 "expected_every_minutes": 10, "silent": null,
                                 "why": "the cadence firing record could not be read" },
                    "state": "troubled",
                    "why": "the workflow registry that names the inbound kinds could not be read"
                }
            ]
        });
        let lines = border_lines(&map);
        assert_eq!(
            lines.len(),
            3,
            "a heading and two rails:\n{}",
            lines.join("\n")
        );
        assert!(lines[0].contains("last 24h"), "{}", lines[0]);
        // OF WHAT WAITS, THE ALARMS (backlog 40cbb7ec): printed where the
        // server counted them, and nothing where it did not.
        assert!(!lines[1].contains("alarms"), "{}", lines[1]);
        let mut counted = map.clone();
        counted["borders"][0]["waiting_alarms"] = serde_json::json!(1);
        let said = border_lines(&counted);
        assert!(
            said[1].contains("2 waiting, 1 of them alarms"),
            "{}",
            said[1]
        );
        assert!(
            lines[1].contains("gates -> track")
                && lines[1].contains("3.0/day (was 5.0/day)")
                && lines[1].contains("2 waiting")
                && lines[1].contains("TROUBLED")
                && lines[1].contains("train-board-on-dock-depth SILENT 180m"),
            "{}",
            lines[1]
        );
        // The unknown rail: no rate, no count, no firing — and not one
        // zero anywhere on the line.
        assert!(
            lines[2].contains("— (was —)")
                && lines[2].contains("? waiting")
                && lines[2].contains("(no firing recorded)")
                && lines[2].contains("could not be read"),
            "{}",
            lines[2]
        );
        assert!(
            !lines[2].contains(" 0 "),
            "an unknown rail must not print a zero: {}",
            lines[2]
        );
    }

    /// MOTION'S FACTS, from the same payload the map draws (design
    /// 31bade8f decision 8, car M1): whether each rail flows, the
    /// record's own instant it has been held since, and on whom what
    /// stands at it waits. The single-server-read protection of 62de32ae
    /// — orient prints what the map draws, not a second derivation.
    /// Unknown prints as unknown; a payload from an older server, which
    /// carries none of the three, prints no claim about them at all.
    #[test]
    fn border_lines_print_whether_a_rail_flows_and_on_whom_its_queue_waits() {
        let rail = |from: &str, extra: Value| {
            let mut b = serde_json::json!({
                "from": from, "to": "x",
                "rate": { "current": 24.0, "previous": 20.0 },
                "waiting": 3, "state": "clear", "why": "3 packets waiting to cross",
                "machine": { "name": "the gate runner", "kind": "gate-runner",
                             "silent_for_minutes": 0, "silent": null },
            });
            for (k, v) in extra.as_object().unwrap() {
                b[k] = v.clone();
            }
            b
        };
        let map = serde_json::json!({
            "window_hours": 24,
            "borders": [
                rail("still", serde_json::json!({
                    "flowing": false,
                    "held_since": "2026-09-19T05:23:00+00:00",
                    "flowing_why": "quiet 6h > silence past 4× the rail's own mean gap",
                    "holds_by_class": { "machine": 1, "person": 1, "unknown": 0, "stuck": 1 },
                })),
                rail("moving", serde_json::json!({
                    "flowing": true, "held_since": null,
                    "flowing_why": "last crossed 5m ago",
                    "holds_by_class": { "machine": 3, "person": 0, "unknown": 0, "stuck": 0 },
                })),
                rail("blind", serde_json::json!({
                    "waiting": null,
                    "flowing": null, "held_since": null,
                    "flowing_why": "its crossings could not be read",
                    "holds_by_class": null,
                })),
                rail("older", serde_json::json!({})),
            ]
        });
        let lines = border_lines(&map);
        assert_eq!(lines.len(), 5, "{}", lines.join("\n"));
        let (still, moving, blind, older) = (&lines[1], &lines[2], &lines[3], &lines[4]);
        assert!(
            still.contains("STILL since 2026-09-19T05:23:00+00:00")
                && still.contains("quiet 6h > silence past 4×")
                && still.contains("3 waiting [machine 1 · person 1 · unknown 0 · stuck 1]"),
            "{still}"
        );
        assert!(
            moving.contains("flowing")
                && !moving.contains("STILL")
                && moving.contains("[machine 3 · person 0 · unknown 0 · stuck 0]"),
            "{moving}"
        );
        // Cannot tell is said as such — never flowing, never a zero.
        assert!(
            blind.contains("flow ?") && blind.contains("? waiting") && !blind.contains("[machine"),
            "{blind}"
        );
        // An older server's payload makes no claim either way.
        assert!(
            !older.contains("flow") && !older.contains("STILL") && !older.contains("[machine"),
            "{older}"
        );
    }

    // ---- THE LANDED-REVIEW DEBT (backlog c851ed24) ---------------------

    /// A car that LANDED unheld (option A, bd331d38): boarded at
    /// `boarded`, its proof in `proven`, and its owed `landed-review` in
    /// `owed`, carrying `review_md` (a dispatched reviewer's `agent_run`).
    fn owing(
        id: &str,
        branch: &str,
        boarded: &str,
        proven: &str,
        owed: &str,
        review_md: Value,
    ) -> Value {
        json!({
            "id": id,
            "kind": "ship-a-change",
            "status": "open",
            "title": branch,
            "metadata": { "branch": branch, "merged": "true", "agent_run": "builder-run" },
            "steps": [
                { "spec_slug": "review", "title": "Open for review", "status": "completed",
                  "completed_at": boarded },
                { "spec_slug": "proven", "title": "Proven in prod", "status": proven },
                { "spec_slug": "landed-review", "title": "Reviewed after landing",
                  "status": owed, "metadata": review_md },
            ],
        })
    }

    fn station(ids: &[&str], total: u64) -> Value {
        json!({
            "station": "landed-review",
            "total": total,
            "data": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>(),
        })
    }

    /// THE ORIENT SECTION: depth, oldest age, and the dispatch line. The
    /// station is the membership (its predicate is the one definition of
    /// "owed"), the car record is the age — hours since the car BOARDED,
    /// which is before it landed, so the age can only read high, and the
    /// line says boarded rather than claim a landing time the record
    /// does not hold. Oldest first, because the oldest has held its item
    /// open longest; a step a dispatched reviewer already holds names
    /// the run rather than inviting a second dispatch.
    #[test]
    fn the_landed_review_section_reads_depth_oldest_age_and_how_to_dispatch() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-09T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut old = owing(
            "aaaaaaaa-0000-4000-8000-000000000001",
            "fix/old",
            "2026-10-08T06:00:00Z",
            "completed",
            "ready",
            json!({}),
        );
        old["metadata"]["backlog_item"] = json!("c851ed24-494e-45a8-ba78-d5417ec18e8f");
        let fresh = owing(
            "bbbbbbbb-0000-4000-8000-000000000002",
            "fix/fresh",
            "2026-10-09T09:00:00Z",
            "ready",
            "ready",
            json!({}),
        );
        let taken = owing(
            "cccccccc-0000-4000-8000-000000000003",
            "fix/taken",
            "2026-10-09T01:00:00Z",
            "ready",
            "active",
            json!({ "agent_run": "90105d3e-d978-4948-9b8b-d8c4087ee0da" }),
        );
        let cars = vec![fresh.clone(), taken.clone(), old.clone()];
        let ids: Vec<&str> = cars.iter().map(|c| c["id"].as_str().unwrap()).collect();
        let lines = landed_review_lines(&station(&ids, 3), &cars, &[], now, 10, false);
        assert!(
            lines[0].starts_with("  LANDED REVIEWS — 3 landed car(s) owe an independent review")
                && lines[0].contains("oldest boarded 30h ago"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("Take available reviews oldest first"),
            "the heading should direct readers to available reviews: {}",
            lines[0]
        );
        assert_eq!(
            lines[1],
            "    aaaaaaaa fix/old (holds c851ed24) — boarded 30h ago — \
             boss dispatch aaaaaaaa --step landed-review"
        );
        assert_eq!(
            lines[2],
            "    cccccccc fix/taken — boarded 11h ago — under review by run 90105d3e"
        );
        assert_eq!(
            lines[3],
            "    bbbbbbbb fix/fresh — boarded 3h ago — \
             boss dispatch bbbbbbbb --step landed-review"
        );
        assert_eq!(lines.len(), 4, "{lines:?}");

        // Nothing owed is SAID, never an absent section.
        let none = landed_review_lines(&station(&[], 0), &[], &[], now, 10, false);
        assert_eq!(
            none,
            vec![
                "  LANDED REVIEWS — none owed: every landed car's review is on the record"
                    .to_string()
            ]
        );

        // A long list is bounded, and the tail says how to read the rest;
        // a page shorter than the station's total says it is a floor.
        let short = landed_review_lines(&station(&ids, 5), &cars, &[], now, 2, false);
        assert!(
            short
                .iter()
                .any(|l| l.contains("…and 1 more — `boss orient --all`")),
            "{short:?}"
        );
        assert!(short.iter().any(|l| l.contains("read 3 of 5")), "{short:?}");
        // A member the car read did not return is still listed by id.
        // Without the car read, its assignment cannot be judged.
        let lost = landed_review_lines(
            &station(&["dddddddd-0000-4000-8000-000000000004"], 1),
            &[],
            &[],
            now,
            10,
            false,
        );
        assert_eq!(lost[1], "    dddddddd — car record unread");
    }

    #[test]
    fn a_ready_landed_review_names_its_other_holder_without_offering_dispatch() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-09T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let id = "aaaaaaaa-0000-4000-8000-000000000001";
        let item = "c851ed24-494e-45a8-ba78-d5417ec18e8f";
        let mut car = owing(
            id,
            "fix/held",
            "2026-10-08T06:00:00Z",
            "completed",
            "ready",
            json!({}),
        );
        car["steps"][2]["assignee_id"] = json!("agent-claude");
        car["metadata"]["backlog_item"] = json!(item);
        let cars = [car];
        let queue = station(&[id], 1);
        let caller_ids = crate::top_board::for_ids(&json!({
            "for": { "ids": ["agent-codex", "codex@algedonic.dev"] }
        }));
        let lines = landed_review_lines(&queue, &cars, &caller_ids, now, 10, false);
        let carried = super::carried_items(&cars, &car_gate::GateReads::new(), &caller_ids);
        for line in [&lines[1], &carried.whole[item]] {
            assert!(line.contains("assigned to agent-claude"), "{line}");
            assert!(!line.contains("boss dispatch"), "{line}");
        }

        // The server lists both spellings when the caller signs as an alias.
        let holder_ids = crate::top_board::for_ids(&json!({
            "for": { "ids": ["claude@algedonic.dev", "agent-claude"] }
        }));
        let lines = landed_review_lines(&queue, &cars, &holder_ids, now, 10, false);
        let carried = super::carried_items(&cars, &car_gate::GateReads::new(), &holder_ids);
        for line in [&lines[1], &carried.whole[item]] {
            assert!(line.contains("assigned to agent-claude"), "{line}");
            assert!(
                line.contains("boss dispatch aaaaaaaa --step landed-review"),
                "{line}"
            );
        }
    }

    /// A LANDED CAR AT ITS REVIEW IS NOT RESIDUE. The train sweeps a
    /// landed car's branch; until option A the only open state with a
    /// swept branch was `Proven in prod`. A car proven but still owing
    /// its landed review stands at `Reviewed after landing` with no
    /// branch either, and RESIDUE would have called every one of them
    /// "landed via a twin or abandoned".
    #[test]
    fn a_landed_car_owing_its_review_is_not_residue() {
        let open = vec![(
            "fix/reviewing".to_string(),
            boss_jobs::car::LANDED_REVIEW.to_string(),
        )];
        assert!(residue_cars(&open, &heads(&[])).is_empty());
    }

    /// MY WORK: an item whose car landed and owes its review says so,
    /// and names the dispatch — the item closes only once that review
    /// completes, so "awaiting proof" alone would be half the reason it
    /// is still open. And the car's own `landed-review` row carries a
    /// hint saying what it is.
    #[test]
    fn my_work_names_the_owed_landed_review_holding_an_item_open() {
        let item = "c851ed24-494e-45a8-ba78-d5417ec18e8f";
        let mut proven = owing(
            "aaaaaaaa-0000-4000-8000-000000000001",
            "fix/proven",
            "2026-10-08T06:00:00Z",
            "completed",
            "ready",
            json!({}),
        );
        proven["metadata"]["backlog_item"] = json!(item);
        let carried = carried_items(&[proven]);
        assert_eq!(
            carried.whole[item],
            "LANDED (car fix/proven), proven, awaiting its landed review \
             (boss dispatch aaaaaaaa --step landed-review)"
        );
        let mut both = owing(
            "bbbbbbbb-0000-4000-8000-000000000002",
            "fix/both",
            "2026-10-08T06:00:00Z",
            "ready",
            "ready",
            json!({}),
        );
        both["metadata"]["backlog_item"] = json!(item);
        both["metadata"]["proof_probe"] = json!("bash x.sh");
        let carried = carried_items(&[both]);
        assert!(
            carried.whole[item].starts_with("LANDED (car fix/both), awaiting proof: probe pending")
                && carried.whole[item].ends_with(
                    "— and its landed review (boss dispatch bbbbbbbb --step landed-review)"
                ),
            "{}",
            carried.whole[item]
        );
        let hint = my_work_hint("ship-a-change", "landed-review").unwrap();
        assert!(
            hint.starts_with("landed-review = ")
                && hint.contains("boss dispatch <car> --step landed-review"),
            "{hint}"
        );
    }
}
