//! `boss park <branch>` — parking a car is one verb, not eight steps.
//!
//! WHY THIS EXISTS (filed de6f0c06). Parking a car by hand is: POST a
//! ship-a-change packet, GET it back to learn the step ids, then PUT
//! `scope`, `build` and `gate` with hand-assembled metadata — including
//! the receipt, retyped. It was done eight times on 2026-08-26 and six
//! more on 2026-08-27/28: fourteen across three days, which is more
//! often than the sequence `boss gate` replaced.
//!
//! THE RECEIPT IS THE POINT, NOT THE TEDIUM. The `gate` step's metadata
//! IS the receipt — verdict, head, mode, fails — and the standing rule
//! is that no car rides a train without one. Retyping it per car is
//! exactly where a wrong head gets in, and it has, twice: once a packet
//! recorded a symbolic `origin/<branch>` because an unauthenticated
//! ls-remote returned nothing, and once a car carried a fabricated
//! 40-character sha that had to be replaced with the real one. Neither
//! is possible if the receipt is COPIED from the gate-run packet by a
//! machine rather than transcribed by a person.
//!
//! So the verb's job is narrow and entirely mechanical: find the
//! gate-run packet for the branch, REFUSE unless it is green, copy its
//! receipt verbatim, and file the car. The prose — what the change is,
//! what it excludes, what was tested, what was observed — stays human
//! input, because that is judgement and not transcription.
//!
//! THE REFUSAL IS THE FEATURE. "No receipt, no ride" stops being a
//! discipline someone remembers and becomes something the verb enforces.

use anyhow::{Context, Result, bail};
use boss_jobs::car::{
    Receipt, building_car_for, car_body, finish_writes, parked_car_for, triage_on_park,
};
// `json!` is no longer needed out here: the step bodies a park writes are
// built by `car::finish_writes` in core. The test module still builds
// fixtures with it and imports it itself.
use serde_json::Value;

/// One verdict on record for a branch: what it said, the receipt it
/// carries, the gate-run that said it, and when that run last launched.
#[derive(Clone, Copy)]
struct Reported<'a> {
    verdict: &'a str,
    raw: &'a str,
    run: &'a str,
    packet: &'a Value,
    at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Refuse when nothing says the chosen gate-run gated the change (review
/// ef4e3a03 F1). Asked of the word that would stand, green or red, so it
/// is neither copied nor skipped for the older verdict behind it.
fn require_delivery(chosen: &Reported, branch: &str, left_out: &str) -> Result<()> {
    boss_jobs::stranded::delivery(&chosen.packet["metadata"]).map_err(|why| {
        anyhow::anyhow!(
            "gate-run {} is the newest verdict for `{branch}` and no car's receipt: {why} \
             (`boss gate {branch}`).{left_out}",
            chosen.run
        )
    })
}

/// When a gate-run packet last LAUNCHED: the latest of its `opened_at`
/// (the column, else the filer's stamp) and the launch stamps `boss
/// gate` writes. The latest, because a packet a dead waiter filed is
/// REUSED by the next launch at that branch and sha, and keeps the
/// first run's `opened_at` — the run that said its verdict started at
/// `launching_at` / `launched_at`. `None` when the packet carries none.
fn launched_at(p: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    let md = p.get("metadata");
    [
        p.get("opened_at"),
        md.and_then(|m| m.get("opened_at")),
        md.and_then(|m| m.get(crate::gate::LAUNCHING_AT)),
        md.and_then(|m| m.get(crate::gate::LAUNCHED_AT)),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter_map(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    .map(|t| t.with_timezone(&chrono::Utc))
    .max()
}

/// The verdict that stands for one head: the NEWEST real one, green or
/// failed (backlog 81e5fee6). `lost` is not a word about the code, so it
/// is never chosen here (ed7f1355); `None` when nothing real is on record.
///
/// A green stands over a red only when BOTH are dated and the green is
/// strictly later. A red with no date, or one launched in the same
/// instant as the green, cannot be placed behind it, so the red is
/// chosen and the verb refuses: "the green was probably later" is a
/// belief, and the receipt has to be a fact.
fn newest_word<'r, 'a>(at_head: &[&'r Reported<'a>]) -> Option<&'r Reported<'a>> {
    let newest = |verdict: &str| {
        at_head
            .iter()
            .copied()
            .filter(|r| r.verdict == verdict)
            .max_by_key(|r| r.at)
    };
    let red = at_head
        .iter()
        .copied()
        .find(|r| r.verdict == "failed" && r.at.is_none())
        .or_else(|| newest("failed"));
    match (newest("green"), red) {
        (Some(green), Some(red)) if red.at.is_some() && green.at > red.at => Some(green),
        (_, Some(red)) => Some(red),
        (green, None) => green,
    }
}

/// PURE: is this raw receipt a lint delta's — gate.sh's `--lints` mode
/// (`gate::LINTS_RECEIPT_MODE`)? An unparseable receipt is not one.
fn is_lint_delta(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("mode").and_then(Value::as_str).map(str::to_string))
        .as_deref()
        == Some(crate::gate::LINTS_RECEIPT_MODE)
}

/// Find the receipt for `branch` among gate-run packets, or refuse.
///
/// Refuses on every path that would otherwise put an unvouched car on a
/// train: no packet at all, a packet still running, and — the one that
/// matters — a packet whose verdict is `failed` or `lost`. A `lost` run
/// is refused as loudly as a failed one: it means the environment died
/// before saying anything, so there is no evidence either way, and
/// "we don't know" must not read as "fine". At one head, the newest real
/// verdict decides ([`newest_word`]), and a red refusal names its run.
#[cfg(test)]
fn receipt_for(packets: &[Value], branch: &str, head_now: &str) -> Result<Receipt> {
    selected_receipt(packets, branch, head_now).map(|(receipt, _)| receipt)
}

pub(crate) fn selected_receipt<'a>(
    packets: &'a [Value],
    branch: &str,
    head_now: &str,
) -> Result<(Receipt, &'a Value)> {
    // Every reported gate for this branch, in the order the API gave them.
    let mut reported: Vec<Reported> = Vec::new();
    let mut seen = 0usize;
    // A LINT DELTA IS NOT A CAR'S GATE (backlog ce60b5c6): the dock runs
    // main's changed lints against a parked car's own head, so its run sits
    // on this branch at this head. Its word, green or red, is about those
    // lints alone, so it is left out of every choice below — never copied
    // as a receipt, never shadowing the full gate it did not repeat.
    let mut deltas = 0usize;
    // NOR IS A MEASUREMENT (backlog 68c9d3b7, review a364d8bb F1): it was
    // launched for its reading alone, so whatever it said is no word on
    // the change. Left out by the declaration its submission froze, before
    // any verdict is ordered; its receipt stays on its own gate-run.
    let mut measured: Vec<&str> = Vec::new();
    for p in packets {
        let b = p
            .get("metadata")
            .and_then(|m| m.get("branch"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if b != branch {
            continue;
        }
        seen += 1;
        let run = p.get("id").and_then(Value::as_str).unwrap_or("?");
        if boss_jobs::stranded::is_measurement(&p["metadata"]) {
            measured.push(run);
            continue;
        }
        let at = launched_at(p);
        for s in p
            .get("steps")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let sm = s.get("metadata");
            let verdict = sm.and_then(|m| m.get("verdict")).and_then(Value::as_str);
            let raw = sm.and_then(|m| m.get("receipt")).and_then(Value::as_str);
            if let (Some(verdict), Some(raw)) = (verdict, raw) {
                if is_lint_delta(raw) {
                    deltas += 1;
                    continue;
                }
                reported.push(Reported {
                    verdict,
                    raw,
                    run,
                    packet: p,
                    at,
                });
            }
        }
    }

    // Said beside the refusals below, so a reader who can see a green on
    // record is told why it did not count.
    let left_out = if measured.is_empty() {
        String::new()
    } else {
        format!(
            "\n  Left out: {} measurement(s), gate-run {}. A measurement is a reading and never \
             the change's gate, whatever it said (backlog 68c9d3b7).",
            measured.len(),
            measured.join(", ")
        )
    };

    if seen == 0 {
        bail!(
            "no gate-run packet for `{branch}`. A car does not ride a train without a \
             receipt — gate it first (`boss gate {branch}`), then park it."
        );
    }
    if measured.len() == seen {
        bail!(
            "no gate of the change is on record for `{branch}`. Gate it (`boss gate {branch}`) \
             for a receipt a car can carry.{left_out}"
        );
    }
    if reported.is_empty() && deltas > 0 {
        bail!(
            "the only verdicts on record for `{branch}` are {deltas} lint delta(s) — the \
             dock's run of main's changed lints, never a car's gate (backlog ce60b5c6). Gate \
             it (`boss gate {branch}`) for a receipt a car can carry.{left_out}"
        );
    }
    if reported.is_empty() {
        bail!(
            "the gate for `{branch}` has not reported yet. Wait for a verdict \
             (`boss gate {branch} --wait`) rather than parking a car whose gate is \
             still running.{left_out}"
        );
    }

    let head_of = |raw: &str| -> String {
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.get("head").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    };

    // SELECT BY HEAD, NOT BY POSITION. A branch gated more than once has
    // several packets, and which one the API lists first is not a
    // contract — depending on it parked a car on a two-rebases-old
    // receipt on 2026-08-28. The only packet that matters is the one
    // vouching for the commit that would actually ride the train.
    // ...and among packets vouching for the SAME head, the NEWEST REAL
    // verdict stands (backlog 81e5fee6). A dead `lost` packet (a refused
    // launch, a killed runner) says nothing about the code, so it must
    // not shadow a real verdict before or after it — on 2026-08-30 that
    // shadow forced editing a closed packet's metadata to unblock a true
    // green (ed7f1355). But this used to prefer ANY green at the head,
    // so an older green overrode a newer red at the same commit, through
    // this verb and `boss rerail --finish` alike (review 08805508 N1).
    // When only `lost` is on record the first match stands, so the
    // honest no-evidence refusal below still names what happened.
    let known_head = head_now.len() >= 40;
    let at_head: Vec<&Reported> = reported
        .iter()
        .filter(|r| head_of(r.raw) == head_now)
        .collect();
    let chosen = if known_head {
        newest_word(&at_head).or_else(|| at_head.first().copied())
    } else {
        reported.last()
    };

    let Some(
        stands @ &Reported {
            verdict,
            raw,
            run,
            packet,
            ..
        },
    ) = chosen
    else {
        let heads: Vec<String> = reported
            .iter()
            .map(|r| {
                let h = head_of(r.raw);
                format!("{}@{}", r.verdict, &h[..12.min(h.len())])
            })
            .collect();
        bail!(
            "no gate for `{branch}` vouches for its current head {} — refusing to park it.\n  \
             gates on record: {}\n  \
             A receipt vouches for ONE head. This is what a rebase or a new commit after \
             gating looks like; re-gate (`boss gate {branch}`) so the car carries a receipt \
             for the commit it would actually take onto a train.{left_out}",
            &head_now[..12.min(head_now.len())],
            heads.join(", ")
        );
    };
    require_delivery(stands, branch, &left_out)?;

    if verdict != "green" {
        // A green this verdict outranks is named, so the reader is not
        // left wondering why a green on record did not count.
        let older_green = at_head
            .iter()
            .find(|r| r.verdict == "green")
            .map(|g| {
                format!(
                    "  gate-run {} recorded a green at this head too, but it is not the newest \
                     verdict for it (or cannot be ordered against this one), and the newest \
                     verdict for a head is the one that stands — re-gate (`boss gate {branch}`) \
                     to put a newer word on record.\n",
                    g.run
                )
            })
            .unwrap_or_default();
        bail!(
            "the gate for `{branch}` is `{verdict}`, not green (gate-run {run}) — refusing to \
             park it.\n  \
             receipt: {raw}\n\
             {older_green}  \
             A `lost` verdict is refused for the same reason as a failed one: the run \
             said nothing, so there is no evidence, and no evidence is not a pass.{left_out}"
        );
    }

    // A green whose run declared no estate made none of its live
    // comparisons; the one predicate the auto-park handler asks too
    // (backlog 3e63662c). This is `boss park`'s and `boss rerail
    // --finish`'s door onto a car, so both refuse here.
    if let Some(why) = boss_jobs::car::declared_no_estate(raw) {
        bail!("the gate for `{branch}` cannot be parked: {why}");
    }

    let parsed: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let head = parsed
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mode = parsed
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    if head.len() < 40 {
        bail!(
            "the receipt for `{branch}` names no head (`{head}`) — refusing to park it.\n  \
             receipt: {raw}\n  \
             A receipt vouches for ONE head; without a sha it vouches for nothing. This \
             happens when sha resolution fell back to a symbolic ref, which means the \
             gate ran but nobody can say against what."
        );
    }

    Ok((
        Receipt {
            raw: raw.to_string(),
            head,
            mode,
        },
        packet,
    ))
}

/// Resolve a job id that may have been given as a short prefix.
///
/// THE MISMATCH THAT MANUFACTURES TYPOS. Every surface in this system
/// SHOWS eight characters — the conductor's journal (`car 3d0498d3`),
/// the board, `id8()` in train.rs, every report anyone writes — and
/// then the API demands all thirty-six. So the id you can see is never
/// the id you can use, and the gap gets closed by retyping from memory.
/// It was closed wrongly four times on 2026-08-27/28, once while
/// testing this very verb: `--backlog-item 20dfcb03-a5f7-…` was
/// fabricated, and only the API's ref-check caught it.
///
/// Refusing a prefix that matches more than one Job is the point. A
/// silent pick between two candidates would be the same defect wearing
/// a helpful face — and eight hex characters over a few hundred Jobs
/// makes a collision unlikely enough to be worth naming loudly when it
/// happens, rather than guarding against by demanding thirty-six.
pub(crate) fn resolve_job_id(candidates: &[Value], given: &str) -> Result<String> {
    if given.len() >= 36 {
        return Ok(given.to_string());
    }
    let hits: Vec<&str> = candidates
        .iter()
        .filter_map(|j| j.get("id").and_then(Value::as_str))
        .filter(|id| id.starts_with(given))
        .collect();
    match hits.as_slice() {
        [one] => Ok((*one).to_string()),
        [] => bail!(
            "no Job whose id starts with `{given}`. The id has to name a Job on this \
             instance — read it from the board or the API rather than from memory."
        ),
        many => bail!(
            "`{given}` matches {} Jobs: {}. Give more characters — picking one for you \
             is how the wrong packet gets linked.",
            many.len(),
            many.join(", ")
        ),
    }
}

// car_body, summary_title and the SCOPE/BUILD/GATE step titles now live
// in boss_jobs::car — shared with the dispatcher's auto-park handler so
// the two ways of filing a car cannot drift.

// The by-title step lookup this verb used to carry is gone: step ids
// now come off the packet inside `boss_jobs::car::finish_writes`, which
// looks a step up by its registry SLUG with the title as a fallback —
// the same `find_step` the conductor uses — and refuses rather than
// guessing when a step is absent. One lookup, one refusal (CLAUDE.md
// §9a).

/// BEST-EFFORT: state the linked item's ROUTE, because parking this car
/// is what decided it.
///
/// `--backlog-item <id>` says this car is that item's build, and the
/// item's `build` step only OPENS once its triage records
/// `disposition = build` — so a car parked against an un-triaged item
/// linked to a step nothing could advance, and the change shipped while
/// the item still read as undecided work (backlog ca76d8f9). The
/// DECISION is `boss_jobs::car::triage_on_park`, shared with the
/// dispatcher's auto-park handler so the two park paths cannot disagree,
/// and idempotent — an item a person already routed is left alone.
///
/// The car is already filed. A refusal leaves it filed and records
/// where routing stopped on that car, through a single metadata merge.
pub(crate) async fn route_linked_item(
    wire: &crate::steps::Wire,
    item_id: &str,
    car_id: &str,
    branch: &str,
    verb: &str,
    now: chrono::DateTime<chrono::Utc>,
) {
    route_linked_item_with_warning(wire, item_id, car_id, branch, verb, now, |line| {
        eprintln!("{line}");
    })
    .await;
}

async fn route_linked_item_with_warning(
    wire: &crate::steps::Wire,
    item_id: &str,
    car_id: &str,
    branch: &str,
    verb: &str,
    now: chrono::DateTime<chrono::Utc>,
    mut warn: impl FnMut(String),
) {
    let (phase, failure) = match try_route_linked_item(wire, item_id, car_id, branch).await {
        Ok(Some(item)) => {
            println!("{}", routed_line(verb, &item));
            return;
        }
        Ok(None) => return,
        Err(failure) => failure,
    };
    warn(format!(
        "boss {verb}: car {car_id} is filed; linked item {item_id} was not confirmed routed \
         to build ({phase}): {}",
        failure.reason
    ));
    // This is a historical failure witness. Successful refreshes merge
    // their own keys and leave it intact. The reply body may describe a
    // packet with a different audience, so it never rides the car.
    let receipt = serde_json::json!({
        "manual_linked_item_routing_refusal": {
            "item": uuid::Uuid::parse_str(item_id).ok(),
            "at": now,
            "verb": verb,
            "phase": phase,
            "refusal": failure.refusal,
            "triage_merge_acknowledged": phase == "complete-triage",
        }
    });
    if let Err(error) = wire.patch_job_metadata(car_id, receipt).await {
        warn(format!(
            "boss {verb}: could not confirm recording the linked-item routing refusal on \
             car {car_id}; the car remains filed: {error}"
        ));
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(tag = "category", rename_all = "kebab-case")]
enum LinkRoutingRefusal {
    InvalidLink,
    RequestFailed,
    InvalidResponse,
    HttpRefusal {
        status: u16,
    },
    #[serde(rename = "step_changed")]
    StepChanged {
        status: u16,
    },
}

// The request diagnostic stays with the operator. Only the refusal category
// and available status are serialized onto the car.
struct LinkRoutingFailure {
    refusal: LinkRoutingRefusal,
    reason: anyhow::Error,
}

async fn link_route_answer(
    wire: &crate::steps::Wire,
    method: reqwest::Method,
    path: &str,
    payload: Option<Value>,
) -> Result<Option<Value>, LinkRoutingFailure> {
    let (status, body) = wire
        .call_answering(method.clone(), path, payload)
        .await
        .map_err(|reason| LinkRoutingFailure {
            refusal: LinkRoutingRefusal::RequestFailed,
            reason,
        })?;
    if !status.is_success() {
        let status_code = status.as_u16();
        let refusal = if status == reqwest::StatusCode::CONFLICT
            && serde_json::from_slice::<Value>(&body)
                .is_ok_and(|body| boss_jobs::step_metadata_write::is_step_race(&body))
        {
            LinkRoutingRefusal::StepChanged {
                status: status_code,
            }
        } else {
            LinkRoutingRefusal::HttpRefusal {
                status: status_code,
            }
        };
        return Err(LinkRoutingFailure {
            refusal,
            reason: crate::sor_client::http_refusal("jobs api", &method, path, status, &body),
        });
    }
    let body = std::str::from_utf8(&body).map_err(|error| LinkRoutingFailure {
        refusal: LinkRoutingRefusal::InvalidResponse,
        reason: anyhow::anyhow!("{method} {path} returned an unreadable response: {error}"),
    })?;
    crate::sor_client::success_answer("jobs api", &method, path, status, body).map_err(|reason| {
        LinkRoutingFailure {
            refusal: LinkRoutingRefusal::InvalidResponse,
            reason,
        }
    })
}

async fn try_route_linked_item(
    wire: &crate::steps::Wire,
    item_id: &str,
    car_id: &str,
    branch: &str,
) -> Result<Option<Value>, (&'static str, LinkRoutingFailure)> {
    let item_id = uuid::Uuid::parse_str(item_id)
        .map_err(|reason| {
            (
                "validate-link",
                LinkRoutingFailure {
                    refusal: LinkRoutingRefusal::InvalidLink,
                    reason: reason.into(),
                },
            )
        })?
        .to_string();
    let item = link_route_answer(
        wire,
        reqwest::Method::GET,
        &format!("/api/jobs/{item_id}"),
        None,
    )
    .await
    .map_err(|err| ("read-item", err))?
    .filter(|item| item.get("id").and_then(Value::as_str) == Some(item_id.as_str()))
    .ok_or_else(|| {
        (
            "read-item",
            LinkRoutingFailure {
                refusal: LinkRoutingRefusal::InvalidResponse,
                reason: anyhow::anyhow!("the Jobs response did not identify the linked item"),
            },
        )
    })?;
    let Some(write) = triage_on_park(&item, car_id, branch) else {
        return Ok(None);
    };
    // Required-at-done fields must land before the status-only completion.
    let merge_path = write.merge_path(&item_id);
    let status_path = write.status_path(&item_id);
    link_route_answer(
        wire,
        reqwest::Method::PATCH,
        &merge_path,
        Some(write.metadata),
    )
    .await
    .map_err(|err| ("merge-triage", err))?;
    link_route_answer(
        wire,
        reqwest::Method::PUT,
        &status_path,
        Some(write.status_body),
    )
    .await
    .map_err(|err| ("complete-triage", err))?;
    Ok(Some(item))
}

/// How a park NAMES the packet its car links: the kind READ OFF THE
/// PACKET and the first eight of its id — `user-feedback 9827c699`,
/// `backlog-item a452b11a`. Until 2026-09-14 the word `backlog-item`
/// was a literal in every line this verb printed about the linked
/// packet, and the same day `user-feedback` joined
/// `boss_jobs::car::TRIAGEABLE_KINDS`, so a routed feedback packet was
/// announced as a backlog-item (backlog a452b11a). A packet carrying
/// no kind is still named — `packet <id8>` — rather than guessed at.
fn packet_name(item: &Value) -> String {
    let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("packet");
    format!("{kind} {}", &id[..8.min(id.len())])
}

/// The line a park prints once the route it owes the linked packet has
/// landed — pure, so the kind it names is the packet's own.
fn routed_line(verb: &str, item: &Value) -> String {
    format!(
        "boss {verb}: {} routed to `build` — this car IS its build, \
         so the arrival rule has a step to complete",
        packet_name(item)
    )
}

/// Read the proof carried by the same gate packet as the selected receipt.
pub(crate) fn proof_from_gate(
    gate_run: &Value,
    branch: &str,
) -> Result<serde_json::Map<String, Value>> {
    let gate_metadata = gate_run.get("metadata").unwrap_or(&Value::Null);
    // Use the launcher’s bound input for the exact gate whose receipt
    // we copy. Validate it before the shared hold reader can interpret
    // an unreadable source as having no hold (review 64469172).
    let source = boss_jobs::gate_reservation::source_metadata(gate_metadata)
        .map_err(|why| anyhow::anyhow!("boss park: {branch}: cannot read gate source: {why}"))?;
    Ok(source
        .as_object()
        .map(boss_jobs::car::proof_intent_of_park)
        .unwrap_or_default())
}

/// THE PROOF A HAND PARK CARRIES, OR ITS REFUSAL (backlog 031a3ca9).
/// A green or an existing car can state its proof already. A park file
/// fills missing proof without changing the intent recorded by those doors.
fn proof_for_park(
    gate_run: &Value,
    branch: &str,
    existing: Option<&Value>,
    requested: &serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>> {
    use boss_jobs::car::{PROOF_EVENT, PROOF_EXPECT, PROOF_PROBE, PROOF_PROBE_UNPRODUCED};
    let mut proof = proof_from_gate(gate_run, branch)?;
    if !requested.is_empty() {
        let gate_metadata = gate_run.get("metadata").unwrap_or(&Value::Null);
        if boss_jobs::stranded::hold_reason(gate_metadata).is_some() {
            bail!("boss park: {branch}: the gate is held and cannot be parked with file proof");
        }
        if !proof.is_empty()
            && [PROOF_PROBE, PROOF_EXPECT, PROOF_EVENT]
                .into_iter()
                .any(|key| proof.get(key) != requested.get(key))
        {
            bail!("boss park: {branch}: the gate receipt already names a different proof");
        }
        let recorded: serde_json::Map<String, Value> = existing
            .and_then(|car| car.get("metadata"))
            .into_iter()
            .flat_map(|metadata| {
                [PROOF_PROBE, PROOF_EXPECT, PROOF_EVENT]
                    .into_iter()
                    .filter_map(|key| {
                        metadata
                            .get(key)
                            .filter(|value| !value.is_null())
                            .map(|value| (key.to_string(), value.clone()))
                    })
            })
            .collect();
        if !recorded.is_empty() && &recorded != requested {
            bail!("boss park: {branch}: the car already names a different proof");
        }
        if proof.is_empty() && recorded.is_empty() {
            if let Some(car) = existing
                && parked_car_for(std::slice::from_ref(car), branch).is_some()
            {
                bail!("boss park: {branch}: an already parked car cannot acquire file proof");
            }
            proof = requested.clone();
            proof.insert(PROOF_PROBE_UNPRODUCED.to_string(), Value::Null);
        }
    }
    // The refusal offers this verb's file proof only where the checks
    // above would accept it: an unheld green with no parked car (backlog
    // 6aba2abd). `ProofDoor::for_green` is those two checks, read once.
    let held = boss_jobs::stranded::hold_reason(gate_run.get("metadata").unwrap_or(&Value::Null))
        .is_some();
    let door = boss_jobs::car::ProofDoor::for_green(existing, branch, held);
    match boss_jobs::car::unproven_park(existing, &proof, door) {
        Some(why) => bail!("boss park: {branch}: {why}"),
        None => Ok(proof),
    }
}

fn park_patch_command(
    car: &Value,
    patch: serde_json::Map<String, Value>,
) -> boss_jobs::conditional_metadata::Command {
    use boss_jobs::car::{
        BACKLOG_ITEM, PARTIAL_ITEM, PROOF_EVENT, PROOF_EXPECT, PROOF_PROBE, PROOF_PROBE_UNPRODUCED,
    };
    use boss_jobs::conditional_metadata::{Command, Expected};

    let metadata = car.get("metadata").unwrap_or(&Value::Null);
    let expected = [
        "branch",
        "regate_receipt",
        BACKLOG_ITEM,
        PARTIAL_ITEM,
        PROOF_PROBE,
        PROOF_EXPECT,
        PROOF_EVENT,
        PROOF_PROBE_UNPRODUCED,
    ]
    .into_iter()
    .map(|key| {
        let value = metadata.get(key);
        (
            key.to_string(),
            Expected {
                present: value.is_some(),
                value: value.cloned().unwrap_or(Value::Null),
            },
        )
    })
    .collect();
    Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected,
        patch,
        immutable_keys: Vec::new(),
        expected_step: None,
        guarded_keys: Vec::new(),
    }
}

/// Write a park's car metadata: a plain merge, or, when `guard` holds the
/// car as this park read it, the conditional door, so file proof never
/// lands over an intent another writer changed after the read.
async fn merge_park_metadata(
    door: &dyn crate::car_retire::Door,
    car: &str,
    guard: Option<&Value>,
    patch: Value,
) -> Result<()> {
    let (method, path, body) = if let Some(as_read) = guard {
        let Value::Object(fields) = patch else {
            bail!("boss park: conditional metadata needs an object");
        };
        let command = park_patch_command(as_read, fields);
        (
            reqwest::Method::POST,
            format!("/api/jobs/{car}/metadata/conditional"),
            serde_json::to_value(command)?,
        )
    } else {
        (
            reqwest::Method::PATCH,
            format!("/api/jobs/{car}/metadata"),
            patch,
        )
    };
    door.send(method, &path, Some(body)).await?;
    Ok(())
}

/// What a refresh whose hold moved left behind.
const UNREFRESHED: &str = "the receipt was not refreshed. Nothing was written";

/// What finishing a car opened at build start left behind.
const UNFINISHED: &str = "its gate step was not finished. Only the proof the green stated, when \
                          it stated one, was written";

/// Carry `car_id`'s review hold to `head`, only while the review step
/// still reads as it was judged (`boss_jobs::car::CarriedHold`). A step
/// that moved is refused, naming what this park `left`.
async fn carry_review_hold(
    door: &dyn crate::car_retire::Door,
    car_id: &str,
    hold: boss_jobs::car::CarriedHold,
    head: &str,
    left: &str,
) -> Result<()> {
    let id8 = &car_id[..8.min(car_id.len())];
    let head12 = &head[..12.min(head.len())];
    let landed = crate::car_retire::patch_step_metadata_expecting(
        door,
        car_id,
        &hold.step_id,
        hold.body,
        &hold.judged,
    )
    .await
    .context("carrying the car's review hold to the green's head before its receipt")?;
    if landed == crate::car_retire::Judged::Moved {
        bail!(
            "boss park: REFUSED — car {id8}'s review step changed after this park read it: its \
             hold or hold_sha is no longer the one judged, so the hold was not carried to \
             {head12} and {left}. Run `boss park` again to judge the hold it carries now \
             (backlog 34d62912)."
        );
    }
    println!(
        "boss park: HELD — car {id8}'s review hold stands, now at {head12}: a review of that head \
         releases it (`boss review`, then `boss release --review`)"
    );
    Ok(())
}

/// Hold the carrier `car_id` with its unproven carriage's reason, only
/// while its review step still reads as it was judged
/// (`boss_jobs::car_fold::carriage_hold`). A step that moved is refused
/// with nothing written.
async fn hold_unproven_carrier(
    door: &dyn crate::car_retire::Door,
    car_id: &str,
    w: boss_jobs::car_fold::FoldWrites,
) -> Result<()> {
    let reason = boss_jobs::stranded::marked(&w.body, "hold").unwrap_or_default();
    let landed = crate::car_retire::patch_step_metadata_expecting(
        door,
        car_id,
        &w.review_step,
        w.body,
        &w.expect,
    )
    .await
    .context("holding the carrier for its unproven carriage before refreshing its receipt")?;
    if landed == crate::car_retire::Judged::Moved {
        bail!(
            "boss park: REFUSED — car {}'s review step changed after this park read it: its \
             hold or the claims on it are no longer the ones judged, so the carrier was not \
             held and its receipt was not refreshed. Nothing was written. Run `boss park` \
             again to judge what it carries now (review 5c2f0b26 B1-residual).",
            &car_id[..8.min(car_id.len())]
        );
    }
    println!("boss park: HELD — {reason}");
    Ok(())
}

/// Refresh the parked `car` in place with the fresh green `receipt`: the
/// re-gate (`boss_jobs::car::regate`, the one builder shared with the
/// auto-park handler and `boss rerail --finish`) plus `extra`, the park's
/// own stamps. Through a [`crate::car_retire::Door`], so a test drives it
/// against the real router.
///
/// A REFRESH CARRIES THE CAR'S REVIEW HOLD TO THE HEAD IT REFRESHED
/// (backlog 34d62912). This verb wrote the receipt alone, so `hold_sha`
/// stayed at the head the old review read, and `boss dispatch` found that
/// review's CHANGES standing there and admitted a repair on a car whose
/// repair was in and owed a review. The hold's head lands first and only
/// on the hold it was judged on: a step that moved since refuses it and
/// nothing is written. A hold bound to no head, a person's, a red
/// train's or an unread diff's, is not a review's and is never written.
///
/// A CARRIER REFRESHED ONTO A HEAD NO FOLD WAS PROVED ON IS HELD FIRST,
/// WITH THE REASON (review 5c2f0b26 B1-residual, backlog 6e6ab9ac). This
/// verb wrote the receipt alone and printed "receipt refreshed"; the
/// conductor then skipped the carrier (`unproven_carriage`) and nothing
/// said why. Only where the re-gate hands back no review hold: a car held
/// for a review keeps that hold, moved to this head, and no release lifts
/// it while the carriage is unproven.
///
/// A REFRESH CARRYING FILE PROOF WRITES ONLY OVER THE CAR IT READ
/// (backlog 031a3ca9, car 1d27486b): `guard` is the car as the park read
/// it, and the receipt then lands through the conditional door
/// ([`merge_park_metadata`]), refused if the branch, receipt, item or
/// proof changed since. A bare refresh passes `None` and merges as before.
pub(crate) async fn refresh_in_place(
    door: &dyn crate::car_retire::Door,
    car: &Value,
    receipt: &Receipt,
    note: &str,
    delivery_channel: Option<&str>,
    extra: serde_json::Map<String, Value>,
    guard: Option<&Value>,
) -> Result<()> {
    let id = car.get("id").and_then(Value::as_str).unwrap_or_default();
    let id8 = &id[..8.min(id.len())];
    let head12 = &receipt.head[..12.min(receipt.head.len())];
    let regate = boss_jobs::car::regate(car, receipt, note, delivery_channel);
    // A carrier held already gets no carriage hold, so a release is refused
    // by the carriage with no hold saying so: name it, as `boss rerail
    // --finish` does.
    let unproven = regate
        .carriage
        .is_none()
        .then(|| boss_jobs::car_fold::unproven_carriage_at(car, Some(&receipt.head)))
        .flatten();
    let mut placed = String::new();
    if let Some(hold) = regate.hold {
        carry_review_hold(door, id, hold, &receipt.head, UNREFRESHED).await?;
        placed = format!("its review hold was already carried to {head12}");
    } else if let Some(carriage) = regate.carriage {
        hold_unproven_carrier(door, id, carriage).await?;
        placed = "it was already held for its unproven carriage".into();
    }
    if let Some(why) = unproven {
        eprintln!(
            "boss park: NOTE — {why}; it does not board this head, and a release is refused \
             until then (review ecb0a95f B1)"
        );
    }
    let mut patch = regate.patch;
    if let Some(m) = patch.as_object_mut() {
        m.extend(extra);
    }
    let context = || {
        if placed.is_empty() {
            format!("refreshing car {id8}'s receipt")
        } else {
            format!(
                "refreshing car {id8}'s receipt; {placed} and that hold stands — run `boss park` \
                 again to refresh the receipt"
            )
        }
    };
    merge_park_metadata(door, id, guard, patch)
        .await
        .with_context(context)?;
    Ok(())
}

/// The bundle members an `existing` car deliberately leaves open, as its
/// `bundle_leaves` records them (`{member, reason}`, written by auto-park
/// from the gate's `--park-bundle-leaves`; design 8d6eff86 D1, backlog
/// 3347506e). This verb writes no leave, so a car it files carries none;
/// a car it finishes or refreshes keeps the ones it has, and the closure
/// judgement counts each as accounted for. An entry it cannot read — no
/// canonical full member id, no reason, not a list — is refused naming
/// the car's own `bundle_leaves` entry, never dropped: before reviews
/// 2bfe7425/cc4fa964 F2 it became an empty member, and the refusal named
/// `--park-bundle-leaves`, a flag this verb is never given.
fn park_car_leaves(existing: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    use boss_jobs::item_bundle::BUNDLE_LEAVES;
    let Some(recorded) = existing
        .and_then(|car| car.get("metadata"))
        .and_then(|md| md.get(BUNDLE_LEAVES))
        .filter(|leaves| !leaves.is_null())
    else {
        return Ok(Vec::new());
    };
    let car = existing
        .and_then(|car| car.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("this car");
    let Some(entries) = recorded.as_array() else {
        return Err(format!(
            "boss park: REFUSED — car {car}'s {BUNDLE_LEAVES} is {recorded}, not a list of \
             {{member, reason}}; the record is malformed, so this park cannot judge which \
             bundle members the car leaves open (design 8d6eff86 D1)."
        ));
    };
    entries
        .iter()
        .enumerate()
        .map(|(at, leave)| {
            let text = |k: &str| leave.get(k).and_then(Value::as_str).map(str::trim);
            let member = text("member").filter(|m| {
                uuid::Uuid::try_parse(m).is_ok_and(|id| id.hyphenated().to_string() == *m)
            });
            let reason = text("reason").filter(|r| !r.is_empty());
            match (member, reason) {
                (Some(member), Some(reason)) => Ok((member.to_string(), reason.to_string())),
                _ => Err(format!(
                    "boss park: REFUSED — car {car}'s {BUNDLE_LEAVES}[{at}] is {leave}, which \
                     needs a full member id and a non-empty reason; the record is malformed, \
                     so this park cannot judge which bundle members the car leaves open \
                     (design 8d6eff86 D1)."
                )),
            }
        })
        .collect()
}

/// The items the car a park leaves at the dock CLOSES on merge, each once
/// with the words that name it, and every item it names, closing or not
/// (backlog 1674441a, review a1f77195 N1). With no car yet, the car this
/// park files carries the `--backlog-item` alone. An `existing` car —
/// parked, or opened at build start — keeps the edges it already carries:
/// the refresh and the finish write no item onto it (the flag only routes
/// its item's triage), so its own `backlog_item` and `also_answers` are
/// what the arrival rule will close, and its `partial_item` is named.
fn park_closing_items(
    backlog_item: Option<&str>,
    existing: Option<&Value>,
) -> (Vec<(String, String)>, Vec<String>) {
    use boss_jobs::car::{ALSO_ANSWERS, BACKLOG_ITEM, PARTIAL_ITEM};
    let mut closes: Vec<(String, String)> = Vec::new();
    let mut named: Vec<String> = Vec::new();
    let mut close = |words: String, id: &str| {
        let id = id.trim();
        if !id.is_empty() && !closes.iter().any(|(_, seen)| seen == id) {
            closes.push((words, id.to_string()));
        }
    };
    match existing {
        None => {
            if let Some(id) = backlog_item {
                close(format!("--backlog-item {}", id.trim()), id);
            }
        }
        Some(car) => {
            let id = car.get("id").and_then(Value::as_str).unwrap_or("?");
            let car8 = &id[..8.min(id.len())];
            let md = car.get("metadata").unwrap_or(&Value::Null);
            if let Some(item) = md.get(BACKLOG_ITEM).and_then(Value::as_str) {
                close(format!("car {car8}'s {BACKLOG_ITEM} {}", item.trim()), item);
            }
            for item in md
                .get(ALSO_ANSWERS)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                close(format!("car {car8}'s {ALSO_ANSWERS} {}", item.trim()), item);
            }
            if let Some(item) = md.get(PARTIAL_ITEM).and_then(Value::as_str) {
                named.push(item.trim().to_string());
            }
        }
    }
    named.extend(closes.iter().map(|(_, id)| id.clone()));
    (closes, named)
}

/// File a car for `branch` and fill it up to `review`.
pub(crate) async fn run(
    branch: &str,
    prose: crate::prose::ParkProse,
    backlog_item: Option<String>,
    dry: bool,
    // The operator's now, taken once at the CLI entry point.
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    if prose.waits_on.is_some() {
        bail!("boss park: [waits_on] is a gate submission field; use boss gate --park-file");
    }
    let intent = crate::gate::ParkIntent {
        summary: prose.summary,
        excludes: prose.excludes,
        test: prose.test,
        verified: prose.verified,
        probe: prose.probe,
        expect: prose.expect,
        proof_event: prose.proof_event,
        ..Default::default()
    };
    let (Some(summary), Some(excludes), Some(test), Some(verified)) = (
        intent.summary.as_deref(),
        intent.excludes.as_deref(),
        intent.test.as_deref(),
        intent.verified.as_deref(),
    ) else {
        bail!("boss park: --park-file must name summary, excludes, test and verified");
    };
    intent.require_complete()?;
    let requested_proof = boss_jobs::car::proof_intent(
        intent.probe.as_deref(),
        intent.expect.as_deref(),
        intent.proof_event.as_deref(),
    );
    let file_proof = !requested_proof.is_empty();
    // Judge the receipt's repository before any system-of-record read
    // or client is needed; a wrong target is a local refusal (8456a6cc).
    let head_now = crate::gate::resolve_sha(branch)?;
    let http = crate::sor_client::machine_client()?;

    // The receipt first: refuse before anything is created, so a red
    // gate costs a line of output rather than a half-filled packet.
    let open = crate::train::rows(
        crate::sor_client::api(
            &http,
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&limit=100&full=true",
            None,
        )
        .await?,
    )?;
    let (receipt, gate_run) = selected_receipt(&open, branch, &head_now)?;
    // A CAR THAT TOUCHES A MUTATING VERB IS NOT PARKED BY A VERB THAT
    // CANNOT HOLD IT (backlog fdbb447e part 3): this one files and
    // refreshes cars unheld, so such a car would board before its
    // review. Refused before anything is written, by the one predicate
    // `boss gate` and `boss rerail --finish` read.
    let base = crate::freshness::observe(std::path::Path::new("."), branch).base;
    let judged = crate::mutating_verb::judge(std::path::Path::new("."), &base, &head_now);
    if let Some(why) = crate::mutating_verb::park_refusal(branch, &judged) {
        anyhow::bail!("{why}");
    }
    println!(
        "boss park: {branch} is green at {} ({})",
        &receipt.head[..12.min(receipt.head.len())],
        if receipt.mode.is_empty() {
            "full"
        } else {
            &receipt.mode
        }
    );

    // Resolve a short backlog id BEFORE filing, so a bad reference costs
    // a line of output rather than a rejected POST half way through.
    let backlog_item = match backlog_item {
        None => None,
        Some(given) => {
            // BOTH KINDS A CAR CAN ANSWER, not just one. This searched
            // `kind=backlog-item` alone, so linking a car to a piece of
            // David's own feedback was refused with a message that reads
            // like the id is wrong — `boss park --backlog-item 898761cb`
            // said "no Job whose id starts with 898761cb" while 898761cb
            // was a perfectly real user-feedback packet (filed 381a4872).
            // The refusal was right about what it searched and wrong
            // about what exists.
            //
            // The two lists are concatenated rather than queried
            // separately so `resolve_job_id` still sees ONE candidate
            // set: a prefix matching a packet of each kind is genuinely
            // ambiguous and must be reported as such, not resolved by
            // whichever query happened to run first.
            let mut all = Vec::new();
            for kind in ["backlog-item", "user-feedback"] {
                all.extend(crate::train::rows(
                    crate::sor_client::api(
                        &http,
                        reqwest::Method::GET,
                        &format!("/api/jobs?kind={kind}&limit=200"),
                        None,
                    )
                    .await?,
                )?);
            }
            let full = resolve_job_id(&all, &given)?;
            if full != given {
                // Named by the kind of the row the prefix resolved to,
                // not by the flag's name (backlog a452b11a).
                let kind = all
                    .iter()
                    .find(|row| row.get("id").and_then(Value::as_str) == Some(full.as_str()))
                    .and_then(|row| row.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("packet");
                println!("boss park: {kind} {given} -> {full}");
            }
            Some(full)
        }
    };
    let route_wire = backlog_item
        .as_ref()
        .map(|_| crate::steps::Wire::live())
        .transpose()?;

    // A RE-GATE REFRESHES THE PARKED CAR; IT DOES NOT FILE A TWIN.
    // Measured 2026-09-05 (backlog d052afad): the dock held 10 cars for
    // 6 branches because every re-gate parked again, and each first car
    // then sat with a receipt for a head that no longer existed — left
    // behind by every train as "gated, then changed" until closed by
    // hand. Skipping the duplicate would be worse (the stale car could
    // never board); the fix is the rerail write: the fresh receipt rides
    // the job as `regate_receipt`, verbatim, and the skip is cleared. A
    // car that has BOARDED or closed is spent history — a new car then.
    //
    // READ EVERY OPEN CAR, NOT THE ONES FILED UNDER THIS BRANCH. This
    // read was narrowed by `subject_id={branch}`, and a car's SUBJECT is
    // only the branch it was FILED under: `boss rerail` repoints
    // `metadata.branch` and leaves the subject where it was. So on a
    // re-railed branch the query answered nothing, "no car" was read as
    // "no car exists", and this verb filed a TWIN — three of them on
    // 2026-09-08, one while a sibling car was already aboard a train
    // (backlog 6790175e). The auto-park handler had the identical defect
    // and was fixed the same way (car 235157a5): page all the open cars
    // and let the shared `boss_jobs::car` predicates decide on
    // `metadata.branch`. `crate::sor_client::all_open_cars` is that read — ONE
    // definition, the one `rerail::find_car`, `boss receipt` and
    // `boss channels` already use — and it pages on `total`, so a car
    // past page one is found too (a-limit-is-not-a-filter: 832
    // ship-a-change packets exist as of 2026-09-09).
    let parked = crate::sor_client::all_open_cars(&http).await?;
    // The car this park lands on, parked or opened at build start, must
    // end up carrying a proof — refused here, before any write, a dry
    // run included (backlog 031a3ca9).
    let parked_car = parked_car_for(&parked, branch);
    let existing = parked_car.or_else(|| building_car_for(&parked, branch));
    // A CAR THAT CLOSES A BUNDLE'S PARENT NAMES EVERY MEMBER (backlog
    // 1674441a), judged on the car AS IT WILL STAND (review a1f77195 N1):
    // a car opened at build start with `backlog_item` P and finished here
    // with no flag closed P unjudged, and a docked car carrying P and
    // every member was refused for a flag the refresh never writes (N2).
    // Each closing item is read here, keyed by its full id, before any
    // write — a dry run included — by `boss gate`'s own judgement.
    let (mut closes, named) = park_closing_items(backlog_item.as_deref(), existing);
    let mut read = std::collections::BTreeMap::new();
    for (_, id) in closes.iter_mut() {
        if let Some(packet) = crate::sor_client::api(
            &http,
            reqwest::Method::GET,
            &format!("/api/jobs/{id}"),
            None,
        )
        .await?
        {
            crate::gate::record_read(&mut read, id, &packet);
            if let Some(full) = packet
                .get("data")
                .unwrap_or(&packet)
                .get("id")
                .and_then(Value::as_str)
            {
                *id = full.to_string();
            }
        }
    }
    let closes: Vec<(String, &str)> = closes
        .iter()
        .map(|(words, id)| (words.clone(), id.as_str()))
        .collect();
    let named: Vec<&str> = named.iter().map(String::as_str).collect();
    let leaves = park_car_leaves(existing).map_err(anyhow::Error::msg)?;
    if let Some(why) = crate::gate::park_bundle_closure_refusal(&closes, &named, &leaves, &read) {
        bail!("{why}");
    }
    let proof = proof_for_park(gate_run, branch, existing, &requested_proof)?;
    if file_proof || parked_car.is_none() {
        // A manual park cannot place a pre-board hold. Every first
        // park checks the named item and any item an early car carries
        // (design 543c7ee1 Q1), including when proof came from the gate.
        let mut items = std::collections::BTreeSet::new();
        items.extend(backlog_item.as_deref());
        for field in ["backlog_item", "partial_item"] {
            if let Some(id) = existing
                .and_then(|car| car.get("metadata"))
                .and_then(|metadata| metadata.get(field))
                .and_then(Value::as_str)
            {
                items.insert(id);
            }
        }
        for id in items {
            let id = uuid::Uuid::parse_str(id)
                .map_err(|_| anyhow::anyhow!("boss park: invalid linked item id {id}"))?;
            let item = crate::sor_client::api(
                &http,
                reqwest::Method::GET,
                &format!("/api/jobs/{id}"),
                None,
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("boss park: could not read linked item {id}"))?;
            if crate::trust_boundary::declared(&item).is_some() {
                bail!("boss park: linked item {id} requires a hold and independent review");
            }
        }
    }
    if let Some(car) = parked_car {
        let id = car
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("parked car for {branch} has no id"))?
            .to_string();
        let id8 = &id[..8.min(id.len())];
        if dry {
            println!(
                "boss park: DRY would refresh the receipt on parked car {id8} \
                 (regate_receipt), not file a second"
            );
            // And the hold the refresh would place first: the review hold
            // it carries, or an unheld carrier's unproven carriage.
            let regate = boss_jobs::car::regate(car, &receipt, "", None);
            if let Some(hold) = regate.hold {
                println!(
                    "boss park: DRY would carry car {id8}'s review hold to {}: PATCH \
                     /api/jobs/{id}/steps/{}/metadata {}, only while it reads {}",
                    &receipt.head[..12.min(receipt.head.len())],
                    hold.step_id,
                    hold.body,
                    Value::Object(hold.judged)
                );
            } else if let Some(w) = regate.carriage {
                println!(
                    "boss park: DRY would HOLD car {id8} first: PATCH /api/jobs/{id}/steps/{}/\
                     metadata {}, only while it reads {}",
                    w.review_step,
                    w.body,
                    Value::Object(w.expect)
                );
            }
            return Ok(());
        }
        let note = format!(
            "re-gated in place: green at {} — receipt machine-copied to regate_receipt \
             by boss park; the frozen gate step stays as the original head's record",
            &receipt.head[..12.min(receipt.head.len())]
        );
        // Re-classify the channel from the current diff so the refreshed
        // car carries it like a fresh park (None if the diff won't resolve).
        let dc = crate::channels::delivery_channel_for(branch);
        // The re-gate's prose rides the job too (c30e6276): the steps
        // that hold the first park's words are frozen, and the car's
        // account of itself is what the operator reads.
        let mut extra = boss_jobs::car::regate_prose(summary, excludes, test, verified);
        // The tiers the re-gated diff touches (ba429e7f), re-read
        // beside the channel for the same reason the channel is.
        extra.extend(crate::channels::tier_stamps_for(branch));
        // The proof the green stated replaces the car's, as the
        // auto-park refresh does; a bare green writes none.
        extra.extend(proof.clone());
        refresh_in_place(
            &crate::car_retire::Http(&http),
            car,
            &receipt,
            &note,
            dc.as_deref(),
            extra,
            // File proof writes only over the car this park read.
            file_proof.then_some(car),
        )
        .await?;
        println!(
            "boss park: car {id8} was already parked for {branch} — receipt refreshed \
             (regate_receipt), no second car"
        );
        // The re-gate a red train owed the car, paid by this green or not
        // (backlog 316f50d4): decided on the car as read above, sent after
        // the receipt it answers, and landing only while the car still
        // carries the marker judged (review a1ae0317).
        let payment = boss_jobs::car::regate_owed_payment(car, &receipt, uuid::Uuid::new_v4());
        match crate::rerail::pay_owed_regate(&crate::car_retire::Http(&http), car, payment.as_ref())
            .await
        {
            Some(Ok(note)) => println!("boss park: {note}"),
            Some(Err(note)) => eprintln!("boss park: {note}"),
            None => {}
        }
        // A re-gate restates the route too: the item may still be
        // un-triaged from the first park, and a second pass over one
        // already routed writes nothing.
        if let (Some(item), Some(wire)) = (backlog_item.as_deref(), &route_wire) {
            route_linked_item(wire, item, &id, branch, "park", now).await;
        }
        return Ok(());
    }

    // A GREEN FINISHES THE CAR THE BUILDER OPENED; IT DOES NOT FILE A
    // TWIN (backlog be025b44). Now that `boss car open` files the packet
    // at build START, the commonest live state a park meets is BUILDING,
    // not parked — the car's `gate` step has not reported, so
    // `parked_car_for` above correctly answered `None`. Reading that as
    // "no car" is the exact mistake that filed three twins (d052afad,
    // 02165b1d, 6790175e) and it would file a fourth the day builders
    // start opening cars. `building_car_for` is the shared predicate,
    // keyed on `metadata.branch` like the rest (CLAUDE.md §9a).
    let building = building_car_for(&parked, branch).cloned();

    if dry {
        match &building {
            Some(c) => {
                let id = c.get("id").and_then(Value::as_str).unwrap_or("?");
                println!(
                    "boss park: DRY would FINISH car {} — open for {branch} since {} — \
                     not file a second",
                    &id[..8.min(id.len())],
                    c.pointer("/metadata/build_started_at")
                        .and_then(Value::as_str)
                        .unwrap_or("an unrecorded time")
                );
            }
            None => println!("boss park: DRY would file a car for {branch} carrying that receipt"),
        }
        return Ok(());
    }

    // Either the car already exists (opened at build start) or this park
    // files it. From there the two paths are identical: read the packet
    // back, then complete the steps it has not already completed.
    let car = match &building {
        Some(c) => c
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("the building car for {branch} has no id"))?
            .to_string(),
        None => {
            let owner =
                crate::owner::for_filing_at(&crate::sor_client::resolve_jobs_base(None)?).await;
            let mut body = car_body(branch, summary, backlog_item.as_deref(), None, &owner);
            if file_proof {
                for (key, value) in &proof {
                    if !value.is_null() {
                        body["metadata"][key.as_str()] = value.clone();
                    }
                }
            }
            let created =
                crate::sor_client::api(&http, reqwest::Method::POST, "/api/jobs", Some(body))
                    .await?;
            created
                .as_ref()
                .and_then(|c| c.get("data").unwrap_or(c).get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("jobs api did not return an id for the new car"))?
                .to_string()
        }
    };

    // The proof the green stated rides the car BEFORE its steps complete,
    // as the auto-park adopt writes it, so the car never stands at review
    // without it (backlog 031a3ca9). A bare green on a car that already
    // carries one writes nothing.
    if !proof.is_empty() && (building.is_some() || !file_proof) {
        merge_park_metadata(
            &crate::car_retire::Http(&http),
            &car,
            building.as_ref().filter(|_| file_proof),
            Value::Object(proof),
        )
        .await?;
    }

    let job = crate::sor_client::api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{car}"),
        None,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("could not read back car {car}"))?;

    // A review held before its gate finished follows this green too, as
    // the auto-park adopt and `boss rerail --finish` carry it (34d62912).
    if let Some(hold) = boss_jobs::car::carried_hold(&job, &receipt.head) {
        carry_review_hold(
            &crate::car_retire::Http(&http),
            &car,
            hold,
            &receipt.head,
            UNFINISHED,
        )
        .await?;
    }

    // The writes are decided in core, shared with the auto-park handler,
    // and SKIP whatever the open already completed — the step API refuses
    // a metadata write to a completed step, so re-sending `scope` would
    // 409 on every car a builder opened. Each is the evidence through the
    // step merge door, THEN a status-only PUT — a PUT carrying metadata
    // replaces the step's stored keys wholesale (backlog e39a9d2a).
    for w in finish_writes(&job, summary, excludes, test, verified, &receipt, now)
        .map_err(anyhow::Error::msg)?
    {
        crate::sor_client::api(
            &http,
            reqwest::Method::PATCH,
            &w.merge_path(&car),
            Some(w.metadata.clone()),
        )
        .await?;
        crate::sor_client::api(
            &http,
            reqwest::Method::PUT,
            &w.status_path(&car),
            Some(w.status_body),
        )
        .await?;
    }

    println!(
        "boss park: car {} {} at review — receipt copied, not retyped",
        &car[..8.min(car.len())],
        if building.is_some() {
            "FINISHED and parked"
        } else {
            "parked"
        }
    );

    // THE CAR IS THE ITEM'S BUILD — say so on the item, last, so a
    // failure here costs the routing and not the car.
    if let (Some(item), Some(wire)) = (backlog_item.as_deref(), &route_wire) {
        route_linked_item(wire, item, &car, branch, "park", now).await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROUTE_ITEM: &str = "a8941aac-2c7d-4223-b352-a3b41aa7756e";
    const ROUTE_CAR: &str = "eb34c0bd-0757-4210-ad08-ad0518ad6147";
    const TRIAGE_STEP: &str = "96086528-44e1-4dfc-90c0-fe58b8575c35";

    fn route_item(disposition: Value) -> String {
        json!({
            "id": ROUTE_ITEM,
            "kind": "backlog-item",
            "status": "open",
            "steps": [{"spec_slug":"triage","id":TRIAGE_STEP,"status":"ready","metadata":disposition}],
        })
        .to_string()
    }

    // -- a refresh carries the review hold it found (34d62912) ----------
    //
    // Against the REAL jobs router over an in-memory store (the fixture
    // `boss rerail --finish` is tested on), so the merge door itself
    // judges the write. The car is read by the query `all_open_cars`
    // sends, the row a live park decides on.

    const PARKED_BRANCH: &str = "feat/binding-plate-claims-lamps-car5";
    const REFRESHED_TO: &str = crate::rerail::tests::REFRESHED_TO;

    /// A car held by `review_md`, refreshed by a park onto the green at
    /// [`REFRESHED_TO`] with `race` landing on its review step after the
    /// park's read. The answer, and the car after.
    async fn refreshed(review_md: Value, race: Option<Value>) -> (Result<()>, Value) {
        use crate::car_retire::Door;
        let (base, car_id, step_id) = crate::rerail::tests::served_held_car(review_md).await;
        let wire = crate::rerail::tests::signed_wire(base);
        let cars = crate::train::rows(
            wire.send(
                reqwest::Method::GET,
                "/api/jobs?kind=ship-a-change&status=open&full=true&limit=500&offset=0",
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        let car = parked_car_for(&cars, PARKED_BRANCH).expect("the car is at the dock");
        if let Some(race) = race {
            wire.send(
                reqwest::Method::PATCH,
                &format!("/api/jobs/{car_id}/steps/{step_id}/metadata"),
                Some(race),
            )
            .await
            .unwrap();
        }
        let receipt = Receipt {
            raw: json!({"verdict": "green", "head": REFRESHED_TO, "mode": "full", "fails": []})
                .to_string(),
            head: REFRESHED_TO.into(),
            mode: "full".into(),
        };
        let extra = boss_jobs::car::regate_prose("now does x", "", "", "");
        let answer = refresh_in_place(&wire, car, &receipt, "re-gated", None, extra, None).await;
        let after = crate::car_retire::read_via(&wire, &car_id).await.unwrap();
        (answer, after)
    }

    fn review_md(car: &Value) -> Value {
        boss_jobs::car_release::review_step(car)
            .and_then(|s| s.get("metadata"))
            .cloned()
            .unwrap_or_default()
    }

    /// The defect: the receipt moved to the green's head and the hold
    /// stayed at the head the old review read.
    #[tokio::test]
    async fn a_park_refresh_carries_the_review_hold_to_the_green_head() {
        let held = crate::rerail::tests::held_review_md();
        let (answer, car) = refreshed(held.clone(), None).await;
        answer.expect("the refresh lands");
        let mut expected = held;
        expected[boss_jobs::car::HOLD_SHA] = json!(REFRESHED_TO);
        assert_eq!(review_md(&car), expected, "the head alone moved");
        assert!(
            car["metadata"]["regate_receipt"]
                .to_string()
                .contains(REFRESHED_TO)
        );
        assert_eq!(car["metadata"]["regate_summary"], "now does x");
    }

    /// A park carrying file proof refreshes the car through the conditional
    /// door, so another writer's proof landed after the park's read is never
    /// overwritten (backlog 031a3ca9). Car 1d27486b's guard, kept when main's
    /// hold-carrying refresh (34d62912) moved this write into
    /// [`refresh_in_place`]: a merge that kept main's plain PATCH dropped it.
    /// The control is the same guarded refresh with no race: it lands.
    #[tokio::test]
    async fn a_file_proof_refresh_refuses_a_car_whose_proof_moved_after_the_read() {
        use crate::car_retire::Door;
        use boss_jobs::car::PROOF_EXPECT;
        async fn guarded(race: Option<Value>) -> (Result<()>, Value) {
            let (base, car_id, _) = crate::rerail::tests::served_held_car(json!({})).await;
            let wire = crate::rerail::tests::signed_wire(base);
            let cars = crate::train::rows(
                wire.send(
                    reqwest::Method::GET,
                    "/api/jobs?kind=ship-a-change&status=open&full=true&limit=500&offset=0",
                    None,
                )
                .await
                .unwrap(),
            )
            .unwrap();
            let car = parked_car_for(&cars, PARKED_BRANCH)
                .expect("the car is at the dock")
                .clone();
            if let Some(race) = race {
                wire.send(
                    reqwest::Method::PATCH,
                    &format!("/api/jobs/{car_id}/metadata"),
                    Some(race),
                )
                .await
                .unwrap();
            }
            let receipt = Receipt {
                raw: json!({"verdict": "green", "head": REFRESHED_TO, "mode": "full", "fails": []})
                    .to_string(),
                head: REFRESHED_TO.into(),
                mode: "full".into(),
            };
            let extra = boss_jobs::car::regate_prose("now does x", "", "", "");
            let answer =
                refresh_in_place(&wire, &car, &receipt, "re-gated", None, extra, Some(&car)).await;
            (
                answer,
                crate::car_retire::read_via(&wire, &car_id).await.unwrap(),
            )
        }

        let (answer, landed) = guarded(None).await;
        answer.expect("the control: a guarded refresh of an unmoved car lands");
        assert!(
            landed["metadata"]["regate_receipt"]
                .to_string()
                .contains(REFRESHED_TO)
        );

        let (answer, after) = guarded(Some(json!({ PROOF_EXPECT: "moved" }))).await;
        assert!(
            answer.is_err(),
            "a proof moved after the read refuses the refresh"
        );
        assert!(
            after["metadata"].get("regate_receipt").is_none(),
            "nothing landed: {}",
            after["metadata"]
        );
        assert_eq!(after["metadata"][PROOF_EXPECT], "moved");
    }

    /// And `boss dispatch` then reads a car that owes a REVIEW, where the
    /// unmoved hold read as a repair still owed (backlog 31376c5f). The
    /// control is the same car and review before the refresh.
    #[tokio::test]
    async fn a_park_refresh_of_a_held_car_owes_a_review_and_not_a_repair() {
        let held_at = crate::rerail::tests::HELD_AT;
        const REVIEWER: &str = "8c30cbc7-0000-4000-8000-000000000000";
        let mut held = crate::rerail::tests::held_review_md();
        held.as_object_mut()
            .unwrap()
            .remove(boss_jobs::car::RELEASE);
        held["agent_run"] = json!(REVIEWER);
        let (answer, after) = refreshed(held.clone(), None).await;
        answer.expect("the refresh lands");
        let review = json!({
            "id": REVIEWER, "kind": "agent-run",
            "metadata": {
                "packet": after["id"], "step": boss_jobs::car::REVIEW_SLUG,
                "review": crate::review_verdict::review_record(
                    &after, held_at, "changes", "B1: wrong", "t"),
            },
        });
        let mut before = after.clone();
        for step in before["steps"].as_array_mut().unwrap() {
            step["metadata"] = held.clone();
        }
        // Asked at the head the hold names, the reading both dispatch
        // doors give a held car (`dispatch::review_head`).
        let owed = |car: &Value| {
            let held_at = boss_jobs::car_release::hold_sha(car).expect("a review hold");
            crate::dispatch::repair_owed_at_head(car, &review, held_at)
        };
        let repair = owed(&before).expect("the control: at the reviewed head a repair is owed");
        assert_eq!(repair.head, held_at);
        let why = owed(&after).expect_err("a review is owed");
        let offer = format!(
            "boss dispatch {} --step review",
            after["id"].as_str().unwrap()
        );
        assert_eq!(why.lines().last().map(str::trim), Some(offer.as_str()));
    }

    /// A HOLD THAT IS NOT A REVIEW'S IS NOT TOUCHED: a person's, a red
    /// train's and an unread diff's name no head, and a park refresh
    /// leaves every key of each where it was. A STOP placed over a review
    /// hold keeps its reason, its marker and its releaser; only the head
    /// of the review under it moves (8bd1bcf5), as at the other doors.
    #[tokio::test]
    async fn a_park_refresh_leaves_a_persons_a_red_trains_and_an_unread_diffs_hold_alone() {
        use boss_jobs::car::{HOLD_SHA, OPERATOR_STOP, RELEASER, judged_red_hold_head};
        let unread =
            crate::mutating_verb::Judgement::Unread("the car's head could not be read".into())
                .hold_reason()
                .expect("an unread diff holds");
        for hold in [
            json!({ "hold": "David reads this one first" }),
            json!({ "hold": "operator STOP", OPERATOR_STOP: true, RELEASER: "emp-david" }),
            json!({ "hold": judged_red_hold_head("34ee0219") }),
            json!({ "hold": unread }),
            json!({ "hold": "blank head", HOLD_SHA: "  " }),
        ] {
            let (answer, car) = refreshed(hold.clone(), None).await;
            answer.expect("the refresh lands");
            assert_eq!(review_md(&car), hold, "unchanged by the refresh");
            assert!(car["metadata"].get("regate_receipt").is_some(), "{hold}");
        }
        let mut stopped = json!({ "hold": "operator STOP", OPERATOR_STOP: true,
                                  RELEASER: "emp-david",
                                  HOLD_SHA: crate::rerail::tests::HELD_AT });
        let (answer, car) = refreshed(stopped.clone(), None).await;
        answer.expect("the refresh lands");
        stopped[HOLD_SHA] = json!(REFRESHED_TO);
        assert_eq!(review_md(&car), stopped);
    }

    /// The race: the hold this park read was released or replaced before
    /// it wrote. It refuses in words and writes nothing, so no `hold_sha`
    /// is left beside no hold and no person's hold is bound to a head a
    /// reviewer could release.
    #[tokio::test]
    async fn a_park_refresh_does_not_rebind_a_hold_that_moved_after_its_read() {
        use boss_jobs::car::{HOLD_SHA, OPERATOR_STOP};
        for race in [
            crate::rerail::tests::bare_release(),
            json!({ "hold": "David reads this one first", OPERATOR_STOP: true }),
            json!({ "hold": boss_jobs::car::judged_red_hold_head("34ee0219"), HOLD_SHA: null }),
        ] {
            let mut expected = crate::rerail::tests::held_review_md();
            let md = expected.as_object_mut().unwrap();
            md.extend(race.as_object().unwrap().clone());
            md.retain(|_, v| !v.is_null());
            let (answer, car) =
                refreshed(crate::rerail::tests::held_review_md(), Some(race.clone())).await;
            let said = format!("{:#}", answer.expect_err("the hold moved since the read"));
            assert!(
                said.contains("changed") && said.contains("Nothing was written"),
                "{said}"
            );
            assert_eq!(review_md(&car), expected, "{race}");
            assert!(car["metadata"].get("regate_receipt").is_none(), "{car}");
        }
    }

    // -- a carrier's refresh, where both holds meet (6e6ab9ac, 34d62912) --

    /// `review_md` on a carrier whose one fold was proved at `proved`.
    fn carrying(mut review_md: Value, proved: &str) -> Value {
        review_md[boss_jobs::car_fold::CARRIES] = json!({
            "ade746a1-772c-4699-a52e-e6a8152c0c08": {
                "branch": "fix/the-gate-builds-the-web-app-once",
                "claims": ["t1"], "head": proved } });
        review_md
    }

    /// BOTH HOLDS OWED: the review hold wins, moved to the green's head
    /// with its reason, and the carriage is not lost with it — the claims
    /// stand and no release lifts the hold at this head. Proved at this
    /// head, the same car's release is refused by no carriage.
    #[tokio::test]
    async fn a_park_refresh_owing_both_holds_carries_the_review_hold_and_keeps_the_carriage() {
        use boss_jobs::car::HOLD_SHA;
        let held_at = crate::rerail::tests::HELD_AT;
        let held = carrying(crate::rerail::tests::held_review_md(), held_at);
        let (answer, car) = refreshed(held.clone(), None).await;
        answer.expect("the refresh lands");
        let mut expected = held;
        expected[HOLD_SHA] = json!(REFRESHED_TO);
        assert_eq!(review_md(&car), expected, "the head alone moved");
        let why = boss_jobs::car_fold::refuse_release(&car).expect_err("unproven at this head");
        assert!(why.contains(REFRESHED_TO) && why.contains(held_at), "{why}");

        let proved = carrying(crate::rerail::tests::held_review_md(), REFRESHED_TO);
        let (answer, car) = refreshed(proved, None).await;
        answer.expect("the refresh lands");
        assert_eq!(review_md(&car)[HOLD_SHA], REFRESHED_TO);
        assert_eq!(boss_jobs::car_fold::refuse_release(&car), Ok(()));
    }

    /// A hold that is neither: a person's, a STOP, a red train's and an
    /// unread diff's on an unproven carrier keep every key, take no
    /// carriage reason and no head, and lift for no release.
    #[tokio::test]
    async fn a_park_refresh_of_an_unproven_carrier_leaves_every_other_hold_alone() {
        use boss_jobs::car::{OPERATOR_STOP, RELEASER, judged_red_hold_head};
        let unread =
            crate::mutating_verb::Judgement::Unread("the car's head could not be read".into())
                .hold_reason()
                .expect("an unread diff holds");
        for hold in [
            json!({ "hold": "David reads this one first" }),
            json!({ "hold": "operator STOP", OPERATOR_STOP: true, RELEASER: "emp-david" }),
            json!({ "hold": judged_red_hold_head("34ee0219") }),
            json!({ "hold": unread }),
        ] {
            let hold = carrying(hold, crate::rerail::tests::HELD_AT);
            let (answer, car) = refreshed(hold.clone(), None).await;
            answer.expect("the refresh lands");
            assert_eq!(review_md(&car), hold, "unchanged by the refresh");
            assert!(car["metadata"].get("regate_receipt").is_some(), "{hold}");
            assert!(
                boss_jobs::car_fold::refuse_release(&car).is_err(),
                "no release lifts it while the carriage is unproven: {hold}"
            );
        }
    }

    /// THE RACES. A carrier that owed both and was released after the
    /// read is refused with nothing written — and judged again, unheld,
    /// it takes the carriage hold, so neither protection falls between
    /// the two. One that owed the carriage hold alone, and which a person,
    /// a red train or a fold reached first, is refused the same way.
    #[tokio::test]
    async fn a_park_refresh_of_a_carrier_whose_review_step_moved_writes_nothing() {
        use boss_jobs::car::{OPERATOR_STOP, RELEASE, judged_red_hold_head};
        let held_at = crate::rerail::tests::HELD_AT;
        let after = |mut md: Value, race: &Value| {
            let m = md.as_object_mut().unwrap();
            m.extend(race.as_object().unwrap().clone());
            m.retain(|_, v| !v.is_null());
            md
        };
        let released = json!({ "hold": null, RELEASE: { "sha": held_at, "review": "7cb2438c" } });
        let both = carrying(crate::rerail::tests::held_review_md(), held_at);
        let unheld = carrying(json!({}), held_at);
        let claim = json!({ boss_jobs::car_fold::CARRIES: { "b1-another": {
            "branch": "fix/b", "claims": ["t2"], "head": held_at } } });
        for (before, race) in [
            (&both, crate::rerail::tests::bare_release()),
            (
                &both,
                json!({ "hold": "David reads this one first", OPERATOR_STOP: true }),
            ),
            (
                &unheld,
                json!({ "hold": "David reads this one first", OPERATOR_STOP: true }),
            ),
            (&unheld, json!({ "hold": judged_red_hold_head("34ee0219") })),
            (&unheld, claim),
        ] {
            let (answer, car) = refreshed(before.clone(), Some(race.clone())).await;
            let said = format!("{:#}", answer.expect_err("the step moved since the read"));
            assert!(
                said.contains("changed") && said.contains("Nothing was written"),
                "{said}"
            );
            assert_eq!(review_md(&car), after(before.clone(), &race), "{race}");
            assert!(car["metadata"].get("regate_receipt").is_none(), "{car}");
        }
        let (answer, car) = refreshed(after(both, &released), None).await;
        answer.expect("judged again, it lands");
        let why = boss_jobs::stranded::marked(&review_md(&car), "hold").expect("held");
        assert!(why.contains(REFRESHED_TO), "{why}");
        assert!(boss_jobs::car_fold::refuse_release(&car).is_err());
    }

    async fn route_requests(answers: Vec<(&str, String)>) -> (Vec<String>, Vec<String>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let answers: Vec<_> = answers
            .into_iter()
            .map(|(status, body)| (status.to_owned(), body))
            .collect();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                requests.push(crate::sor_client::stub::read_request(&mut socket).await);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            requests
        });
        let caller = crate::identity::resolve_from(Some("agent-test".into()), None);
        let wire = crate::steps::Wire::at(base, caller).unwrap();
        let at = "2026-11-26T19:00:00Z".parse().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut warnings = Vec::new();
            route_linked_item_with_warning(
                &wire,
                ROUTE_ITEM,
                ROUTE_CAR,
                "fix/example",
                "park",
                at,
                |line| warnings.push(line),
            )
            .await;
            (server.await.unwrap(), warnings)
        })
        .await
        .expect("routing should make exactly the scripted requests")
    }

    #[tokio::test]
    async fn manual_route_records_a_refused_completion_without_copying_its_body() {
        let (requests, warnings) = route_requests(vec![
            ("200 OK", route_item(json!({}))),
            ("204 No Content", String::new()),
            (
                "409 Conflict",
                json!({"code":"step_changed","detail":"Linked item note"}).to_string(),
            ),
            ("204 No Content", String::new()),
        ])
        .await;
        assert!(requests[0].starts_with(&format!("GET /api/jobs/{ROUTE_ITEM} ")));
        assert!(requests[1].starts_with(&format!(
            "PATCH /api/jobs/{ROUTE_ITEM}/steps/{TRIAGE_STEP}/metadata "
        )));
        assert!(
            requests[2].starts_with(&format!("PUT /api/jobs/{ROUTE_ITEM}/steps/{TRIAGE_STEP} "))
        );
        assert_eq!(request_body(&requests[2]), json!({"status":"completed"}));
        assert!(requests[3].starts_with(&format!("PATCH /api/jobs/{ROUTE_CAR}/metadata ")));
        assert_eq!(
            request_body(&requests[3]),
            json!({
                "manual_linked_item_routing_refusal": {
                    "item": ROUTE_ITEM, "verb": "park", "at": "2026-11-26T19:00:00Z",
                    "phase": "complete-triage", "refusal": {"category": "step_changed", "status": 409},
                    "triage_merge_acknowledged": true,
                }
            })
        );
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Linked item note"), "{warnings:?}");
    }

    #[tokio::test]
    async fn manual_route_stops_at_a_refused_merge_even_if_recording_also_fails() {
        let (requests, warnings) = route_requests(vec![
            ("200 OK", route_item(json!({}))),
            (
                "422 Unprocessable Content",
                json!({"error":"invalid disposition"}).to_string(),
            ),
            (
                "422 Unprocessable Content",
                json!({"error":"invalid witness"}).to_string(),
            ),
        ])
        .await;
        let body = request_body(&requests[2]);
        assert!(requests[2].starts_with(&format!("PATCH /api/jobs/{ROUTE_CAR}/metadata ")));
        assert_eq!(
            body["manual_linked_item_routing_refusal"]["phase"],
            "merge-triage"
        );
        assert_eq!(
            body["manual_linked_item_routing_refusal"]["triage_merge_acknowledged"],
            false
        );
        assert_eq!(
            body["manual_linked_item_routing_refusal"]["refusal"],
            json!({"category":"http-refusal","status":422})
        );
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("invalid disposition"), "{warnings:?}");
        assert!(warnings[1].contains("invalid witness"), "{warnings:?}");
    }

    #[tokio::test]
    async fn an_unread_linked_item_leaves_only_a_read_phase_witness() {
        let (requests, warnings) = route_requests(vec![
            ("200 OK", "not a Jobs packet".into()),
            ("204 No Content", String::new()),
        ])
        .await;
        assert!(requests[1].starts_with(&format!("PATCH /api/jobs/{ROUTE_CAR}/metadata ")));
        let body = request_body(&requests[1]);
        let receipt = &body["manual_linked_item_routing_refusal"];
        assert_eq!(receipt["phase"], "read-item");
        assert_eq!(receipt["triage_merge_acknowledged"], false);
        assert_eq!(receipt["refusal"], json!({"category":"invalid-response"}));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("the Jobs response did not identify the linked item"));
    }

    #[tokio::test]
    async fn successful_and_already_routed_items_leave_the_historical_receipt_alone() {
        let (requests, warnings) = route_requests(vec![
            ("200 OK", route_item(json!({}))),
            ("204 No Content", String::new()),
            ("204 No Content", String::new()),
        ])
        .await;
        assert!(requests[2].starts_with("PUT "));
        assert!(warnings.is_empty());
        let (requests, warnings) =
            route_requests(vec![("200 OK", route_item(json!({"disposition":"build"})))]).await;
        assert!(requests[0].starts_with("GET "));
        assert!(warnings.is_empty());
    }

    fn request_body(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    fn packet(branch: &str, verdict: Option<&str>, receipt: Option<&str>) -> Value {
        let mut step = json!({"title": "Record the receipt", "metadata": {}});
        if let Some(v) = verdict {
            step["metadata"]["verdict"] = json!(v);
        }
        if let Some(r) = receipt {
            step["metadata"]["receipt"] = json!(r);
        }
        json!({
            "kind": "gate-run",
            "metadata": {"branch": branch},
            "steps": [{"title": "Gate launched", "metadata": {}}, step],
        })
    }

    /// A PARKED car packet: open, no train stamp, review step ready.
    /// `subject_branch` is the branch it was FILED under — its subject —
    /// and `branch` the one it CARRIES, which `boss rerail` repoints and
    /// the shared predicates read. For an ordinary car the two are equal.
    fn car(id: &str, subject_branch: &str, branch: &str) -> Value {
        json!({
            "id": id,
            "kind": "ship-a-change",
            "status": "open",
            "subject": {"subject_kind": "custom", "id": subject_branch},
            "metadata": {"branch": branch},
            "steps": [{"spec_slug": "review", "title": boss_jobs::car::REVIEW,
                       "status": "ready"}],
        })
    }

    const HEAD: &str = "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8";
    const GREEN: &str = r#"{"verdict": "green", "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8", "mode": "full", "fails": []}"#;

    #[test]
    fn a_park_file_carries_missing_proof_on_a_bare_green() {
        let gate = packet("feat/x", Some("green"), Some(GREEN));
        let mut file_proof =
            boss_jobs::car::proof_intent(Some("echo proof:ok"), Some("proof:ok"), None);
        let proof = proof_for_park(&gate, "feat/x", None, &file_proof)
            .expect("the file supplies the missing proof");
        file_proof.insert(boss_jobs::car::PROOF_PROBE_UNPRODUCED.into(), Value::Null);
        assert_eq!(proof, file_proof);
        assert_eq!(receipt_for(&[gate], "feat/x", HEAD).unwrap().raw, GREEN);
    }

    #[test]
    fn a_hand_park_carries_the_submitted_gate_proof() {
        use boss_jobs::car::{PARK_PROOF_EVENT, PROOF_EVENT};
        use boss_jobs::gate_reservation::{LaunchIntent, SUBMISSION, Submission};

        let mut gate = packet("feat/x", Some("green"), Some(GREEN));
        let mut source = gate["metadata"].as_object().unwrap().clone();
        source.insert(PARK_PROOF_EVENT.into(), json!("settled.fixture"));
        let submission = serde_json::to_value(Submission {
            contract_version: 1,
            command: uuid::Uuid::new_v4(),
            submitted_by: "agent:fixture".into(),
            supervisor: "automation:fixture".into(),
            intent: LaunchIntent {
                contract_version: 1,
                packet: "fixture-packet".into(),
                namespace: "fixture".into(),
                name: "fixture-job".into(),
                head: HEAD.into(),
                mode: "full".into(),
                transition_generation: None,
                file_id: "fixture-file".into(),
                sha256: "a".repeat(64),
                size_bytes: 1,
            },
            source,
        })
        .unwrap();
        gate["metadata"][SUBMISSION] = submission.clone();
        gate["metadata"][boss_jobs::metadata_immutability::KEY][SUBMISSION] = submission;
        let proof = proof_for_park(&gate, "feat/x", None, &serde_json::Map::new())
            .expect("the selected gate supplied proof at submission");
        assert_eq!(proof[PROOF_EVENT], "settled.fixture");
    }

    #[test]
    fn file_proof_requires_readable_gate_source() {
        let mut gate = packet("feat/x", Some("green"), Some(GREEN));
        gate["metadata"][boss_jobs::gate_reservation::SUBMISSION] = json!({});
        let requested = boss_jobs::car::proof_intent(None, None, Some("settled.fixture"));
        let err = proof_for_park(&gate, "feat/x", None, &requested)
            .expect_err("an unreadable source cannot qualify file proof");
        assert!(err.to_string().contains("gate source"), "{err}");
    }

    #[test]
    fn file_proof_treats_cleared_legacy_hold_markers_as_unheld() {
        let requested = boss_jobs::car::proof_intent(None, None, Some("settled.fixture"));
        for marker in [json!(false), json!(" ")] {
            let mut gate = packet("feat/x", Some("green"), Some(GREEN));
            gate["metadata"]["hold"] = marker;
            let proof = proof_for_park(&gate, "feat/x", None, &requested)
                .expect("the shared hold convention treats this marker as cleared");
            let mut expected = requested.clone();
            expected.insert(boss_jobs::car::PROOF_PROBE_UNPRODUCED.into(), Value::Null);
            assert_eq!(proof, expected);
        }
    }

    #[test]
    fn a_park_file_cannot_override_recorded_proof_or_park_a_held_green() {
        use boss_jobs::car::{PARK_PROOF_EVENT, PROOF_EVENT, proof_intent};
        let experimental = proof_intent(Some("echo proof:ok"), Some("proof:ok"), None);
        let bare = packet("feat/x", Some("green"), Some(GREEN));
        let mut gate_with_proof = bare.clone();
        gate_with_proof["metadata"][PARK_PROOF_EVENT] = json!("an observed event");
        let mut car_with_proof = car("c1", "feat/x", "feat/x");
        car_with_proof["metadata"][PROOF_EVENT] = json!("an observed event");
        let mut held = bare.clone();
        held["metadata"]["hold"] = json!("await the operator");
        for (gate, existing, message) in [
            (&gate_with_proof, None, "gate receipt already names"),
            (&bare, Some(&car_with_proof), "car already names"),
            (&held, None, "gate is held"),
        ] {
            let err = proof_for_park(gate, "feat/x", existing, &experimental).expect_err(message);
            assert!(err.to_string().contains(message), "{err}");
        }
    }

    /// THE REFUSAL NAMES A DOOR THAT ACCEPTS THE READER'S CASE (backlog
    /// 6aba2abd). The unproven-park text told every reader that `boss
    /// park --park-file` fixes a green without proof, and this verb then
    /// refuses that file for a held green and for a car already parked
    /// (three reviews of car 1d27486b). Judged against the door itself:
    /// the refusal names the file park exactly where the same call with a
    /// file proof is accepted, and every case names the park-flagged gate,
    /// which accepts them all.
    #[test]
    fn the_unproven_refusal_names_the_file_park_only_where_it_is_accepted() {
        const FILE_PARK: &str = "boss park <branch> --park-file <path>";
        let none = serde_json::Map::new();
        let file = boss_jobs::car::proof_intent(Some("echo proof:ok"), Some("proof:ok"), None);
        let bare = packet("feat/x", Some("green"), Some(GREEN));
        let mut held = bare.clone();
        held["metadata"]["hold"] = json!("await the operator");
        let parked = car("c1", "feat/x", "feat/x");
        let mut building = car("c2", "feat/x", "feat/x");
        building["steps"] = json!([
            {"spec_slug": "gate", "title": boss_jobs::car::GATE, "status": "ready"},
            {"spec_slug": "review", "title": boss_jobs::car::REVIEW, "status": "pending"}
        ]);
        let cases = [
            (&bare, None, "an unheld green with no car"),
            (
                &bare,
                Some(&building),
                "an unheld green whose car is building",
            ),
            (&held, None, "a held green"),
            (&bare, Some(&parked), "a car already parked"),
            (&held, Some(&parked), "a held green of a parked car"),
        ];
        let mut named = 0;
        for (gate, existing, case) in cases {
            let refused = proof_for_park(gate, "feat/x", existing, &none)
                .expect_err(case)
                .to_string();
            let accepted = proof_for_park(gate, "feat/x", existing, &file).is_ok();
            assert_eq!(
                refused.contains(FILE_PARK),
                accepted,
                "{case}: the file park is named only where it is accepted: {refused}"
            );
            assert!(
                refused.contains("boss gate <branch> --park-probe"),
                "{case}: a park-flagged gate accepts every case: {refused}"
            );
            named += usize::from(accepted);
        }
        assert_eq!(named, 2, "the two unheld greens with no parked car");
    }

    #[test]
    fn file_proof_cannot_overwrite_an_intent_changed_after_the_read() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        use boss_jobs::car::{PROOF_EVENT, PROOF_EXPECT, PROOF_PROBE};
        let mut current = car("c1", "feat/x", "feat/x");
        current["metadata"][PROOF_PROBE] = Value::Null;
        let command = park_patch_command(
            &current,
            boss_jobs::car::proof_intent(None, None, Some("a settled review")),
        );
        assert!(command.validate().is_ok());
        for key in [PROOF_EXPECT, PROOF_EVENT] {
            assert!(!command.expected[key].present, "{key} was absent");
        }
        assert!(command.expected[PROOF_PROBE].present);
        assert_eq!(command.expected[PROOF_PROBE].value, Value::Null);
        assert_eq!(command.expected["branch"].value, "feat/x");

        let mut job = Job::new(
            "ship-a-change",
            Subject::new("custom", "feat/x"),
            "a car",
            "operator",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = current["metadata"].clone();
        assert!(command.matches(&job));
        job.metadata[PROOF_EVENT] = json!("a different settled review");
        assert!(!command.matches(&job));
    }

    /// A HAND PARK IS A PARK DOOR (backlog 031a3ca9): it files, finishes
    /// or refreshes a car. With no file proof, it
    /// carries the proof the green it copies stated, keeps the one the
    /// car already holds, and refuses when there is neither.
    #[test]
    fn a_hand_park_carries_the_greens_proof_and_refuses_a_car_with_none() {
        let bare = packet("feat/x", Some("green"), Some(GREEN));
        let none = serde_json::Map::new();
        let e = proof_for_park(&bare, "feat/x", None, &none)
            .expect_err("a bare green files an unprovable car")
            .to_string();
        assert!(e.contains(boss_jobs::car::UNPROVEN_PARK), "{e}");
        let unprobed = car("c1", "feat/x", "feat/x");
        assert!(proof_for_park(&bare, "feat/x", Some(&unprobed), &none).is_err());

        let mut probed_car = unprobed.clone();
        probed_car["metadata"][boss_jobs::car::PROOF_PROBE] = json!("echo ok");
        probed_car["metadata"][boss_jobs::car::PROOF_EXPECT] = json!("ok");
        let kept = proof_for_park(&bare, "feat/x", Some(&probed_car), &none)
            .expect("the car's own probe stands");
        assert!(kept.is_empty(), "a bare green writes no proof: {kept:?}");

        let mut stated = bare.clone();
        stated["metadata"][boss_jobs::car::PARK_PROBE] = json!("git show HEAD:a | grep -c b");
        stated["metadata"][boss_jobs::car::PARK_EXPECT] = json!("1");
        let carried = proof_for_park(&stated, "feat/x", None, &none).expect("a stated probe parks");
        assert_eq!(
            carried[boss_jobs::car::PROOF_PROBE],
            "git show HEAD:a | grep -c b"
        );
        assert_eq!(carried[boss_jobs::car::PROOF_EXPECT], "1");
    }

    #[test]
    fn a_hand_park_keeps_the_gates_sample_when_the_file_matches_its_proof() {
        use boss_jobs::car::{
            PARK_EXPECT, PARK_PROBE, PARK_PROBE_UNPRODUCED, PROOF_PROBE_UNPRODUCED, proof_intent,
        };
        let sample = json!([{ "kind": "maintenance-run", "key": "result", "sampled": 40 }]);
        let mut gate = packet("feat/x", Some("green"), Some(GREEN));
        gate["metadata"][PARK_PROBE] = json!("echo proof");
        gate["metadata"][PARK_EXPECT] = json!("proof");
        gate["metadata"][PARK_PROBE_UNPRODUCED] = sample.clone();
        let file = proof_intent(Some("echo proof"), Some("proof"), None);
        let proof = proof_for_park(&gate, "feat/x", None, &file)
            .expect("a diagnostic does not change the stated proof");
        assert_eq!(proof.get(PROOF_PROBE_UNPRODUCED), Some(&sample));
    }

    #[test]
    fn a_green_receipt_is_copied_verbatim_not_rebuilt() {
        let ps = vec![packet("feat/x", Some("green"), Some(GREEN))];
        let r = receipt_for(&ps, "feat/x", HEAD).unwrap();
        assert_eq!(
            r.raw, GREEN,
            "the receipt must survive byte-for-byte — rebuilding it from parts is the \
             transcription this verb exists to remove"
        );
        assert_eq!(r.head, "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8");
        assert_eq!(r.mode, "full");
    }

    /// THE WIDE RECEIPT, alongside the four-field one above.
    ///
    /// The gate runner reduced `infra/gate.sh`'s account of a run to
    /// `{verdict, head, mode, fails}` before reporting it until
    /// 2026-09-09; it now reports the whole thing. `boss park` copies the
    /// receipt VERBATIM onto the car's gate step and reads only `head`
    /// and `mode` out of it, so the widening must change nothing here —
    /// which is exactly the sort of claim worth a test rather than a
    /// reading.
    #[test]
    fn a_wide_receipt_is_copied_verbatim_too() {
        const WIDE: &str = r#"{"verdict":"green","mode":"auto","scope":"","head":"e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8","dirty":false,"host":"gate-runner-abc","ci":true,"free_gb":91,"unverifiable":[],"report":{"attempts":4,"waited_s":63,"sor_unreachable":true},"checks":[{"name":"fmt","result":"pass","seconds":3}]}"#;
        let ps = vec![packet("feat/x", Some("green"), Some(WIDE))];
        let r = receipt_for(&ps, "feat/x", HEAD).unwrap();
        assert_eq!(r.raw, WIDE, "the whole receipt rides the car, unrebuilt");
        assert_eq!(r.head, "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8");
        assert_eq!(r.mode, "auto");
    }

    /// `boss park` and `boss rerail --finish` both take their receipt
    /// through `receipt_for`, so it asks the same question the auto-park
    /// handler does (`boss_jobs::car::declared_no_estate`, backlog
    /// 3e63662c): a green whose receipt declares no estate made none of
    /// its live comparisons and is refused, naming the declaration.
    #[test]
    fn a_green_whose_receipt_declares_no_estate_is_refused() {
        const DECLARED: &str = r#"{"verdict":"green","head":"e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8","mode":"full","estate":{"declared":"none","live_not_run":["a-car-stays-under-the-edit-level"]}}"#;
        let ps = vec![packet("feat/x", Some("green"), Some(DECLARED))];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(
            e.contains("estate") && e.contains("a-car-stays-under-the-edit-level"),
            "refused, naming the declaration and what it skipped: {e}"
        );
    }

    #[test]
    fn a_branch_with_no_gate_is_refused() {
        let ps = vec![packet("other", Some("green"), Some(GREEN))];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(e.contains("no gate-run packet"), "{e}");
        assert!(
            e.contains("boss gate feat/x"),
            "the refusal must say what to do: {e}"
        );
    }

    #[test]
    fn a_gate_still_running_is_refused() {
        let ps = vec![packet("feat/x", None, None)];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(e.contains("has not reported yet"), "{e}");
    }

    /// THE RULE THE VERB EXISTS TO ENFORCE: no receipt, no ride.
    #[test]
    fn a_red_or_lost_gate_is_refused_and_the_receipt_is_shown() {
        for verdict in ["failed", "lost"] {
            let raw =
                format!(r#"{{"verdict": "{verdict}", "head": "{HEAD}", "fails": ["clippy"]}}"#);
            let ps = vec![packet("feat/x", Some(verdict), Some(&raw))];
            let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
            assert!(e.contains(&format!("is `{verdict}`")), "{e}");
            assert!(
                e.contains("clippy"),
                "the refusal must show the receipt, or the reader has to go find it: {e}"
            );
        }
    }

    /// A receipt with no sha vouches for nothing — the symbolic-ref
    /// fallback that produced exactly this on 2026-08-27.
    #[test]
    fn a_receipt_naming_no_head_is_refused() {
        let raw = r#"{"verdict": "green", "head": "origin/feat/x", "mode": "full"}"#;
        let ps = vec![packet("feat/x", Some("green"), Some(raw))];
        // head_now empty = the branch head could not be resolved.
        let e = receipt_for(&ps, "feat/x", "").unwrap_err().to_string();
        assert!(e.contains("names no head"), "{e}");
    }

    /// A re-gate files a second packet for the same branch. What decides
    /// is which packet vouches for the CURRENT head — not which is newer,
    /// and emphatically not which the API happened to list last.
    #[test]
    fn a_red_gate_on_the_current_head_is_not_rescued_by_an_older_green() {
        let red = format!(r#"{{"verdict": "failed", "head": "{HEAD}", "fails": ["fmt"]}}"#);
        let old_green = r#"{"verdict": "green", "head": "1111111111111111111111111111111111111111", "mode": "full"}"#;
        let ps = vec![
            packet("feat/x", Some("green"), Some(old_green)),
            packet("feat/x", Some("failed"), Some(&red)),
        ];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(
            e.contains("is `failed`"),
            "a green for a DIFFERENT commit must not vouch for this one: {e}"
        );
    }

    #[test]
    fn a_short_id_resolves_to_the_one_job_it_names() {
        let js = vec![
            json!({"id": "20dfcb03-1616-4b8d-8a7a-d1e34ff96486"}),
            json!({"id": "de6f0c06-a341-4445-9f47-399dc27a60fb"}),
        ];
        assert_eq!(
            resolve_job_id(&js, "20dfcb03").unwrap(),
            "20dfcb03-1616-4b8d-8a7a-d1e34ff96486"
        );
    }

    #[test]
    fn a_full_id_passes_through_without_a_lookup() {
        let full = "de6f0c06-a341-4445-9f47-399dc27a60fb";
        assert_eq!(resolve_job_id(&[], full).unwrap(), full);
    }

    /// THE PACKET THIS COULD NOT NAME (381a4872).
    ///
    /// The candidate list used to be `kind=backlog-item` alone, so a car
    /// answering a piece of David's own feedback was refused — and the
    /// refusal said the id names no Job, which is the opposite of what
    /// was wrong. Now both kinds are concatenated before resolving, so a
    /// user-feedback id resolves like any other.
    #[test]
    fn a_user_feedback_id_resolves_like_a_backlog_id() {
        let candidates = vec![
            json!({"id": "20dfcb03-1616-4b8d-8a7a-d1e34ff96486", "kind": "backlog-item"}),
            json!({"id": "898761cb-3e49-4494-a812-d3ab5fa4bd69", "kind": "user-feedback"}),
        ];
        assert_eq!(
            resolve_job_id(&candidates, "898761cb").unwrap(),
            "898761cb-3e49-4494-a812-d3ab5fa4bd69"
        );
    }

    /// Concatenating the two lists means a prefix can now collide ACROSS
    /// kinds. That has to stay an error: picking one is how the wrong
    /// packet gets linked, and the whole point of the edge is that it is
    /// ref-checked.
    #[test]
    fn a_prefix_matching_both_kinds_is_ambiguous_not_guessed() {
        let candidates = vec![
            json!({"id": "abc12345-1616-4b8d-8a7a-d1e34ff96486", "kind": "backlog-item"}),
            json!({"id": "abc12345-3e49-4494-a812-d3ab5fa4bd69", "kind": "user-feedback"}),
        ];
        let err = resolve_job_id(&candidates, "abc12345")
            .expect_err("a prefix matching two packets must not resolve");
        assert!(
            err.to_string().contains("matches 2 Jobs"),
            "the error must say how many it matched: {err}"
        );
    }

    /// The line a park prints when it routes the packet its car links
    /// names that packet by the KIND read off it. Until 2026-09-14 the
    /// word `backlog-item` was a literal in the format string, and the
    /// same day `user-feedback` joined `TRIAGEABLE_KINDS`, so a routed
    /// feedback packet was announced as a backlog-item (a452b11a).
    #[test]
    fn a_routed_feedback_packet_is_named_by_its_own_kind() {
        let feedback = json!({
            "id": "9827c699-3e49-4494-a812-d3ab5fa4bd69",
            "kind": "user-feedback",
        });
        let line = routed_line("park", &feedback);
        assert!(
            line.starts_with("boss park: user-feedback 9827c699 routed to `build`"),
            "{line}"
        );
        assert!(!line.contains("backlog-item"), "{line}");
        // A backlog item still reads as one, under the verb that ran.
        let item = json!({
            "id": "a452b11a-d634-478a-bbe1-9984210e1325",
            "kind": "backlog-item",
        });
        let line = routed_line("car", &item);
        assert!(
            line.starts_with("boss car: backlog-item a452b11a routed to `build`"),
            "{line}"
        );
        // A packet with no kind on it is still named, not guessed at.
        assert_eq!(
            packet_name(&json!({"id": "abc12345-1616-4b8d-8a7a-d1e34ff96486"})),
            "packet abc12345"
        );
    }

    /// The failure this exists to prevent: an id typed from memory that
    /// looks right and names nothing.
    #[test]
    fn an_id_that_names_nothing_is_refused() {
        let js = vec![json!({"id": "20dfcb03-1616-4b8d-8a7a-d1e34ff96486"})];
        let e = resolve_job_id(&js, "a5f7beef").unwrap_err().to_string();
        assert!(e.contains("no Job whose id starts with"), "{e}");
        assert!(
            e.contains("from memory"),
            "the refusal should name the habit: {e}"
        );
    }

    /// Two candidates must be an error, never a pick.
    #[test]
    fn an_ambiguous_prefix_is_refused_and_lists_the_candidates() {
        let js = vec![
            json!({"id": "20dfcb03-1616-4b8d-8a7a-d1e34ff96486"}),
            json!({"id": "20dfcb03-9999-4b8d-8a7a-d1e34ff96486"}),
        ];
        let e = resolve_job_id(&js, "20dfcb03").unwrap_err().to_string();
        assert!(e.contains("matches 2 Jobs"), "{e}");
        assert!(e.contains("9999"), "the candidates must be listed: {e}");
    }

    /// THE BUG THIS VERB SHIPPED WITH, AND THE FIX FOR IT.
    ///
    /// On 2026-08-28 `boss park` parked a car on a receipt for a commit
    /// two rebases old. The cause was ordering: the code took the LAST
    /// matching packet, the API returns newest-FIRST, and the unit test
    /// happened to craft a list where those agreed. Comparing the
    /// receipt to the branch head does not depend on ordering at all.
    #[test]
    fn a_receipt_for_a_commit_that_is_no_longer_the_tip_is_refused() {
        let ps = vec![packet("feat/x", Some("green"), Some(GREEN))];
        let moved = "7ed20bbf9d4d75c12b6e89569494e22d994b3f4b";
        let e = receipt_for(&ps, "feat/x", moved).unwrap_err().to_string();
        assert!(e.contains("vouches for its current head"), "{e}");
        assert!(
            e.contains("re-gate"),
            "the refusal must say how to fix it: {e}"
        );
    }

    /// Ordering must not decide the outcome: whichever way round the
    /// packets arrive, the one matching the branch head is the one used.
    #[test]
    fn the_packet_matching_the_head_wins_regardless_of_list_order() {
        let stale = r#"{"verdict": "green", "head": "1111111111111111111111111111111111111111", "mode": "full"}"#;
        for order in 0..2 {
            let mut ps = vec![
                packet("feat/x", Some("green"), Some(GREEN)),
                packet("feat/x", Some("green"), Some(stale)),
            ];
            if order == 1 {
                ps.reverse();
            }
            let r = receipt_for(&ps, "feat/x", HEAD)
                .unwrap_or_else(|e| panic!("order {order} failed: {e}"));
            assert_eq!(r.head, HEAD, "order {order} picked the wrong packet");
        }
    }

    /// A dead `lost` packet naming the branch head must not shadow the
    /// real green that followed it (ed7f1355: a refused launch left an
    /// orphan whose hand-closed receipt matched first in API order, and
    /// unblocking the true verdict meant editing a closed packet).
    #[test]
    fn a_lost_packet_on_the_same_head_does_not_shadow_the_green() {
        let lost = format!(
            r#"{{"verdict": "lost", "head": "{HEAD}", "mode": "", "fails": ["launch refused"]}}"#
        );
        for order in 0..2 {
            let mut ps = vec![
                packet("feat/x", Some("lost"), Some(&lost)),
                packet("feat/x", Some("green"), Some(GREEN)),
            ];
            if order == 1 {
                ps.reverse();
            }
            let r = receipt_for(&ps, "feat/x", HEAD)
                .unwrap_or_else(|e| panic!("order {order} failed: {e}"));
            assert_eq!(r.head, HEAD, "order {order}");
        }
        // ...and with NO green on record, the lost verdict still refuses
        // with its honest no-evidence message.
        let ps = vec![packet("feat/x", Some("lost"), Some(&lost))];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(e.contains("`lost`"), "{e}");
    }

    /// A gate-run packet with an id and the instant it opened, as the
    /// list rows carry them (the `opened_at` column, backlog 6c2eba00).
    fn run_at(id: &str, opened_at: &str, verdict: &str, receipt: &str) -> Value {
        let mut p = packet("feat/x", Some(verdict), Some(receipt));
        p["id"] = json!(id);
        p["opened_at"] = json!(opened_at);
        p
    }

    const G: &str = "67676767-0000-4000-8000-000000000001";
    const N: &str = "4e4e4e4e-0000-4000-8000-000000000002";

    fn red_at_head() -> String {
        format!(r#"{{"verdict": "failed", "head": "{HEAD}", "mode": "full", "fails": ["test"]}}"#)
    }

    /// THE NEWEST VERDICT FOR A HEAD STANDS (backlog 81e5fee6, review
    /// 08805508 N1). Green G at H, then a later gate N at the SAME H
    /// failed: preferring any green at the head let G's older word
    /// override N's newer one, through `boss park` and `boss rerail
    /// --finish` alike. Whichever way the API lists them, N decides, and
    /// the refusal names it.
    #[test]
    fn a_newer_red_at_the_head_is_not_overridden_by_an_older_green() {
        let red = red_at_head();
        for order in 0..2 {
            let mut ps = vec![
                run_at(G, "2026-11-11T10:00:00Z", "green", GREEN),
                run_at(N, "2026-11-11T11:00:00Z", "failed", &red),
            ];
            if order == 1 {
                ps.reverse();
            }
            let e = receipt_for(&ps, "feat/x", HEAD)
                .expect_err("a newer red at the head must refuse")
                .to_string();
            assert!(e.contains("is `failed`"), "order {order}: {e}");
            assert!(e.contains(N), "order {order}: names the red gate-run: {e}");
        }
    }

    /// ...and the other way round is a re-gate after a red (a flake, a
    /// fix to the gate rather than the branch): the NEWER green stands.
    #[test]
    fn a_newer_green_at_the_head_stands_over_an_older_red() {
        let red = red_at_head();
        for order in 0..2 {
            let mut ps = vec![
                run_at(N, "2026-11-11T10:00:00Z", "failed", &red),
                run_at(G, "2026-11-11T11:00:00Z", "green", GREEN),
            ];
            if order == 1 {
                ps.reverse();
            }
            let r = receipt_for(&ps, "feat/x", HEAD)
                .unwrap_or_else(|e| panic!("order {order} failed: {e}"));
            assert_eq!(r.raw, GREEN, "order {order}");
        }
    }

    /// A LINT DELTA IS NOT A CAR'S GATE (backlog ce60b5c6). The dock runs
    /// main's changed lints against a parked car's own head — #1850's one
    /// lint is the measured case — and that green sits on the car's branch
    /// at the car's head. It must never become the receipt `boss park` or
    /// `boss rerail --finish` copies onto a car, however new it is, and
    /// its red must not shadow the full green it was never a test of. A
    /// branch with only a delta on record has no car gate to copy.
    #[test]
    fn a_lint_delta_at_the_head_is_never_a_cars_receipt() {
        let delta = |verdict: &str| {
            format!(
                r#"{{"verdict": "{verdict}", "head": "{HEAD}", "mode": "lints",
                    "lints": {{"main": "da7f747e5375a6679adeac533c960ee5b4a56ee2"}},
                    "checks": [{{"name": "the-controls-are-bounded-verbs", "result": "pass", "seconds": 4}}]}}"#
            )
        };
        let (green, red) = (delta("green"), delta("failed"));
        for newer in [&green, &red] {
            let verdict = if newer == &green { "green" } else { "failed" };
            let ps = vec![
                run_at(G, "2026-11-19T10:00:00Z", "green", GREEN),
                run_at(N, "2026-11-19T17:00:00Z", verdict, newer),
            ];
            let r = receipt_for(&ps, "feat/x", HEAD)
                .unwrap_or_else(|e| panic!("a {verdict} delta shadowed the car's gate: {e}"));
            assert_eq!(
                r.raw, GREEN,
                "the full gate stands, not the {verdict} delta"
            );
        }
        let only = vec![run_at(N, "2026-11-19T17:00:00Z", "green", &green)];
        let e = receipt_for(&only, "feat/x", HEAD)
            .expect_err("a delta alone is no receipt")
            .to_string();
        assert!(e.contains("lint delta"), "{e}");
    }

    /// NOR IS A MEASUREMENT (review a364d8bb F1): a gate launched for its
    /// reading alone sits on the branch at the head, and whatever it said
    /// the change's own verdict decides, listed and launched either way.
    #[test]
    fn a_measurement_at_the_head_is_never_a_cars_receipt() {
        const M: &str = "33333333-0000-4000-8000-000000000003";
        let word = |v: &str| {
            format!(r#"{{"verdict": "{v}", "head": "{HEAD}", "mode": "auto", "fails": []}}"#)
        };
        let measured = |at: &str, v: &str| {
            let mut run = run_at(M, at, v, &word(v));
            run["metadata"] = crate::gate::measurement::accepted("feat/x", HEAD);
            run
        };
        for change in ["green", "failed", "lost"] {
            for reading in ["green", "failed", "lost"] {
                for (at, reversed) in [
                    ("2026-11-11T09:00:00Z", false),
                    ("2026-11-11T09:00:00Z", true),
                    ("2026-11-11T11:00:00Z", false),
                    ("2026-11-11T11:00:00Z", true),
                ] {
                    let case = format!("{change}, measured {reading} at {at}, {reversed}");
                    let mut ps = vec![
                        run_at(G, "2026-11-11T10:00:00Z", change, &word(change)),
                        measured(at, reading),
                    ];
                    if reversed {
                        ps.reverse();
                    }
                    match selected_receipt(&ps, "feat/x", HEAD) {
                        Ok((r, run)) => {
                            assert_eq!(change, "green", "{case}");
                            assert_eq!(r.raw, word("green"), "{case}");
                            assert_eq!(run["id"], G, "{case}");
                        }
                        Err(e) => {
                            let e = e.to_string();
                            assert_ne!(change, "green", "{case}: {e}");
                            assert!(
                                e.contains(&format!("is `{change}`, not green (gate-run {G})")),
                                "{case}: {e}"
                            );
                            assert!(e.contains(M), "{case} says what it left out: {e}");
                        }
                    }
                }
            }
        }

        // With nothing else on record there is no gate to copy, and the
        // refusal says why the reading is not one and what to run.
        for reading in ["green", "failed", "lost"] {
            let only = [measured("2026-11-11T11:00:00Z", reading)];
            let e = receipt_for(&only, "feat/x", HEAD).unwrap_err().to_string();
            for part in ["measurement", M, "`boss gate feat/x`"] {
                assert!(e.contains(part), "{reading}, {part}: {e}");
            }
            assert!(!e.contains("not reported yet"), "{e}");
        }
        // Beside the change's own running gate, that gate is waited for.
        let mut running = run_at(G, "2026-11-11T12:00:00Z", "green", GREEN);
        running["steps"] = json!([]);
        let ps = [running, measured("2026-11-11T11:00:00Z", "green")];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(e.contains("has not reported yet") && e.contains(M), "{e}");
    }

    /// A gate whose record says two purposes is no car's receipt either
    /// (review ef4e3a03 F1): the newest word at the head, it is refused by
    /// name, and behind a newer gate of the change it decides nothing.
    #[test]
    fn a_gate_of_unclear_purpose_is_refused_by_name() {
        const U: &str = "44444444-0000-4000-8000-000000000004";
        let word = |v: &str| {
            format!(r#"{{"verdict": "{v}", "head": "{HEAD}", "mode": "auto", "fails": []}}"#)
        };
        let change = run_at(G, "2026-11-11T10:00:00Z", "green", &word("green"));
        for md in crate::gate::measurement::unclear("feat/x", HEAD) {
            let unclear = |at: &str, v: &str| {
                let mut run = run_at(U, at, v, &word(v));
                run["metadata"] = md.clone();
                run
            };
            for said in ["green", "failed"] {
                let newer = unclear("2026-11-11T11:00:00Z", said);
                for head in [HEAD, "unknown"] {
                    let e = receipt_for(std::slice::from_ref(&newer), "feat/x", head)
                        .expect_err("alone it vouches for nothing")
                        .to_string();
                    assert!(e.contains(U) && e.contains("unclear"), "{said}: {e}");
                }
                for ps in [
                    [change.clone(), newer.clone()],
                    [newer.clone(), change.clone()],
                ] {
                    let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
                    assert!(e.contains(U) && e.contains("unclear"), "{said}: {e}");
                }
                let ps = [unclear("2026-11-11T09:00:00Z", said), change.clone()];
                let (_, run) = selected_receipt(&ps, "feat/x", HEAD).unwrap();
                assert_eq!(run["id"], G, "{said}, then the change's own gate");
            }
        }
    }

    /// A `lost` verdict says nothing about the code, so it is never the
    /// newest WORD while a real verdict exists at the head: a lost run
    /// opened after the green still does not shadow it (ed7f1355 kept).
    #[test]
    fn a_newer_lost_at_the_head_does_not_shadow_the_green() {
        let lost = format!(
            r#"{{"verdict": "lost", "head": "{HEAD}", "mode": "", "fails": ["runner died"]}}"#
        );
        for order in 0..2 {
            let mut ps = vec![
                run_at(G, "2026-11-11T10:00:00Z", "green", GREEN),
                run_at(N, "2026-11-11T11:00:00Z", "lost", &lost),
            ];
            if order == 1 {
                ps.reverse();
            }
            let r = receipt_for(&ps, "feat/x", HEAD)
                .unwrap_or_else(|e| panic!("order {order} failed: {e}"));
            assert_eq!(r.raw, GREEN, "order {order}");
        }
    }

    /// A REUSED packet keeps the `opened_at` of the run that filed it and
    /// died, so its own launch is the later stamp (`launching_at`,
    /// `launched_at`). A red launched onto a reused packet after the green
    /// is newer evidence, though the packet opened first.
    #[test]
    fn a_reused_packet_is_as_new_as_its_latest_launch() {
        let red = red_at_head();
        let mut reused = run_at(N, "2026-11-11T09:00:00Z", "failed", &red);
        reused["metadata"][crate::gate::LAUNCHING_AT] = json!("2026-11-11T11:00:00Z");
        let ps = vec![run_at(G, "2026-11-11T10:00:00Z", "green", GREEN), reused];
        let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
        assert!(e.contains(N), "{e}");
    }

    /// A green and a red at the head that cannot be ORDERED — a packet
    /// with no stamp, or two launched in the same instant — refuse,
    /// naming the red: "probably the green was later" is the mostly-sure
    /// this verb exists to refuse.
    #[test]
    fn a_green_and_a_red_that_cannot_be_ordered_refuse() {
        let red = red_at_head();
        let mut unstamped = run_at(N, "2026-11-11T11:00:00Z", "failed", &red);
        unstamped
            .as_object_mut()
            .expect("object")
            .remove("opened_at");
        for ps in [
            vec![run_at(G, "2026-11-11T10:00:00Z", "green", GREEN), unstamped],
            vec![
                run_at(G, "2026-11-11T10:00:00Z", "green", GREEN),
                run_at(N, "2026-11-11T10:00:00Z", "failed", &red),
            ],
        ] {
            let e = receipt_for(&ps, "feat/x", HEAD).unwrap_err().to_string();
            assert!(e.contains(N), "{e}");
        }
    }
    /// A RE-RAILED CAR IS FOUND WHEN PARKING THE BRANCH IT NOW CARRIES.
    ///
    /// `boss rerail` repoints `metadata.branch` at the new branch and
    /// leaves the car's SUBJECT as the branch it was FILED under. The
    /// shared predicate has always decided on `metadata.branch`, so the
    /// only thing that hid the car was the read: narrowed by
    /// `subject_id={branch}`, the API returned nothing for the re-railed
    /// branch, "no car" was read as "no car exists", and `boss park`
    /// filed a TWIN (backlog 6790175e; three twins on 2026-09-08). The
    /// fixture is the shape car 538775dd actually has.
    #[test]
    fn a_rerailed_car_is_found_when_parking_the_branch_it_carries() {
        let rerailed = car(
            "car-rerail",
            "feat/arrival-runs-the-probe",
            "feat/arrival-runs-the-probe-rerail",
        );
        let others = [
            car("car-a", "fix/other", "fix/other"),
            car("car-b", "fix/another", "fix/another"),
        ];
        let all: Vec<Value> = others.iter().cloned().chain([rerailed.clone()]).collect();

        let found = parked_car_for(&all, "feat/arrival-runs-the-probe-rerail")
            .expect("the re-railed car must be found by the branch it CARRIES, so park refreshes");
        assert_eq!(found.get("id").and_then(Value::as_str), Some("car-rerail"));

        // THE DEFECT, named: the old read asked the API for cars whose
        // SUBJECT is the branch. Simulate that server-side filter and the
        // re-railed car is not in the answer at all — which is how a twin
        // got filed for a branch that already had a car.
        let subject_narrowed: Vec<Value> = all
            .iter()
            .filter(|c| {
                c.pointer("/subject/id").and_then(Value::as_str)
                    == Some("feat/arrival-runs-the-probe-rerail")
            })
            .cloned()
            .collect();
        assert!(
            parked_car_for(&subject_narrowed, "feat/arrival-runs-the-probe-rerail").is_none(),
            "the subject-narrowed read is what hid the car and filed the twin"
        );
    }

    /// And the read reaches past page one: `crate::sor_client::all_open_cars` pages on
    /// `total`, so a car opened days ago but re-gated today — sorted to
    /// the tail of `opened_on DESC` — is found rather than twinned. 832
    /// ship-a-change packets exist as of 2026-09-09, so this is not
    /// hypothetical.
    #[tokio::test]
    async fn a_car_past_page_one_is_found_rather_than_twinned() {
        use crate::train::{PAGE_LIMIT, list_all_pages};
        let mut open: Vec<Value> = (0..149)
            .map(|i| {
                car(
                    &format!("car-{i}"),
                    &format!("fix/f{i}"),
                    &format!("fix/f{i}"),
                )
            })
            .collect();
        open.push(car("car-tail", "fix/filed-as", "fix/tail-car"));
        let open_ref = &open;
        let gathered = list_all_pages(|offset| async move {
            let page: Vec<Value> = open_ref
                .iter()
                .skip(offset)
                .take(PAGE_LIMIT)
                .cloned()
                .collect();
            anyhow::Ok(Some(json!({
                "data": page, "total": open_ref.len(), "offset": offset, "limit": PAGE_LIMIT,
            })))
        })
        .await
        .unwrap();
        let found = parked_car_for(&gathered, "fix/tail-car")
            .expect("the car on page two must be found, not twinned");
        assert_eq!(found.get("id").and_then(Value::as_str), Some("car-tail"));
    }
    /// Records every write a door sends, in order, and answers none.
    #[derive(Default)]
    struct Writes(std::sync::Mutex<Vec<(String, Value, Option<serde_json::Map<String, Value>>)>>);

    #[async_trait::async_trait]
    impl crate::car_retire::Door for Writes {
        async fn send(
            &self,
            _method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            let body = body.unwrap_or(Value::Null);
            self.0.lock().unwrap().push((path.into(), body, None));
            Ok(None)
        }

        async fn send_expecting(
            &self,
            _method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            let body = body.unwrap_or(Value::Null);
            self.0
                .lock()
                .unwrap()
                .push((path.into(), body, Some(expect.clone())));
            Ok(None)
        }
    }

    /// REVIEW 5c2f0b26 B1-residual (backlog 6e6ab9ac): `boss park`
    /// refreshing a parked CARRIER onto a head none of its folds was
    /// proved on holds it on its review step, with the reason, BEFORE the
    /// receipt that moves its head lands — the third door that replaces a
    /// carrier's green, beside the auto-park refresh and `boss rerail
    /// --finish`. Before this the verb wrote the receipt alone and printed
    /// "receipt refreshed"; the conductor then skipped the carrier with no
    /// reason anywhere. At the proved head, only the receipt is written.
    #[tokio::test]
    async fn park_holds_a_refreshed_carrier_whose_fold_was_proved_elsewhere() {
        const H1: &str = "1111111111111111111111111111111111111111";
        const H2: &str = "2222222222222222222222222222222222222222";
        const FOLDED: &str = "ade746a1-772c-4699-a52e-e6a8152c0c08";
        let mut carrier = car("a4d3f84e-carrier", "fix/carrier", "fix/carrier");
        carrier["steps"][0]["id"] = json!("a4d3f84e-review");
        carrier["metadata"]["regate_receipt"] = json!({ "head": H1 });
        carrier["steps"][0]["metadata"] = json!({ boss_jobs::car_fold::CARRIES: {
            FOLDED: { "branch": "fix/the-gate-builds-the-web-app-once",
                      "claims": ["t1"], "head": H1 } } });
        let receipt = |head: &str| Receipt {
            raw: format!("{{\"verdict\": \"green\", \"head\": \"{head}\"}}"),
            head: head.into(),
            mode: "full".into(),
        };
        let extra = serde_json::Map::new;

        // At the proved head: the receipt, nothing else.
        let door = Writes::default();
        refresh_in_place(&door, &carrier, &receipt(H1), "n", None, extra(), None)
            .await
            .unwrap();
        let sent = door.0.into_inner().unwrap();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "/api/jobs/a4d3f84e-carrier/metadata");

        // At a head no fold was proved on: the hold first, judged, then
        // the receipt.
        let door = Writes::default();
        refresh_in_place(&door, &carrier, &receipt(H2), "n", None, extra(), None)
            .await
            .unwrap();
        let sent = door.0.into_inner().unwrap();
        assert_eq!(sent.len(), 2, "the hold and the receipt: {sent:?}");
        let (path, body, expect) = &sent[0];
        assert_eq!(
            path,
            "/api/jobs/a4d3f84e-carrier/steps/a4d3f84e-review/metadata"
        );
        let why = boss_jobs::stranded::marked(body, "hold")
            .expect("the refreshed carrier carries a visible reason");
        assert!(why.contains("ade746a1") && why.contains(H2), "{why}");
        let expect = expect.as_ref().expect("judged on the row it read");
        assert_eq!(expect["hold"], Value::Null);
        assert_eq!(
            expect[boss_jobs::car_fold::CARRIES],
            carrier["steps"][0]["metadata"][boss_jobs::car_fold::CARRIES]
        );
        assert_eq!(sent[1].0, "/api/jobs/a4d3f84e-carrier/metadata");
        assert!(
            sent[1].1["regate_receipt"].as_str().unwrap().contains(H2),
            "the receipt lands after the hold: {sent:?}"
        );
    }

    /// The same linked-item check covers both forms of manual admission
    /// before the car can move to review (design 543c7ee1 Q1).
    #[test]
    fn a_new_manual_park_reads_linked_trust_marks_with_or_without_file_proof() {
        let source = include_str!("park.rs");
        let run = source
            .split_once("pub(crate) async fn run(")
            .expect("park entry point")
            .1
            .split_once("#[cfg(test)]")
            .expect("tests follow the park entry point")
            .0;
        let check = run
            .find("if file_proof || parked_car.is_none()")
            .expect("check every new admission, including an early car's first park");
        let refusal = run
            .find("crate::trust_boundary::declared(&item)")
            .expect("check the linked item's mark");
        let filing = run
            .find("let car = match &building")
            .expect("file or finish the car");
        assert!(check < refusal && refusal < filing);
    }

    /// REVIEW a1f77195 N1 AND N2 (backlog 1674441a): a park is judged on
    /// the car AS IT WILL STAND, not on its flag. A car opened at build
    /// start with `backlog_item` P (`boss car open --backlog-item P`, or
    /// `--started --car-file`) and finished by a park that names no item
    /// closed bundle parent P with no member judged; and a docked car
    /// already carrying P and every member was refused on a refresh that
    /// writes no item at all.
    #[test]
    fn a_park_judges_the_items_the_car_will_close() {
        use boss_jobs::item_bundle::{BUNDLE, BUNDLED_INTO, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        const STRAY: &str = "c0ffee00-0000-4000-8000-000000000009";
        const CAR: &str = "be1c3c3d-3d56-460b-928b-a6cb4711b436";
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let member = json!({ BUNDLED_INTO: P, "waiting_on": P });
        let read: std::collections::BTreeMap<String, Value> = [
            (
                P.to_string(),
                json!({ BUNDLE: record(&ids(&[A, B]), "one change", "claude-b", "t") }),
            ),
            (A.to_string(), member.clone()),
            (B.to_string(), member),
        ]
        .into_iter()
        .collect();
        let judge = |flag: Option<&str>, car: Option<&Value>| {
            let (closes, named) = park_closing_items(flag, car);
            let closes: Vec<(String, &str)> = closes
                .iter()
                .map(|(words, id)| (words.clone(), id.as_str()))
                .collect();
            let named: Vec<&str> = named.iter().map(String::as_str).collect();
            match park_car_leaves(car) {
                Ok(leaves) => {
                    crate::gate::park_bundle_closure_refusal(&closes, &named, &leaves, &read)
                }
                Err(why) => Some(why),
            }
        };

        // 3347506e: a docked car carrying P, A, and B as a recorded leave
        // (`bundle_leaves`, as auto-park writes it) strands nothing.
        let leaving = json!({ "id": CAR, "metadata": {
            "backlog_item": P, "also_answers": [A],
            "bundle_leaves": [{ "member": B, "reason": "kept for its own car" }] } });
        assert_eq!(judge(Some(P), Some(&leaving)), None);
        // A leave entry with no reason is refused, not dropped.
        let blank = json!({ "id": CAR, "metadata": {
            "backlog_item": P, "also_answers": [A],
            "bundle_leaves": [{ "member": B, "reason": "" }] } });
        assert!(judge(Some(P), Some(&blank)).is_some());
        // Reviews 2bfe7425/cc4fa964 F2: a malformed entry is refused
        // naming the car's own record and its index, never the gate flag
        // `--park-bundle-leaves` this verb is not given, nor an empty id.
        for (case, recorded) in [
            (
                "a member that is no string",
                json!([{ "member": 1, "reason": "r" }]),
            ),
            (
                "a short member id",
                json!([{ "member": "a4710bb8", "reason": "r" }]),
            ),
            ("no reason", json!([{ "member": B }])),
            ("not a list", json!({ "member": B, "reason": "r" })),
        ] {
            let car = json!({ "id": CAR, "metadata": {
                "backlog_item": P, "also_answers": [A], "bundle_leaves": recorded } });
            let why = judge(Some(P), Some(&car)).expect(case);
            assert!(
                why.contains(&format!("car {CAR}'s bundle_leaves")),
                "{case}: {why}"
            );
            assert!(!why.contains("--park-bundle-leaves"), "{case}: {why}");
            if case != "not a list" {
                assert!(why.contains("bundle_leaves[0]"), "{case}: {why}");
            }
        }

        // N1: the early car carries P; the park names no item.
        let early = json!({ "id": CAR, "metadata": { "backlog_item": P } });
        let why = judge(None, Some(&early)).expect("the early car strands A and B");
        assert!(why.contains(A) && why.contains(B), "both members: {why}");
        assert!(
            why.contains(&format!("car be1c3c3d's backlog_item {P}")),
            "names the edge the car carries: {why}"
        );
        assert!(
            why.contains("--park-also-answers"),
            "points at the door that writes members: {why}"
        );
        // The flag naming another item does not hide the car's own edge.
        assert!(judge(Some(A), Some(&early)).is_some());

        // N2: a docked car already carrying P and every member is not
        // refused for the flag that names P; the refresh writes no item.
        let docked = json!({ "id": CAR, "metadata": {
            "backlog_item": P, "also_answers": [A, B] } });
        assert_eq!(judge(Some(P), Some(&docked)), None);
        // A member missing from the car's own also_answers is named.
        let short = json!({ "id": CAR, "metadata": {
            "backlog_item": P, "also_answers": [A] } });
        let why = judge(None, Some(&short)).expect("B is stranded");
        assert!(why.contains(B), "{why}");

        // No car yet: the car this park files carries the flag's item.
        assert!(judge(Some(P), None).is_some());
        assert_eq!(judge(None, None), None);

        // A car naming P as its partial item closes nothing of P's, and
        // its member on also_answers names its parent: nothing stranded.
        let piece = json!({ "id": CAR, "metadata": {
            "partial_item": P, "also_answers": [A] } });
        assert_eq!(judge(Some(P), Some(&piece)), None);

        // An edge the park could not read is refused, never read as no
        // bundle.
        let stray = json!({ "id": CAR, "metadata": { "backlog_item": STRAY } });
        let why = judge(None, Some(&stray)).expect("an unread item");
        assert!(
            why.contains(STRAY) && why.contains("could not read"),
            "{why}"
        );
    }

    /// The car's closing items are judged after the car the park lands on
    /// is found and before any car is filed or refreshed (backlog
    /// 1674441a, reviews 61b4080b finding 2 and a1f77195 N1). The
    /// judgement itself is `crate::gate`'s, pinned by its own tests.
    #[test]
    fn a_manual_park_judges_the_bundle_closure_before_any_write() {
        let source = include_str!("park.rs");
        let run = source
            .split_once("pub(crate) async fn run(")
            .expect("park entry point")
            .1
            .split_once("#[cfg(test)]")
            .expect("tests follow the park entry point")
            .0;
        let resolved = run
            .find("let full = resolve_job_id(&all, &given)?;")
            .expect("the item resolves to its full id");
        let existing = run
            .find("let existing = parked_car.or_else(")
            .expect("the car the park lands on");
        let items = run
            .find("park_closing_items(backlog_item.as_deref(), existing)")
            .expect("the items that car will close");
        let closure = run
            .find("crate::gate::park_bundle_closure_refusal(&closes, &named, &leaves, &read)")
            .expect("the bundle closure is judged");
        let refresh = run
            .find("if let Some(car) = parked_car {")
            .expect("refresh a parked car");
        let filing = run
            .find("let car = match &building")
            .expect("file or finish the car");
        assert!(resolved < existing && existing < items && items < closure);
        assert!(closure < refresh && closure < filing);
    }

    /// THE PIN ON THE READ ITSELF. The two tests above show that the
    /// shared predicate finds a re-railed car once the car is IN the
    /// list; the defect was never the predicate, it was that the read
    /// asked the API for cars whose SUBJECT is the branch, so the car
    /// never reached the predicate. That is a property of the request,
    /// which has no return value to assert on — so it is pinned at the
    /// source: this module must gather its cars through
    /// `crate::sor_client::all_open_cars` and must never narrow a car read by
    /// `subject_id`. Red on the pre-fix source, which read
    /// a car list narrowed to the subject the car was filed under.
    #[test]
    fn park_never_narrows_its_car_read_by_subject() {
        let src = include_str!("park.rs");
        // The needle is assembled rather than written out, so this test
        // cannot match its own source and fail on itself.
        let narrowed = format!("&{}=", "subject_id");
        assert!(
            !src.contains(&narrowed),
            "boss park must not narrow a car read by subject_id: a car's subject is only \
             the branch it was FILED under, and `boss rerail` repoints metadata.branch \
             without moving it, so the narrowed read misses a re-railed car and files a \
             twin (backlog 6790175e)"
        );
        assert!(
            src.contains("all_open_cars"),
            "the open cars come from crate::sor_client::all_open_cars — the one definition rerail, \
             receipt and channels already read, which pages on total"
        );
    }
}
