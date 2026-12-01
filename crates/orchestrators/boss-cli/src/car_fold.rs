//! `boss car fold <car> --into <carrier>` and `boss car fold <car> --undo
//! --why <reason>` — two changes that must land together ride as ONE car
//! (backlog 6e6ab9ac, design 2f75d67d).
//!
//! WHY. On 2026-10-16 car ade746a1 was to be released only together with
//! car a4d3f84e, and the only place that could be written was a metadata
//! note no reader reads. A person released ade746a1 alone, it rode train
//! #1197 alone, and every gate after that converge ran with a cold bun
//! cache. The design's answer is not a co-landing edge between two cars
//! but one car: the folded car's commits are pushed onto the carrier's
//! branch through its builder's ordinary rework road, and this verb then
//! PROVES the carrier's branch holds every one of them and records the
//! fold on the folded car, which stays held at the dock and is released
//! by no one (Q1) until it is retired with its carrier or the fold is
//! undone on the record.
//!
//! THE PROOF IS `boss car retire`'s (`car_retire::judge`), read against
//! the carrier's BRANCH HEAD on the forge rather than a landed merge: a
//! commit is carried when the carrier's branch holds its patch-id, or
//! the same authored commit replayed — which, as there, is accepted only
//! with `--accept-replay` after the files whose patch differs are named.
//! The whole-tree arm does not apply: it proves work on MAIN, and the
//! carrier has not landed. A commit matching neither is refused by name.
//!
//! The write is `boss_jobs::car_fold`'s, pinned against the real router
//! in `crates/core/boss-jobs/tests/ship_a_change_landed_twin.rs`: a
//! CLAIM on the carrier's review step, judged on the carrier being
//! unfolded, then ONE merge onto the car's review step — the marker, its
//! proof and, for an unheld car, the hold — judged on the keys it was
//! planned on, the car's own claims among them, so two opposite folds
//! cannot both land (review c975bf9e P2). Both are planned on reads taken
//! AFTER the proof, never the one before it: the proof can take minutes,
//! and a release landing in them left the first cut's fold acknowledged
//! and its car unheld (review e1dfd7f8 P1). A row that moved between a
//! read and its write refuses that write whole, and the verb reads and
//! plans again ([`land`]).
//! A fold's retirement when its carrier lands is the dispatcher's (the
//! next car of the plan); until then `boss car retire <car> --carried-by
//! <carrier>` closes it, and its writes end the fold first.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use boss_jobs::car_fold;
use serde_json::Value;

use crate::car_retire::{
    Carried, Commit, Door, Judged, evidence, judge, match_line, patch_step_metadata_expecting,
    read_commits, read_via, verdict,
};

/// How many times a fold reads and plans again when the review step
/// moved under its write. A row that keeps moving is someone else's
/// live work, and the fold stops rather than chase it.
const ATTEMPTS: usize = 3;

fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

fn id_of(c: &Value) -> Result<String> {
    c.get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("the car carries no id"))
}

/// PURE: the fold's judgement of `judged` — every commit of the car on
/// the carrier's branch, or the refusal naming each that is not. A
/// replay is accepted only with `accept_replay`, by `verdict`'s rule.
pub(crate) fn fold_verdict(judged: &[Carried], accept_replay: bool) -> Result<(), String> {
    let missing: Vec<String> = judged
        .iter()
        .filter_map(|c| match c {
            Carried::Missing(t) => Some(format!("  {} {}", short(&t.sha), t.subject)),
            _ => None,
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} of the car's {} commit(s) are NOT on the carrier's branch — neither their patch \
             nor the same authored commit is there:\n{}\nFolding it would hold a car whose work \
             the carrier does not carry. Push those commits onto the carrier's branch (its \
             builder's rework road: commit, re-gate), then fold.",
            missing.len(),
            judged.len(),
            missing.join("\n")
        ));
    }
    verdict(judged, accept_replay, false)
}

/// The head the forge carries for `branch`, with its objects here.
fn branch_head(repo: &Path, branch: &str) -> Result<String> {
    let reference = format!("refs/heads/{branch}");
    let line = crate::car_retire::git(repo, &["ls-remote", "origin", &reference])
        .map_err(|e| anyhow!(e))?;
    // The exact ref, as `twin_head` reads it since main's fix: a bare
    // first word is whichever ref the forge listed first.
    let head = crate::receipt::exact_ref_head(&line, &reference).ok_or_else(|| {
        anyhow!("{branch} is not on the forge — the carrier's branch is the proof")
    })?;
    if crate::car_retire::git(repo, &["cat-file", "-e", &format!("{head}^{{commit}}")]).is_err() {
        crate::car_retire::git(repo, &["fetch", "origin", branch]).map_err(|e| anyhow!(e))?;
    }
    Ok(head)
}

/// Judge the fold in the working directory's clone: every commit of the
/// car's head that main lacks, matched on the carrier's branch head.
/// Returns the proof bound to the FULL heads it read (review 8d84d014
/// F1) — and refuses a carrier whose branch head is not the head its
/// green lands, because a proof on a head the dock will not board proves
/// nothing about what lands.
fn prove_on_carrier(
    repo: &Path,
    car: &Value,
    branch: &str,
    carrier: &Value,
    carrier_branch: &str,
    accept_replay: bool,
    actor: &str,
) -> Result<car_fold::FoldProof> {
    let main = crate::car_retire::forge_main(repo)?;
    let carrier_head = branch_head(repo, carrier_branch)?;
    let lands = car_fold::landing_head(carrier);
    if lands.as_deref() != Some(carrier_head.as_str()) {
        bail!(
            "boss car fold: REFUSED — carrier car {} ({carrier_branch}) is at {carrier_head} on \
             the forge, but the green it lands vouches for {} — the commits are proved on the \
             head the carrier LANDS (review 8d84d014 F1). Re-gate the carrier at its branch head \
             (its rework road), then fold.",
            short(carrier.get("id").and_then(Value::as_str).unwrap_or("?")),
            lands.as_deref().unwrap_or("no head")
        );
    }
    let head = crate::car_retire::twin_head(repo, car, branch)?;
    let mine: Vec<Commit> = read_commits(repo, &head, &main).map_err(|e| anyhow!(e))?;
    if mine.is_empty() {
        bail!(
            "boss car fold: REFUSED — every commit of {} is already on main, so nothing rides \
             on the carrier; a car whose work landed is retired: `boss car retire {branch} \
             --carried-by <the car that landed it>`",
            short(&head)
        );
    }
    let theirs = read_commits(repo, &carrier_head, &main).map_err(|e| anyhow!(e))?;
    let judged = crate::car_retire::with_differences(repo, judge(&mine, &theirs, None))
        .map_err(|e| anyhow!(e))?;
    let named = format!(
        "car {} ({carrier_branch}) at {carrier_head}",
        short(carrier.get("id").and_then(Value::as_str).unwrap_or("?")),
    );
    println!("  carrier: {named}");
    for c in &judged {
        println!("  {}", match_line(c, None, None));
    }
    fold_verdict(&judged, accept_replay).map_err(|e| anyhow!("boss car fold: REFUSED — {e}"))?;
    Ok(car_fold::FoldProof {
        evidence: evidence(&named, &judged, accept_replay.then_some(actor), None),
        source_head: head,
        carrier_head,
    })
}

/// `boss car fold <car> --into <carrier>`.
pub(crate) async fn fold(
    given: &str,
    into: &str,
    accept_replay: bool,
    dry_run: bool,
) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    // The actor FIRST: a write nobody names is refused, and the refusal
    // costs a line rather than a half-folded car (5083d6f5).
    let actor = if dry_run {
        "dry-run".to_string()
    } else {
        crate::identity::sign(&reqwest::Method::PATCH, "/api/jobs")?
    };
    let (car, branch) = crate::rerail::find_car(&http, given).await?;
    let (carrier, carrier_branch) = crate::rerail::find_car(&http, into).await?;
    let id = id_of(&car)?;
    println!(
        "boss car fold: car {} ({branch}) into car {} ({carrier_branch})",
        short(&id),
        short(&id_of(&carrier)?)
    );
    car_fold::may_fold(&car, &carrier).map_err(|e| anyhow!("boss car fold: REFUSED — {e}"))?;
    let proof = prove_on_carrier(
        Path::new("."),
        &car,
        &branch,
        &carrier,
        &carrier_branch,
        accept_replay,
        &actor,
    )?;
    println!("  evidence: {}", proof.evidence);
    let carrier_id = id_of(&carrier)?;
    land(
        &crate::car_retire::Http(&http),
        &id,
        &carrier_id,
        &proof,
        dry_run,
    )
    .await?;
    if dry_run {
        return Ok(());
    }
    println!(
        "boss car fold: car {} folded into car {} — confirmed by reading it back\n  it stays \
         held at the dock, released by no one, and is retired landed-twin when car {} lands \
         (until the dispatcher does that, `boss car retire {branch} --carried-by \
         {carrier_branch}` once it has). The road back: `boss car fold {branch} --undo --why \
         <reason>`.",
        short(&id),
        short(&carrier_id),
        short(&carrier_id),
    );
    Ok(())
}

/// The fold's writes, on `door`: both cars read FRESH (the proof is done,
/// so this read is the write's, not the minutes-old one before the git
/// work), and TWO judged merges, each on the row whose state it rests on
/// (review c975bf9e P2; the order and why it is safe are
/// [`car_fold::CARRIES`]'s):
///
/// 1. the CLAIM on the carrier's review step, judged on the carrier being
///    unfolded — a carrier folded since the read refuses it;
/// 2. the MARK on the car's review step — the marker, its proof and, for
///    an unheld car, the hold — planned on a read taken after the claim
///    and judged on the car's hold, its fold AND its own claims, so a car
///    someone began folding INTO since the read is refused too.
///
/// A step that moved since its read refuses that write whole, and the
/// fold reads and plans again — a hold lifted in between is then put back
/// by the fold itself. A mark the record refuses outright withdraws the
/// claim it laid, and says whether that landed. Confirmed by reading both
/// back: folded into the carrier, HELD, aboard no train, and the carrier
/// unfolded and claiming it; anything else is an error, never a fold
/// reported done (review e1dfd7f8 P1).
pub(crate) async fn land(
    door: &dyn Door,
    id: &str,
    carrier_id: &str,
    proof: &car_fold::FoldProof,
    dry_run: bool,
) -> Result<Value> {
    // This invocation's claim token: the only claim it may ever withdraw.
    // Another fold of the same car into the same carrier lays its own,
    // and a landed fold's mark records its own (review f23cfd03 P2).
    let token = uuid::Uuid::new_v4().to_string();
    // Whether an earlier attempt's claim stands on the carrier: a refusal
    // on a later read withdraws it rather than leave it behind.
    let mut claimed = false;
    for attempt in 1..=ATTEMPTS {
        let car = read_via(door, id).await?;
        let carrier = read_via(door, carrier_id).await?;
        let claim = match car_fold::claim_writes(&car, &carrier, &token, proof) {
            Ok(claim) => claim,
            Err(e) if claimed => {
                let withdrawn = withdraw(door, carrier_id, id, &token).await;
                bail!(
                    "boss car fold: REFUSED — {e}\n  {}",
                    withdrawn_line(&withdrawn, id, carrier_id)
                );
            }
            Err(e) => bail!("boss car fold: REFUSED — {e}"),
        };
        if dry_run {
            println!(
                "boss car fold: DRY — would claim car {} on car {}'s review step ({}), judged \
                 on {}; then set {} on car {}'s review step{}",
                short(id),
                short(carrier_id),
                car_fold::CARRIES,
                Value::Object(claim.expect.clone()),
                car_fold::FOLDED_INTO,
                short(id),
                if boss_jobs::car_release::review_step(&car)
                    .and_then(|s| s.get("metadata"))
                    .and_then(|md| boss_jobs::stranded::marked(md, "hold"))
                    .is_none()
                {
                    " and hold the car"
                } else {
                    ""
                },
            );
            return Ok(car);
        }
        match patch_step_metadata_expecting(
            door,
            carrier_id,
            &claim.review_step,
            claim.body.clone(),
            &claim.expect,
        )
        .await
        .with_context(|| {
            if claimed {
                "claiming the car on its carrier again (an earlier attempt's claim stands)"
            } else {
                "claiming the car on its carrier (nothing was written)"
            }
        })? {
            Judged::Moved => {
                println!(
                    "  carrier car {}'s review step moved since it was read (attempt {attempt} \
                     of {ATTEMPTS}) — nothing was written; reading both again",
                    short(carrier_id)
                );
                continue;
            }
            Judged::Written => claimed = true,
        }
        // From here the claim stands on the carrier: every way out says so.
        let laid = || {
            format!(
                "car {}'s claim on car {} landed ({} on its review step)",
                short(id),
                short(carrier_id),
                car_fold::CARRIES
            )
        };
        let car = read_via(door, id).await.with_context(laid)?;
        let carrier = read_via(door, carrier_id).await.with_context(laid)?;
        let writes = match car_fold::fold_writes(&car, &carrier, proof, &token) {
            Ok(writes) => writes,
            Err(e) => {
                let withdrawn = withdraw(door, carrier_id, id, &token).await;
                bail!(
                    "boss car fold: REFUSED — {e}\n  {}",
                    withdrawn_line(&withdrawn, id, carrier_id)
                );
            }
        };
        match patch_step_metadata_expecting(
            door,
            id,
            &writes.review_step,
            writes.body.clone(),
            &writes.expect,
        )
        .await
        .with_context(|| format!("{}; marking the car folded then failed", laid()))?
        {
            Judged::Written => return confirm(door, id, carrier_id, &token, proof).await,
            Judged::Moved => println!(
                "  car {}'s review step moved since it was read (attempt {attempt} of \
                 {ATTEMPTS}) — the fold was not marked; reading both again",
                short(id)
            ),
        }
    }
    let withdrawn = withdraw(door, carrier_id, id, &token).await;
    bail!(
        "boss car fold: REFUSED — a review step moved under each of {ATTEMPTS} attempts; the \
         car was not marked folded. Someone is changing it now: read the packet, then fold \
         again.\n  {}",
        withdrawn_line(&withdrawn, id, carrier_id)
    )
}

/// Withdraw ONE claim — `token`, laid for `car_id` — from `carrier_id`'s
/// review step, judged on the claims as read and confirmed by reading it
/// back; `Ok(false)` when that token was not there. Another fold's token
/// for the same car is never touched (review f23cfd03 P2).
async fn withdraw(door: &dyn Door, carrier_id: &str, car_id: &str, token: &str) -> Result<bool> {
    let mut wrote = false;
    for attempt in 0..=ATTEMPTS {
        let carrier = read_via(door, carrier_id).await?;
        let Some(w) = car_fold::withdraw_claim(&carrier, car_id, token).map_err(|e| anyhow!(e))?
        else {
            return Ok(wrote);
        };
        if attempt == ATTEMPTS {
            break;
        }
        // Written or moved, the next read is the judge: it confirms the
        // claim gone, or plans the withdrawal again on what it finds.
        if patch_step_metadata_expecting(door, carrier_id, &w.review_step, w.body, &w.expect)
            .await?
            == Judged::Written
        {
            wrote = true;
        }
    }
    bail!(
        "car {}'s review step still holds this fold's claim on car {} after {ATTEMPTS} \
         withdrawals",
        short(carrier_id),
        short(car_id)
    )
}

/// What a withdrawal left, in a line: THIS invocation's claim is gone (a
/// claim another fold laid, and a fold that landed on it, are its own and
/// stand), or it still stands and the line says how to clear it.
fn withdrawn_line(withdrawn: &Result<bool>, id: &str, carrier_id: &str) -> String {
    match withdrawn {
        Ok(_) => format!(
            "this fold's own claim of car {} on car {} is withdrawn; a claim or fold another \
             invocation laid is its own and stands — read car {} for what it reads now",
            short(id),
            short(carrier_id),
            short(id)
        ),
        Err(e) => format!(
            "this fold's claim of car {} on car {} STILL STANDS ({} on its review step; \
             withdrawing it failed: {e:#}) — it stops car {} being folded until it goes: \
             withdraw it on the record with `boss car fold {} --undo --stranded {} --why \
             <reason>`",
            short(id),
            short(carrier_id),
            car_fold::CARRIES,
            short(carrier_id),
            short(id),
            short(carrier_id)
        ),
    }
}

/// PURE: the fold, read back — the carrier named, the car held, and no
/// train aboard. `Err` names what the record says instead.
pub(crate) fn confirmed(after: &Value, carrier_id: &str) -> Result<(), String> {
    let id = after.get("id").and_then(Value::as_str).unwrap_or("?");
    let into = car_fold::folded_into(after);
    if into.as_deref() != Some(carrier_id) {
        return Err(format!(
            "the write was answered but car {} reads folded_into {into:?}, not {carrier_id} — \
             read the packet",
            short(id)
        ));
    }
    let review_md = boss_jobs::car_release::review_step(after)
        .and_then(|s| s.get("metadata"))
        .unwrap_or(&Value::Null);
    if boss_jobs::stranded::marked(review_md, "hold").is_none() {
        return Err(format!(
            "car {} reads folded into {} but NOT HELD — a folded car must not board alone. \
             Hold it now (`boss hold`), then read the packet",
            short(id),
            short(carrier_id)
        ));
    }
    if let Some(train) = after
        .get("metadata")
        .and_then(|md| boss_jobs::stranded::marked(md, "train"))
    {
        return Err(format!(
            "car {} is folded and held, but it boarded train {} before the hold reached it — \
             the conductor stamped its board on a read taken before the fold. It rides that \
             train: read the train, and undo the fold if it lands",
            short(id),
            short(&train)
        ));
    }
    Ok(())
}

/// PURE: the carrier, read back after the mark — not folded itself, and
/// still claiming the car (review c975bf9e P2: the first cut confirmed
/// the car alone, and answered Ok while its carrier was folded into it).
pub(crate) fn carrier_confirmed(carrier: &Value, car_id: &str, token: &str) -> Result<(), String> {
    let id = carrier.get("id").and_then(Value::as_str).unwrap_or("?");
    if let Some(into) = car_fold::folded_into(carrier) {
        return Err(format!(
            "car {} was marked folded, but its carrier car {} reads folded into car {} — a \
             carrier must be the car that lands. Read both packets, and undo the fold that \
             should not stand",
            short(car_id),
            short(id),
            short(&into)
        ));
    }
    if !car_fold::claim_tokens(carrier, car_id)
        .iter()
        .any(|t| t == token)
    {
        return Err(format!(
            "car {} was marked folded, but carrier car {} no longer holds the claim its mark \
             rests on ({}) — read both packets",
            short(car_id),
            short(id),
            car_fold::CARRIES
        ));
    }
    Ok(())
}

/// PURE: the fold, read back, bound to the heads it proved (review
/// 8d84d014 F1) — the mark records exactly `proof`'s full heads, and the
/// carrier still LANDS the carrier head proved, its claim laid at it. A
/// carrier re-railed after the proof, even after the mark, is caught
/// here, and the error says the mark stands and how to end it.
pub(crate) fn heads_confirmed(
    after: &Value,
    carrier: &Value,
    proof: &car_fold::FoldProof,
) -> Result<(), String> {
    let id = after.get("id").and_then(Value::as_str).unwrap_or("?");
    let undo = format!(
        "The mark stands on car {}: end it with `boss car fold {} --undo --why <reason>`, then \
         fold again on the head the carrier lands",
        short(id),
        short(id)
    );
    let recorded = boss_jobs::car_release::review_step(after)
        .and_then(|s| s.pointer(&format!("/metadata/{}", car_fold::FOLD_HEADS)));
    if recorded != Some(&proof.heads()) {
        return Err(format!(
            "car {} reads folded on heads {recorded:?}, not the {} this fold proved. {undo}",
            short(id),
            proof.heads()
        ));
    }
    let proved = proof.carrier_head.trim();
    let lands = car_fold::landing_head(carrier);
    let claimed_at = boss_jobs::car_release::review_step(carrier)
        .and_then(|s| s.pointer(&format!("/metadata/{}/{id}/head", car_fold::CARRIES)))
        .and_then(Value::as_str);
    if lands.as_deref() != Some(proved) || claimed_at != Some(proved) {
        return Err(format!(
            "car {} was marked folded on carrier head {proved}, but its carrier now lands {} \
             (claim laid at {}) — NOT confirmed: that head was never proved to carry the change \
             (review 8d84d014 F1), and the carrier does not board while it stands. {undo}",
            short(id),
            lands.as_deref().unwrap_or("no head"),
            claimed_at.unwrap_or("no head")
        ));
    }
    Ok(())
}

async fn confirm(
    door: &dyn Door,
    id: &str,
    carrier_id: &str,
    token: &str,
    proof: &car_fold::FoldProof,
) -> Result<Value> {
    let after = read_via(door, id).await?;
    confirmed(&after, carrier_id).map_err(|e| anyhow!("boss car fold: {e}"))?;
    if car_fold::fold_claim(&after).as_deref() != Some(token) {
        bail!(
            "boss car fold: car {} reads folded, but on claim {:?}, not this fold's — read the \
             packet",
            short(id),
            car_fold::fold_claim(&after)
        );
    }
    let carrier = read_via(door, carrier_id).await?;
    carrier_confirmed(&carrier, id, token).map_err(|e| anyhow!("boss car fold: {e}"))?;
    heads_confirmed(&after, &carrier, proof).map_err(|e| anyhow!("boss car fold: {e}"))?;
    Ok(after)
}

/// `boss car fold <car> --undo --why <reason>`: the fold ended on the
/// record, the car left at the dock still held.
pub(crate) async fn undo(given: &str, why: &str, dry_run: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let actor = if dry_run {
        "dry-run".to_string()
    } else {
        crate::identity::sign(&reqwest::Method::PATCH, "/api/jobs")?
    };
    let (car, branch) = crate::rerail::find_car(&http, given).await?;
    let id = id_of(&car)?;
    let at = crate::sor_client::stamp(boss_clock_client::wall_now());
    undo_via(
        &crate::car_retire::Http(&http),
        &id,
        &branch,
        &actor,
        &at,
        why,
        dry_run,
    )
    .await
}

/// The undo's writes, on `door`, in the order that keeps a fold safe
/// (review c975bf9e P2): the car's MARK cleared first, judged on the
/// carrier it read, then the car's claim withdrawn from that carrier.
/// The other order would leave, for a moment or for good, a folded car
/// its carrier no longer claims — and a carrier that could be folded.
/// Run on a car whose undo cleared the mark but not the claim, it
/// withdraws the claim its `unfolded` record names, and nothing else.
pub(crate) async fn undo_via(
    door: &dyn Door,
    id: &str,
    branch: &str,
    by: &str,
    at: &str,
    why: &str,
    dry_run: bool,
) -> Result<()> {
    let car = read_via(door, id).await?;
    let review_md = boss_jobs::car_release::review_step(&car)
        .and_then(|s| s.get("metadata"))
        .cloned()
        .unwrap_or(Value::Null);
    let Some(into) = car_fold::folded_into(&car) else {
        let from = review_md
            .pointer(&format!("/{}/from", car_fold::UNFOLDED))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let claim = review_md
            .pointer(&format!("/{}/claim", car_fold::UNFOLDED))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !from.is_empty() && !claim.is_empty() && !dry_run {
            let carrier = read_via(door, &from).await?;
            if car_fold::claim_tokens(&carrier, id).contains(&claim) {
                withdraw(door, &from, id, &claim).await.with_context(|| {
                    format!(
                        "car {} is unfolded, and withdrawing its claim on car {} failed",
                        short(id),
                        short(&from)
                    )
                })?;
                println!(
                    "boss car fold --undo: car {} was already unfolded; the claim on car {} its \
                     fold rested on is now withdrawn too",
                    short(id),
                    short(&from)
                );
                return Ok(());
            }
        }
        bail!(
            "boss car fold --undo: REFUSED — car {} carries no fold — there is nothing to undo",
            short(id)
        );
    };
    let body = car_fold::unfold_body(&car, by, at, why)
        .map_err(|e| anyhow!("boss car fold --undo: REFUSED — {e}"))?;
    if dry_run {
        println!(
            "boss car fold --undo: DRY — would write {body}, then withdraw its claim on car {}",
            short(&into)
        );
        return Ok(());
    }
    let review = boss_jobs::car_release::review_step(&car)
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("car {} has no review step to undo the fold on", short(id)))?;
    // Judged on the fold as read — its carrier AND the claim it rests on —
    // so the claim withdrawn next is the one this mark recorded.
    let token = car_fold::fold_claim(&car).unwrap_or_default();
    let mut expect = serde_json::Map::new();
    for key in [car_fold::FOLDED_INTO, car_fold::FOLD_CLAIM] {
        expect.insert(
            key.into(),
            review_md.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    match patch_step_metadata_expecting(door, id, review, body, &expect)
        .await
        .context("undoing the fold (nothing was written)")?
    {
        Judged::Written => {}
        Judged::Moved => bail!(
            "boss car fold --undo: REFUSED — car {}'s fold changed since it was read; nothing \
             was written. Read the packet, then undo again",
            short(id)
        ),
    }
    let after = read_via(door, id).await?;
    if let Some(still) = car_fold::folded_into(&after) {
        bail!(
            "the write was answered but car {} still reads folded into {still}",
            short(id)
        );
    }
    withdraw(door, &into, id, &token).await.with_context(|| {
        format!(
            "car {} is unfolded — confirmed by reading it back — but withdrawing its claim on \
             car {} failed, which stops car {} being folded until it goes: run `boss car fold \
             {branch} --undo --why <reason>` again to withdraw it",
            short(id),
            short(&into),
            short(&into)
        )
    })?;
    println!(
        "boss car fold --undo: car {} ({branch}) is no longer folded, and the claim on car {} \
         its fold rested on is withdrawn — confirmed by reading both back\n  it stays held at \
         the dock; it releases as any held car does: `boss release {branch}`",
        short(id),
        short(&into)
    );
    Ok(())
}

/// `boss car fold <car> --undo --stranded <carrier> --why <reason>`: the
/// claims `carrier` holds for `car` that no live fold rests on, withdrawn
/// on the record (review e01261bd P2).
pub(crate) async fn undo_stranded(
    given: &str,
    carrier: &str,
    why: &str,
    dry_run: bool,
) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let actor = if dry_run {
        "dry-run".to_string()
    } else {
        crate::identity::sign(&reqwest::Method::PATCH, "/api/jobs")?
    };
    let (car, _) = crate::rerail::find_car(&http, given).await?;
    let (carrier, _) = crate::rerail::find_car(&http, carrier).await?;
    let at = crate::sor_client::stamp(boss_clock_client::wall_now());
    undo_stranded_via(
        &crate::car_retire::Http(&http),
        &id_of(&car)?,
        &id_of(&carrier)?,
        &actor,
        &at,
        why,
        dry_run,
    )
    .await
}

/// The stranded withdrawal's writes, on `door`. For each claim `carrier`
/// holds for `car` that no live fold of `car` rests on
/// ([`car_fold::stranded_claims`] — bounded by the carrier's entry), the
/// token is first RETIRED on the car's own review step, judged on the
/// car's fold as read, so a mark still in flight on it can never land
/// afterwards and a mark that landed first refuses the retirement; only
/// then is it withdrawn from the carrier. The live fold's token, and so
/// the fold, is never touched. The retirement IS the record: who, when,
/// why and which carrier, under [`car_fold::FOLD_CLAIMS_RETIRED`].
pub(crate) async fn undo_stranded_via(
    door: &dyn Door,
    id: &str,
    carrier_id: &str,
    by: &str,
    at: &str,
    why: &str,
    dry_run: bool,
) -> Result<()> {
    let first = car_fold::stranded_claims(
        &read_via(door, id).await?,
        &read_via(door, carrier_id).await?,
    );
    if first.is_empty() {
        bail!(
            "boss car fold --undo --stranded: REFUSED — car {} holds no claim of car {} that no \
             fold rests on; nothing was written",
            short(carrier_id),
            short(id)
        );
    }
    if dry_run {
        println!(
            "boss car fold --undo --stranded: DRY — would retire on car {} and withdraw from car \
             {}: {}",
            short(id),
            short(carrier_id),
            first.join(", ")
        );
        return Ok(());
    }
    let mut withdrawn = Vec::new();
    for token in &first {
        let mut retired = false;
        for _ in 1..=ATTEMPTS {
            let car = read_via(door, id).await?;
            // A live fold rests on it now (its mark landed first): kept.
            if car_fold::folded_into(&car).as_deref() == Some(carrier_id)
                && car_fold::fold_claim(&car).as_deref() == Some(token.as_str())
            {
                break;
            }
            match car_fold::retire_claim(&car, carrier_id, token, by, at, why) {
                Err(e) => bail!("boss car fold --undo --stranded: REFUSED — {e}"),
                Ok(None) => {
                    retired = true;
                    break;
                }
                Ok(Some(w)) => {
                    match patch_step_metadata_expecting(door, id, &w.review_step, w.body, &w.expect)
                        .await
                        .with_context(|| {
                            format!(
                                "retiring claim {token} on car {} (withdrawn so far: {withdrawn:?})",
                                short(id)
                            )
                        })? {
                        Judged::Written => {
                            retired = true;
                            break;
                        }
                        Judged::Moved => continue,
                    }
                }
            }
        }
        if !retired {
            continue;
        }
        withdraw(door, carrier_id, id, token)
            .await
            .with_context(|| {
                format!(
                    "claim {token} is retired on car {} — no fold can rest on it — but \
                     withdrawing it from car {} failed; run this again to finish (withdrawn so \
                     far: {withdrawn:?})",
                    short(id),
                    short(carrier_id)
                )
            })?;
        withdrawn.push(token.clone());
    }
    let left = car_fold::stranded_claims(
        &read_via(door, id).await?,
        &read_via(door, carrier_id).await?,
    );
    if !left.is_empty() {
        bail!(
            "boss car fold --undo --stranded: car {} still holds claim(s) {} of car {} after \
             withdrawing {withdrawn:?} — someone is folding it now; read both packets",
            short(carrier_id),
            left.join(", "),
            short(id)
        );
    }
    println!(
        "boss car fold --undo --stranded: withdrew {} stranded claim(s) of car {} from car {} — \
         each retired on car {}'s review step with why, then withdrawn, confirmed by reading \
         both back; a live fold's claim was not touched",
        withdrawn.len(),
        short(id),
        short(carrier_id),
        short(id)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::car_unland::tests::git_in;
    use serde_json::json;

    /// A REAL REPOSITORY, the 10-16 shape: the folded car's two commits,
    /// and a carrier branch cut from main that carries its own commit and
    /// cherry-picks the car's FIRST commit only. The second is refused by
    /// name; once it rides too, the fold is proven by patch-id.
    #[test]
    fn a_fold_is_proven_on_the_carriers_branch_and_a_missing_commit_is_named() {
        let root = boss_testing::scratch::scratch_dir("car-fold-carrier");
        let g = |args: &[&str]| git_in(&root, args);
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&root.join(rel), body);
        g(&["init", "-q", "-b", "main"]);
        w("gate.sh", "warm web\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let main = g(&["rev-parse", "HEAD"]);

        g(&["checkout", "-q", "-b", "folded"]);
        w("gate.sh", "build web once\n");
        g(&["commit", "-qam", "folded: the gate builds the web app once"]);
        w("notes.md", "cold cache\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "folded: say why"]);
        let folded = g(&["rev-parse", "HEAD"]);

        g(&["checkout", "-q", "-b", "carrier", "main"]);
        w("seed.yaml", "bun cache on the seed volume\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "carrier: bun cache on the seed volume"]);
        g(&["cherry-pick", &format!("{folded}~1")]);
        let partial = g(&["rev-parse", "HEAD"]);

        let repo = root.as_path();
        let mine = read_commits(repo, &folded, &main).unwrap();
        assert_eq!(mine.len(), 2, "{mine:?}");
        let theirs = read_commits(repo, &partial, &main).unwrap();
        let why = fold_verdict(&judge(&mine, &theirs, None), false).unwrap_err();
        assert!(why.contains("1 of the car's 2 commit(s)"), "{why}");
        assert!(why.contains("folded: say why"), "{why}");
        assert!(
            !why.contains("the gate builds"),
            "a carried commit is not named: {why}"
        );

        g(&["cherry-pick", &folded]);
        let full = g(&["rev-parse", "HEAD"]);
        let theirs = read_commits(repo, &full, &main).unwrap();
        let judged = judge(&mine, &theirs, None);
        assert!(
            judged
                .iter()
                .all(|c| matches!(c, Carried::Identical { .. })),
            "{judged:?}"
        );
        fold_verdict(&judged, false).expect("every commit rides on the carrier");
        let ev = evidence("car a4d3f84e (carrier)", &judged, None, None);
        assert!(
            ev.starts_with("2 commit(s) carried by car a4d3f84e"),
            "{ev}"
        );
    }

    /// The head every served car lands, in full.
    const HEAD: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

    /// A proof read at [`HEAD`] — the head every served carrier lands.
    fn proof() -> car_fold::FoldProof {
        car_fold::FoldProof {
            evidence: "1 commit(s) carried".into(),
            source_head: "5005ce005005ce005005ce005005ce005005ce00".into(),
            carrier_head: HEAD.into(),
        }
    }

    /// The real door over the real router; the first judged write to
    /// `trigger` is preceded by the carrier being RE-RAILED — its green
    /// receipt moved to another head, as `boss rerail --finish` or a
    /// re-gate's in-place refresh moves it.
    struct Rerailing {
        wire: crate::steps::Wire,
        trigger: String,
        carrier: String,
        raced: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Door for Rerailing {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            self.wire.call(method, path, body).await
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            if path == self.trigger && !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.wire
                    .call(
                        reqwest::Method::PATCH,
                        &format!("/api/jobs/{}/metadata", self.carrier),
                        Some(json!({ "regate_receipt": { "head": MOVED } })),
                    )
                    .await?;
            }
            self.wire.call_expecting(method, path, body, expect).await
        }
    }

    /// The head a re-rail moves the carrier to: never proved.
    const MOVED: &str = "dead0000dead0000dead0000dead0000dead0000";

    /// REVIEW 8d84d014 F1, the reviewer's interleaving: the carrier is
    /// re-railed to a head missing the car's commits AFTER the proof read
    /// it. Between the claim and the mark, the mark is refused and the
    /// claim withdrawn; between the mark's plan and its write, the mark
    /// lands but the verb does NOT confirm the fold, and says the mark
    /// stands and how to end it. Before this repair both answered Ok.
    #[tokio::test]
    async fn a_carrier_re_railed_under_the_fold_is_never_confirmed() {
        // Re-railed under the claim: the mark is planned on the new head.
        let (base, [(a, _), (b, b_review)]) = served_held_cars().await;
        let door = Rerailing {
            wire: signed_wire(base),
            trigger: format!("/api/jobs/{b}/steps/{b_review}/metadata"),
            carrier: b.clone(),
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        let why = format!(
            "{:#}",
            land(&door, &a, &b, &proof(), false).await.unwrap_err()
        );
        assert!(door.raced.load(std::sync::atomic::Ordering::SeqCst));
        assert!(why.contains(MOVED) && why.contains(HEAD), "{why}");
        assert!(why.contains("is withdrawn"), "{why}");
        assert_eq!(folds(&door, &[&a]).await, vec![None]);
        assert!(car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty());

        // Re-railed under the mark: it lands, and is never confirmed.
        let (base, [(a, a_review), (b, _)]) = served_held_cars().await;
        let door = Rerailing {
            wire: signed_wire(base),
            trigger: format!("/api/jobs/{a}/steps/{a_review}/metadata"),
            carrier: b.clone(),
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        let why = format!(
            "{:#}",
            land(&door, &a, &b, &proof(), false).await.unwrap_err()
        );
        assert!(
            why.contains("NOT confirmed") && why.contains(MOVED),
            "{why}"
        );
        assert!(why.contains("--undo"), "{why}");
        let carrier = read_via(&door, &b).await.unwrap();
        assert!(
            car_fold::unproven_carriage(&carrier).is_some(),
            "the carrier does not board on the head no fold proved: {carrier:#}"
        );
    }

    /// The read-back binds the heads: the mark's recorded heads are the
    /// proof's, and the carrier still lands the carrier head proved.
    #[test]
    fn a_fold_is_confirmed_only_on_the_heads_it_proved() {
        let car_id = "ade746a1-0000";
        let p = proof();
        let car = |heads: Value| {
            json!({"id": car_id, "metadata": {},
                   "steps": [{"id": "r", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
                              "status": "ready",
                              "metadata": { car_fold::FOLD_HEADS: heads }}]})
        };
        let carrier = |lands: &str, claimed_at: &str| {
            json!({"id": "a4d3f84e-0000", "metadata": {"regate_receipt": {"head": lands}},
                   "steps": [{"id": "r", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
                              "status": "ready", "metadata": { car_fold::CARRIES: {
                                  car_id: {"branch": "fix/a", "claims": ["t1"],
                                           "head": claimed_at}}}}]})
        };
        heads_confirmed(&car(p.heads()), &carrier(HEAD, HEAD), &p).expect("bound");
        let why = heads_confirmed(&car(p.heads()), &carrier(MOVED, HEAD), &p).unwrap_err();
        assert!(
            why.contains("NOT confirmed") && why.contains(MOVED),
            "{why}"
        );
        assert!(heads_confirmed(&car(p.heads()), &carrier(HEAD, MOVED), &p).is_err());
        assert!(heads_confirmed(&car(json!(null)), &carrier(HEAD, HEAD), &p).is_err());
    }

    /// The real door over the real router; the FIRST judged write is
    /// preceded by `race` landing on the same step — a release that lands
    /// after the fold read the car and before its write reached the row.
    struct Racing {
        wire: crate::steps::Wire,
        race: Option<(String, Value)>,
        raced: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Door for Racing {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            self.wire.call(method, path, body).await
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            // The race lands on the step it names, just before the fold's
            // write to THAT step — the mark, not the claim on the carrier.
            if let Some((step_path, write)) = &self.race
                && step_path == path
                && !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                self.wire
                    .call(reqwest::Method::PATCH, step_path, Some(write.clone()))
                    .await?;
            }
            self.wire.call_expecting(method, path, body, expect).await
        }
    }

    /// Two HELD cars at the dock behind the real router: the base, then
    /// each car's id and review step id.
    async fn served_held_cars() -> (String, [(String, String); 2]) {
        let (base, mut cars) = served_cars(&[
            "fix/the-gate-builds-the-web-app-once",
            "fix/bun-cache-on-the-seed-volume",
        ])
        .await;
        let second = cars.pop().unwrap();
        let first = cars.pop().unwrap();
        (base, [first, second])
    }

    /// One HELD car at the dock per branch, behind the real router.
    async fn served_cars(branches: &[&str]) -> (String, Vec<(String, String)>) {
        use boss_jobs::JobsRepository as _;
        use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
        use std::sync::Arc;
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let mut cars = Vec::new();
        for branch in branches.iter().copied() {
            let mut job = boss_core::job::Job::new(
                "ship-a-change",
                boss_core::job::Subject::new("custom", branch),
                "A held car",
                "emp-bootstrap-admin",
                boss_core::job::Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 11, 15).unwrap(),
            );
            job.metadata = json!({ "branch": branch, "regate_receipt": { "head": HEAD } });
            job.status = boss_core::job::JobStatus::Open;
            jobs.create_job(&job).await.unwrap();
            let mut step = boss_core::job::Step::new(job.id, "task", boss_jobs::car::REVIEW, 4);
            step.spec_slug = Some(boss_jobs::car::REVIEW_SLUG.into());
            step.status = boss_core::job::StepStatus::Ready;
            step.metadata = json!({ "hold": "waits for its adversarial review" });
            jobs.add_step(&step).await.unwrap();
            cars.push((job.id.to_string(), step.id.to_string()));
        }
        let mut policy = FakePolicyClient::builder();
        for (action, resource) in [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ] {
            policy = policy.allow("platform-admin", action, resource, Scope::All);
        }
        let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let app = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, cars)
    }

    /// The real door over the real router; the first judged write whose
    /// path is `trigger` (any path, when `None`) is preceded by ANOTHER
    /// fold run to its end through the verb's own writer — `land(car,
    /// carrier)` on a plain door. Its answer is kept, not asserted: what
    /// is judged is the record both folds leave (review c975bf9e P2).
    struct Opposing {
        wire: crate::steps::Wire,
        base: String,
        trigger: Option<String>,
        other: (String, String),
        raced: std::sync::atomic::AtomicBool,
        answer: std::sync::Mutex<Option<Result<(), String>>>,
    }

    #[async_trait::async_trait]
    impl Door for Opposing {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            self.wire.call(method, path, body).await
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            if self.trigger.as_deref().is_none_or(|t| t == path)
                && !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let plain = Racing {
                    wire: signed_wire(self.base.clone()),
                    race: None,
                    raced: std::sync::atomic::AtomicBool::new(false),
                };
                let (car, carrier) = &self.other;
                let answer = land(&plain, car, carrier, &proof(), false)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}"));
                *self.answer.lock().unwrap() = Some(answer);
            }
            self.wire.call_expecting(method, path, body, expect).await
        }
    }

    /// What the record says each car is folded into, read through `door`.
    async fn folds(door: &dyn Door, cars: &[&str]) -> Vec<Option<String>> {
        let mut out = Vec::new();
        for car in cars {
            out.push(car_fold::folded_into(&read_via(door, car).await.unwrap()));
        }
        out
    }

    /// THE INVARIANT a fold rests on (design 2f75d67d: "a fold names the
    /// car that will land"): no car folded into a car that is itself
    /// folded — a cycle is the two-car case of it.
    fn no_folded_carrier(cars: &[&str], into: &[Option<String>]) {
        for (car, carrier) in cars.iter().zip(into) {
            let Some(carrier) = carrier else { continue };
            let at = cars.iter().position(|c| c == carrier).unwrap();
            assert!(
                into[at].is_none(),
                "car {car} is folded into car {carrier}, which is itself folded into {:?}",
                into[at]
            );
        }
    }

    /// REVIEW c975bf9e P2, the reviewer's interleaving: A->B has read both
    /// cars unfolded and is about to write A's own review step when B->A
    /// runs to its end. Before this repair A's write judged only A's keys,
    /// so it landed too and the verb answered Ok over a held cycle.
    #[tokio::test]
    async fn opposite_folds_cannot_both_land_when_one_writes_inside_the_other() {
        let (base, [(a, a_review), (b, _)]) = served_held_cars().await;
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            trigger: Some(format!("/api/jobs/{a}/steps/{a_review}/metadata")),
            other: (b.clone(), a.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        assert!(door.raced.load(std::sync::atomic::Ordering::SeqCst));
        let into = folds(&door, &[&a, &b]).await;
        no_folded_carrier(&[&a, &b], &into);
        assert_eq!(
            answer.is_ok(),
            into[0].as_deref() == Some(b.as_str()),
            "the verb answers Ok exactly when A reads folded into B: {answer:?}, {into:?}, \
             the other fold answered {:?}",
            door.answer.lock().unwrap()
        );
        // How it resolves: A's claim on B was laid first, so B->A finds B
        // a carrier and is refused before it writes anything; A's mark,
        // judged on A's own claims, then lands on the row as read.
        let other = door.answer.lock().unwrap().clone().unwrap();
        let other = other.unwrap_err();
        assert!(other.contains("carries car(s)"), "{other}");
        answer.expect("A->B lands");
        let a_after = read_via(&door, &a).await.unwrap();
        let b_after = read_via(&door, &b).await.unwrap();
        assert!(car_fold::carries(&a_after).is_empty(), "{a_after:#}");
        assert_eq!(car_fold::carries(&b_after), vec![a.clone()]);
    }

    /// THE CAR BECOMES A CARRIER under the write: A->B has laid its claim
    /// on B and planned its mark when C is folded into A. A's mark, judged
    /// on A's own claims, is refused; A is now a carrier, so the fold is
    /// refused and withdraws the claim it laid on B, and says so.
    #[tokio::test]
    async fn a_car_folded_into_under_the_write_is_refused_and_its_claim_withdrawn() {
        let (base, cars) = served_cars(&["fix/a", "fix/b", "fix/c"]).await;
        let [(a, a_review), (b, _), (c, _)] = <[(String, String); 3]>::try_from(cars).unwrap();
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            trigger: Some(format!("/api/jobs/{a}/steps/{a_review}/metadata")),
            other: (c.clone(), a.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        let into = folds(&door, &[&a, &b, &c]).await;
        no_folded_carrier(&[&a, &b, &c], &into);
        assert_eq!(into, vec![None, None, Some(a.clone())], "C landed in A");
        let why = format!("{:#}", answer.unwrap_err());
        assert!(why.contains("carries car(s)"), "{why}");
        assert!(why.contains("is withdrawn"), "{why}");
        assert!(car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty());
        assert_eq!(
            car_fold::carries(&read_via(&door, &a).await.unwrap()),
            vec![c.clone()]
        );
    }

    /// REVIEW f23cfd03 P2, a DUPLICATE fold: A->B has laid its claim on B
    /// and is about to mark A when a second A->B runs to its end. The
    /// first's mark loses, its retry finds A folded, and its cleanup must
    /// not withdraw the claim the SECOND fold's mark rests on — before this
    /// repair it did, leaving A folded into a B that claims nothing, which
    /// a later B->C then folded: a chain, and a cleanup line saying
    /// nothing of the fold remained.
    #[tokio::test]
    async fn a_duplicate_fold_cannot_withdraw_the_claim_a_landed_fold_rests_on() {
        let (base, cars) = served_cars(&["fix/a", "fix/b", "fix/c"]).await;
        let [(a, a_review), (b, _), (c, _)] = <[(String, String); 3]>::try_from(cars).unwrap();
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            trigger: Some(format!("/api/jobs/{a}/steps/{a_review}/metadata")),
            other: (a.clone(), b.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        let other = door.answer.lock().unwrap().clone().unwrap();
        other.expect("the duplicate fold lands first");
        let why = format!("{:#}", answer.unwrap_err());
        assert!(why.contains("already folded"), "{why}");
        assert!(
            !why.contains("nothing of this fold remains"),
            "the landed fold remains: {why}"
        );
        assert_eq!(
            car_fold::folded_into(&read_via(&door, &a).await.unwrap()).as_deref(),
            Some(b.as_str())
        );
        assert_eq!(
            car_fold::carries(&read_via(&door, &b).await.unwrap()),
            vec![a.clone()],
            "B still claims the car folded into it"
        );
        // B is a carrier, so it cannot itself be folded.
        let chained = land(&door, &b, &c, &proof(), false).await;
        let into = folds(&door, &[&a, &b, &c]).await;
        no_folded_carrier(&[&a, &b, &c], &into);
        assert!(chained.is_err(), "{into:?}");
    }

    /// The other order of the same duplicate: the first fold's mark lands,
    /// and the second, refused as already folded on its retry, withdraws
    /// nothing the first rests on.
    #[tokio::test]
    async fn a_duplicate_fold_refused_after_the_first_lands_leaves_its_claim() {
        let (base, [(a, _), (b, b_review)]) = served_held_cars().await;
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            // Before the outer fold's claim on B: the duplicate lands whole.
            trigger: Some(format!("/api/jobs/{b}/steps/{b_review}/metadata")),
            other: (a.clone(), b.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        door.answer.lock().unwrap().clone().unwrap().unwrap();
        assert!(answer.is_err(), "the second is refused: {answer:?}");
        assert_eq!(
            car_fold::folded_into(&read_via(&door, &a).await.unwrap()).as_deref(),
            Some(b.as_str())
        );
        assert_eq!(
            car_fold::carries(&read_via(&door, &b).await.unwrap()),
            vec![a.clone()]
        );
    }

    /// A fold STOPPED between its claim and its mark leaves its token on
    /// the carrier: the state a killed process leaves, reached here with
    /// the real planner and the real conditional merge.
    async fn strand_a_claim(door: &dyn Door, car: &str, carrier: &str, token: &str) {
        let w = car_fold::claim_writes(
            &read_via(door, car).await.unwrap(),
            &read_via(door, carrier).await.unwrap(),
            token,
            &proof(),
        )
        .unwrap();
        let landed =
            patch_step_metadata_expecting(door, carrier, &w.review_step, w.body, &w.expect)
                .await
                .unwrap();
        assert_eq!(landed, Judged::Written);
    }

    /// REVIEW e01261bd P2: the recovery the record prints for a stopped
    /// fold must actually clear its claim. A stopped A->B leaves token
    /// "stranded" on B; the printed road was "run this fold again, then
    /// undo it" — the rerun laid a NEW token and the undo withdrew only
    /// that one, so B still carried A and B->C stayed refused (RED
    /// d42e19eba). The refusal now names `--undo --stranded`, which
    /// withdraws the stopped claim on the record while a second, LIVE
    /// fold of A into B — and the token it rests on — survives it.
    #[tokio::test]
    async fn a_stopped_folds_claim_is_cleared_by_the_recovery_the_record_names() {
        let (base, cars) = served_cars(&["fix/a", "fix/b", "fix/c"]).await;
        let [(a, _), (b, _), (c, _)] = <[(String, String); 3]>::try_from(cars).unwrap();
        let door = Racing {
            wire: signed_wire(base),
            race: None,
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        strand_a_claim(&door, &a, &b, "stranded").await;
        let why = format!(
            "{:#}",
            land(&door, &b, &c, &proof(), false).await.unwrap_err()
        );
        assert!(why.contains("carries car(s)"), "{why}");
        assert!(
            why.contains("--undo --stranded fix/b"),
            "the refusal names the recovery: {why}"
        );
        // A second fold of A into B lands and is live.
        land(&door, &a, &b, &proof(), false).await.unwrap();
        let live = car_fold::fold_claim(&read_via(&door, &a).await.unwrap()).unwrap();
        assert_eq!(
            car_fold::claim_tokens(&read_via(&door, &b).await.unwrap(), &a),
            vec!["stranded".to_string(), live.clone()]
        );

        // The recovery: the stopped claim goes, the live one stays.
        undo_stranded_via(
            &door,
            &a,
            &b,
            "emp-david",
            "t",
            "fold stopped at 05:00",
            false,
        )
        .await
        .unwrap();
        let a_after = read_via(&door, &a).await.unwrap();
        assert_eq!(car_fold::folded_into(&a_after).as_deref(), Some(b.as_str()));
        assert_eq!(
            car_fold::claim_tokens(&read_via(&door, &b).await.unwrap(), &a),
            vec![live.clone()],
            "the live fold's claim survives"
        );
        let record = boss_jobs::car_release::review_step(&a_after)
            .and_then(|s| {
                s.pointer(&format!(
                    "/metadata/{}/stranded",
                    car_fold::FOLD_CLAIMS_RETIRED
                ))
            })
            .cloned()
            .unwrap_or_default();
        assert_eq!(record["carrier"], json!(b), "recorded: {a_after:#}");
        assert_eq!(record["why"], "fold stopped at 05:00");
        assert_eq!(record["by"], "emp-david");
        // Nothing left to withdraw: refused, nothing written.
        assert!(
            undo_stranded_via(&door, &a, &b, "emp-david", "t", "again", false)
                .await
                .is_err()
        );

        // The live fold ends through its own undo; then B carries nothing.
        undo_via(&door, &a, "fix/a", "emp-david", "t", "recover", false)
            .await
            .unwrap();
        assert!(
            car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty(),
            "the recovery leaves B carrying nothing: {:?}",
            car_fold::claim_tokens(&read_via(&door, &b).await.unwrap(), &a)
        );
        land(&door, &b, &c, &proof(), false)
            .await
            .expect("B, carrying nothing, folds");
    }

    /// The real door; just before the first judged write to `trigger`, the
    /// stranded recovery of (car, carrier) runs to its end.
    struct Recovering {
        wire: crate::steps::Wire,
        base: String,
        trigger: String,
        other: (String, String),
        raced: std::sync::atomic::AtomicBool,
        answer: std::sync::Mutex<Option<Result<(), String>>>,
    }

    #[async_trait::async_trait]
    impl Door for Recovering {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            self.wire.call(method, path, body).await
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            if self.trigger == path && !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let plain = Racing {
                    wire: signed_wire(self.base.clone()),
                    race: None,
                    raced: std::sync::atomic::AtomicBool::new(false),
                };
                let (car, carrier) = &self.other;
                let answer = undo_stranded_via(&plain, car, carrier, "x", "t", "why", false)
                    .await
                    .map_err(|e| format!("{e:#}"));
                *self.answer.lock().unwrap() = Some(answer);
            }
            self.wire.call_expecting(method, path, body, expect).await
        }
    }

    /// THE RECOVERY RACING A LIVE FOLD: A->B has laid its claim on B and
    /// planned its mark when `--undo --stranded` reads that claim as one
    /// no fold rests on — which, at that instant, it is. It retires the
    /// token on A before withdrawing it, so A's mark, judged on A's
    /// retired claims, cannot land on a claim that is gone: the fold is
    /// refused, and no car is left folded without its carrier's claim.
    #[tokio::test]
    async fn a_stranded_withdrawal_cannot_strip_a_mark_in_flight() {
        let (base, [(a, a_review), (b, _)]) = served_held_cars().await;
        let door = Recovering {
            wire: signed_wire(base.clone()),
            base,
            trigger: format!("/api/jobs/{a}/steps/{a_review}/metadata"),
            other: (a.clone(), b.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        assert!(door.raced.load(std::sync::atomic::Ordering::SeqCst));
        door.answer.lock().unwrap().clone().unwrap().unwrap();
        let why = format!("{:#}", answer.unwrap_err());
        assert!(why.contains("withdrawn as stranded"), "{why}");
        let a_after = read_via(&door, &a).await.unwrap();
        assert_eq!(car_fold::folded_into(&a_after), None);
        assert!(car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty());
    }

    /// The undo through the real door: the mark cleared, then the claim
    /// withdrawn, the car left held — and an undo whose withdrawal did
    /// not land is finished by running the undo again.
    #[tokio::test]
    async fn an_undo_clears_the_mark_then_withdraws_the_claim() {
        let (base, [(a, _), (b, b_review)]) = served_held_cars().await;
        let door = Racing {
            wire: signed_wire(base),
            race: None,
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        land(&door, &a, &b, &proof(), false).await.unwrap();
        undo_via(
            &door,
            &a,
            "fix/a",
            "emp-david",
            "t",
            "no longer paired",
            false,
        )
        .await
        .unwrap();
        let a_after = read_via(&door, &a).await.unwrap();
        assert_eq!(car_fold::folded_into(&a_after), None);
        assert!(car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty());
        assert!(
            boss_jobs::car_release::review_step(&a_after)
                .and_then(|s| s.pointer("/metadata/hold"))
                .is_some(),
            "the undo leaves the car held: {a_after:#}"
        );

        // The same fold again, then a claim left standing by an undo that
        // stopped after its mark: running the undo again withdraws it.
        land(&door, &a, &b, &proof(), false).await.unwrap();
        let unfold =
            car_fold::unfold_body(&read_via(&door, &a).await.unwrap(), "x", "t", "why").unwrap();
        let a_review = boss_jobs::car_release::review_step(&a_after)
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .unwrap()
            .to_string();
        door.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{a}/steps/{a_review}/metadata"),
            Some(unfold),
        )
        .await
        .unwrap();
        assert_eq!(
            car_fold::carries(&read_via(&door, &b).await.unwrap()),
            vec![a.clone()],
            "the claim still stands on {b_review}"
        );
        undo_via(&door, &a, "fix/a", "emp-david", "t", "finish", false)
            .await
            .unwrap();
        assert!(car_fold::carries(&read_via(&door, &b).await.unwrap()).is_empty());
        let refused = undo_via(&door, &a, "fix/a", "emp-david", "t", "again", false)
            .await
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("nothing to undo"),
            "{refused:#}"
        );
    }

    /// The carrier, read back, is the second half of the confirmation.
    #[test]
    fn a_fold_is_confirmed_only_while_its_carrier_is_unfolded_and_claims_it() {
        let car = "ade746a1-0000";
        let carrier = |review_md: Value| {
            json!({"id": "a4d3f84e-0000", "metadata": {},
                   "steps": [{"id": "r", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
                              "status": "ready", "metadata": review_md}]})
        };
        let entry = |tokens: Value| json!({ car_fold::CARRIES: { car: { "branch": "fix/a", "claims": tokens } } });
        carrier_confirmed(&carrier(entry(json!(["t1", "t2"]))), car, "t2")
            .expect("unfolded and holding this fold's claim");
        let mut folded = entry(json!(["t1"]));
        folded[car_fold::FOLDED_INTO] = json!(car);
        assert!(
            carrier_confirmed(&carrier(folded), car, "t1")
                .unwrap_err()
                .contains("reads folded into car ade746a1")
        );
        // Another fold's claim on the same car is not this fold's.
        assert!(
            carrier_confirmed(&carrier(entry(json!(["t1"]))), car, "t2")
                .unwrap_err()
                .contains("no longer holds the claim its mark rests on")
        );
        assert!(
            carrier_confirmed(&carrier(json!({})), car, "t1")
                .unwrap_err()
                .contains("no longer holds the claim")
        );
    }

    /// The other interleaving: B->A runs to its end before A->B's FIRST
    /// judged write, after A->B read both cars unfolded.
    #[tokio::test]
    async fn opposite_folds_cannot_both_land_when_one_finishes_first() {
        let (base, [(a, _), (b, _)]) = served_held_cars().await;
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            trigger: None,
            other: (b.clone(), a.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        let into = folds(&door, &[&a, &b]).await;
        no_folded_carrier(&[&a, &b], &into);
        assert_eq!(into[1].as_deref(), Some(a.as_str()), "B->A landed first");
        assert!(answer.is_err(), "A->B is refused: B is folded: {into:?}");
    }

    /// A CARRIER'S STATE CHANGED under the write (review c975bf9e P2,
    /// "carrier state changes"): A->B is about to write when B is folded
    /// into a third car C. A must not end folded into a folded car.
    #[tokio::test]
    async fn a_carrier_folded_elsewhere_under_the_write_refuses_the_fold() {
        let (base, cars) = served_cars(&["fix/a", "fix/b", "fix/c"]).await;
        let [(a, a_review), (b, _), (c, _)] = <[(String, String); 3]>::try_from(cars).unwrap();
        let door = Opposing {
            wire: signed_wire(base.clone()),
            base,
            trigger: Some(format!("/api/jobs/{a}/steps/{a_review}/metadata")),
            other: (b.clone(), c.clone()),
            raced: std::sync::atomic::AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        };
        let answer = land(&door, &a, &b, &proof(), false).await;
        let into = folds(&door, &[&a, &b, &c]).await;
        no_folded_carrier(&[&a, &b, &c], &into);
        assert_eq!(
            answer.is_ok(),
            into[0].as_deref() == Some(b.as_str()),
            "{answer:?} {into:?} {:?}",
            door.answer.lock().unwrap()
        );
    }

    fn signed_wire(base: String) -> crate::steps::Wire {
        crate::steps::Wire::at(
            base,
            Some(crate::identity::Caller {
                id: "claude@algedonic.dev".into(),
                source: crate::identity::Source::Env,
            }),
        )
        .unwrap()
    }

    /// THE RACE, through the verb's own writer (review e1dfd7f8 P1). The
    /// car read HELD; a legitimate release lands before the fold's write.
    /// The judged write is refused whole, the fold reads again, and its
    /// second plan carries a hold of its own — so what the verb reports
    /// as folded is folded AND held, never folded and free to board.
    #[tokio::test]
    async fn a_release_under_the_folds_write_is_answered_by_a_fold_that_holds() {
        let (base, [(car, review), (carrier, _)]) = served_held_cars().await;
        let door = Racing {
            wire: signed_wire(base),
            race: Some((
                format!("/api/jobs/{car}/steps/{review}/metadata"),
                json!({ "hold": null }),
            )),
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        let after = land(&door, &car, &carrier, &proof(), false)
            .await
            .expect("the fold lands on its second read");
        assert!(door.raced.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            car_fold::folded_into(&after).as_deref(),
            Some(carrier.as_str())
        );
        let hold = boss_jobs::car_release::review_step(&after)
            .and_then(|s| s.pointer("/metadata/hold"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        assert!(
            hold.contains(&carrier[..8]),
            "held by the fold itself: {after:#}"
        );

        // The control: no race, and the car's own hold and reason stay.
        let (base, [(car, _), (carrier, _)]) = served_held_cars().await;
        let door = Racing {
            wire: signed_wire(base),
            race: None,
            raced: std::sync::atomic::AtomicBool::new(false),
        };
        let after = land(&door, &car, &carrier, &proof(), false).await.unwrap();
        assert_eq!(
            boss_jobs::car_release::review_step(&after).and_then(|s| s.pointer("/metadata/hold")),
            Some(&json!("waits for its adversarial review"))
        );
    }

    /// The read-back is the only confirmation, and it asks all three
    /// things: the carrier named, the car held, no train aboard.
    #[test]
    fn a_fold_is_confirmed_only_folded_held_and_at_the_dock() {
        let carrier = "a4d3f84e-0000-4000-8000-000000000000";
        let car = |review_md: Value, md: Value| {
            json!({"id": "ade746a1-0000", "metadata": md,
                   "steps": [{"id": "r", "spec_slug": "review", "title": boss_jobs::car::REVIEW,
                              "status": "ready", "metadata": review_md}]})
        };
        let folded = json!({ car_fold::FOLDED_INTO: carrier, "hold": "folded" });
        confirmed(&car(folded.clone(), json!({})), carrier).expect("folded, held, docked");
        let unheld = json!({ car_fold::FOLDED_INTO: carrier });
        assert!(
            confirmed(&car(unheld, json!({})), carrier)
                .unwrap_err()
                .contains("NOT HELD")
        );
        assert!(
            confirmed(&car(folded, json!({"train": "7a1b2c3d-0000"})), carrier)
                .unwrap_err()
                .contains("boarded train 7a1b2c3d")
        );
        assert!(
            confirmed(&car(json!({"hold": "x"}), json!({})), carrier)
                .unwrap_err()
                .contains("folded_into None")
        );
    }

    /// A replay is the operator's judgement, as it is for a retirement.
    #[test]
    fn a_replayed_commit_needs_its_acceptance() {
        let twin = Commit {
            sha: "697951cd".into(),
            patch_id: Some("p-a".into()),
            authored: "t <t@t> 1".into(),
            subject: "s".into(),
        };
        let replay = Commit {
            sha: "2213c8f7".into(),
            patch_id: Some("p-b".into()),
            ..twin.clone()
        };
        let judged = judge(&[twin], &[replay], None);
        assert!(
            fold_verdict(&judged, false)
                .unwrap_err()
                .contains("--accept-replay")
        );
        fold_verdict(&judged, true).expect("accepted");
    }
}
