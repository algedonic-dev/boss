//! A CAR FOLDED INTO ITS CARRIER — the pure half of `boss car fold`
//! (backlog 6e6ab9ac, design 2f75d67d).
//!
//! WHY. On 2026-10-16 David held car ade746a1 (the gate builds the web
//! app once) to release it only together with car a4d3f84e (bun cache
//! on the seed volume), so no gate would run with a cold bun cache. The
//! only place that intent could be written was a `handoff_20261016`
//! metadata note, which nothing reads. ade746a1 was released at 04:10Z
//! by a person and rode train #1197 alone; every gate after that
//! converge ran cold. The release door and the conductor did what the
//! record told them. The record could not hold the constraint.
//!
//! THE DECISION (design 2f75d67d D1): two changes that must land
//! together are ONE car. No co-landing edge is built — an edge is a
//! coupled state seven readers would each have to honour. Instead the
//! commits ride on the carrier's branch, and the car they came from is
//! FOLDED into it: `folded_into` on its review step names the carrier, with the
//! patch-id proof that the carrier's branch holds every commit, and the
//! car is held so it cannot board on its own. When the carrier lands,
//! the folded car is retired `landed-twin` (car 2 of the plan).
//!
//! NO RELEASE LIFTS A FOLDED CAR (Q1, David 2026-11-13): the 10-16 slip
//! was a person's release, so a door that yields to a person would not
//! have stopped it. [`refuse_release`] is asked by
//! [`crate::car_release::may_release_as`], which every hold-lifting door
//! already asks — the review release (`POST /api/jobs/{car}/release`),
//! the step merge door clearing a review step's `hold`, the bare `boss
//! release`, the strike release — and the yard's Release control is drawn
//! only where that judgement says releasable. The road back is explicit
//! and recorded: [`unfold_body`] (`boss car fold <car> --undo --why`)
//! clears the marker with a reason and leaves the car at the dock,
//! STILL HELD, and then it releases as any held car does.
//!
//! WHY THE HOLD AND NOT A NEW DOCK TERM. "Not boardable" already has one
//! definition — the review step's `hold`, read by `stranded::marked` in
//! the conductor's `parked_ready`, the loading-dock row's
//! `metadata_unmarked`, the yard's held lane and `boss orient`. A fold
//! reuses it rather than teaching each of them a second key, which is
//! the drift CLAUDE.md §9a describes. A car already held keeps its own
//! hold and reason: the fold adds the marker, and an undo leaves it held
//! for the reason it was held before.
//!
//! WHY THE MARKER LIVES ON THE REVIEW STEP, BESIDE THE HOLD (review
//! e1dfd7f8 P1, Codex 2026-11-14). The first cut wrote `folded_into` on
//! the JOB and the hold on the review step: two rows, two writes, each
//! planned on a read taken before a git proof that can run for minutes.
//! A car read held got no hold write, so a release landing during the
//! proof — legitimate, since no fold existed yet — left a car the verb
//! then acknowledged as folded standing UNHELD. Now the marker, its proof
//! and (when the car is unheld) the hold are ONE merge on ONE row,
//! carrying the keys it judged ([`FoldWrites::expect`], sent in
//! [`crate::step_metadata_write::EXPECT_HEADER`]): a hold that moved
//! since the read refuses the whole write, and nothing lands. The other
//! direction is fenced the same way: [`FOLDED_INTO`] is one of the keys
//! every release write judges ([`crate::car_release::release_write_expectation`]),
//! so a release that read the step before the fold landed is refused at
//! its write rather than lifting a folded car's hold.

use serde_json::{Value, json};

use crate::car::{REVIEW, REVIEW_SLUG, find_step, hold_body, is_open};

/// The review-step metadata key naming the car a folded car's commits
/// ride on — the carrier's full id. On the review step, beside the hold
/// it keeps on, so one write sets both (review e1dfd7f8 P1).
pub const FOLDED_INTO: &str = "folded_into";
/// The proof that the carrier's branch holds every commit of the folded
/// car, beside [`FOLDED_INTO`] on the review step.
pub const FOLD_EVIDENCE: &str = "fold_evidence";
/// The record an undone fold leaves on the review step: the carrier it
/// named, its proof, and who undid it, when and why.
pub const UNFOLDED: &str = "unfolded";
/// The claim token a folded car's mark rests on, on its review step beside
/// [`FOLDED_INTO`]: the token its fold laid in the carrier's [`CARRIES`]
/// entry. An undo withdraws exactly this token (review f23cfd03 P2).
pub const FOLD_CLAIM: &str = "fold_claim";
/// The claim tokens of this car that were withdrawn as STRANDED, on its
/// review step: token to `{carrier, by, at, why}` — the record of the
/// recovery, and the fence that makes it safe.
///
/// WHY (review e01261bd P2, Codex 2026-11-22). A fold stopped between its
/// claim and its mark leaves its token on the carrier, and no invocation
/// owns it any more: a rerun lays a token of its own, and an undo
/// withdraws only the token its mark recorded. So the stopped token stood
/// for good and the carrier could never be folded. A token whose fold may
/// still be running cannot simply be deleted from the carrier — its mark,
/// planned on a read that still held it, would land on a claim that is
/// gone. So a stranded token is first RETIRED here, on the car's own row,
/// judged on the car not being folded on it: once retired no mark can
/// rest on it ([`fold_writes`] refuses a retired token and is judged on
/// this key as read), and a mark that landed first makes the retirement
/// refuse. Only then is it withdrawn from the carrier ([`withdraw_claim`]).
/// The live fold's own token is never stranded ([`stranded_claims`]).
pub const FOLD_CLAIMS_RETIRED: &str = "fold_claims_retired";
/// The CARRIER's half of a fold, on the carrier's review step: an object
/// keyed by the id of each car folded (or being folded) into it, each
/// `{"branch": <its branch>, "claims": [<token>, ...]}` — one token per
/// fold invocation that laid a claim and has not withdrawn it.
///
/// WHY A TOKEN PER INVOCATION (review f23cfd03 P2, Codex 2026-11-22). The
/// first cut of this key was id to branch, and a fold that laid a claim
/// withdrew "its" claim when its mark did not land. Two identical A->B
/// folds share that one entry: the one whose mark lost withdrew the entry
/// the other's landed mark rested on, A stood folded into a B claiming
/// nothing, and B could then be folded into C. A claim now belongs to the
/// invocation that laid it: a withdrawal removes only its own token, and
/// the entry goes only when no token is left. The mark records its token
/// ([`FOLD_CLAIM`]) so an undo withdraws exactly the claim the fold rests
/// on, and a mark is planned only while the carrier's entry still holds
/// its own token — so a folded car's token is always in its carrier's
/// entry, removed only after the mark is gone.
///
/// WHY THE CARRIER IS WRITTEN AT ALL (review c975bf9e P2, Codex
/// 2026-11-19). The fold's one judged write fenced only the folded car's
/// own review step, and the carrier's state was a read taken beside it.
/// A->B and B->A, each reading both cars unfolded, then both landed —
/// neither write named a key the other changed — and the verb confirmed
/// A folded into B while B was folded into A: two held cars, neither the
/// car that will land. A fold is now TWO judged writes, each on the row
/// whose state it rests on, in this order:
///
/// 1. the claim ([`claim_writes`]): this fold's token into the car's
///    entry in the carrier's [`CARRIES`], judged on the carrier's
///    [`FOLDED_INTO`] — refused once the carrier is folded;
/// 2. the mark ([`fold_writes`]): [`FOLDED_INTO`] and [`FOLD_CLAIM`] on
///    the car, judged on the car's own [`CARRIES`] — refused once anything
///    is claimed on it, and only planned on a carrier whose entry for the
///    car holds this fold's token.
///
/// Each row's two keys are judged under that row's lock, and a token
/// leaves an entry only by its own fold's hand (see the token note above),
/// so for any car "folded" and "carrying" exclude each other at every
/// instant, and no interleaving of folds — opposite, chained or
/// duplicate — leaves a car folded into a folded car. Claim
/// before mark is what makes a failure safe: a fold stopped between the
/// two leaves a claim on a carrier (which only stops THAT car being
/// folded, until it is withdrawn as stranded: [`FOLD_CLAIMS_RETIRED`]), never
/// a mark without one.
pub const CARRIES: &str = "carries";

/// The FULL heads a fold's proof was read at, on the folded car's review
/// step beside [`FOLDED_INTO`]: `{"source": <the folded car's head whose
/// commits were matched>, "carrier": <the carrier head that holds them>}`.
/// The carrier's [`CARRIES`] entry records the same carrier head as
/// `head`.
///
/// WHY (review 8d84d014 F1, Codex 2026-11-26). The first cut bound the
/// proof to presentation text — the evidence line, whose carrier label
/// held an ABBREVIATED head — and nothing after the proof read compared a
/// head at all. A carrier re-railed onto a head missing one of the
/// commits, after the proof and before the mark, passed every check, and
/// the verb printed a confirmed fold over a carrier that no longer
/// carried the change. Now the carrier head proved must be the head the
/// carrier LANDS ([`landing_head`], its green receipt's), both writes and
/// the read-back refuse a carrier landing any other, and a carrier whose
/// head is replaced after the fold does not board ([`unproven_carriage`]).
pub const FOLD_HEADS: &str = "fold_heads";

/// What `boss car fold` proved, bound to the full heads it read: the
/// evidence line for people, and the two heads for every judgement that
/// follows (review 8d84d014 F1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldProof {
    /// The evidence line, as `boss car retire` writes it.
    pub evidence: String,
    /// The folded car's head whose commits were matched, in full.
    pub source_head: String,
    /// The carrier head that holds them, in full — the head it lands.
    pub carrier_head: String,
}

impl FoldProof {
    /// The [`FOLD_HEADS`] value this proof records.
    pub fn heads(&self) -> Value {
        json!({ "source": self.source_head.trim(), "carrier": self.carrier_head.trim() })
    }

    /// `Err` unless both heads are full object names: an abbreviation is a
    /// prefix many heads share, so it binds nothing.
    fn full(&self) -> Result<(), String> {
        for (what, head) in [("car", &self.source_head), ("carrier", &self.carrier_head)] {
            let head = head.trim();
            if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "the fold's proof names the {what} head {head:?}, which is not a full commit \
                     id — a proof binds the heads it read in full (review 8d84d014 F1); nothing \
                     was written"
                ));
            }
        }
        Ok(())
    }
}

/// The head a car LANDS: the one its green receipt vouches for (the
/// re-gate's `regate_receipt`, else the gate step's), which is the head
/// the dock boards and the train merges. `None` without a green.
pub fn landing_head(car: &Value) -> Option<String> {
    crate::car::select_receipt(car)?
        .get("head")?
        .as_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string)
}

/// PURE: `Ok` while `carrier` lands `proof`'s carrier head; the refusal
/// names both heads.
fn lands_the_proved_head(carrier: &Value, proof: &FoldProof) -> Result<(), String> {
    proof.full()?;
    let proved = proof.carrier_head.trim();
    match landing_head(carrier) {
        Some(lands) if lands == proved => Ok(()),
        lands => Err(format!(
            "carrier car {} lands {} but the fold proved its commits on {proved} — a carrier \
             re-railed since the proof may not carry them (review 8d84d014 F1). Nothing was \
             written; fold again, and the proof is read at the head it lands",
            short(carrier),
            lands.as_deref().unwrap_or("no green head")
        )),
    }
}

/// PURE: why `carrier` must NOT board — a car claimed on it whose claim
/// was proved at another head than the one it lands now, or names no
/// head (fail closed) — or `None`. The conductor's boarding predicate
/// asks it, so a carrier whose head was replaced after a fold (a re-gate
/// refreshing it in place, `boss rerail --finish`) does not land a head
/// no fold was proved on. The road is recorded: undo the fold, and fold
/// again on the head it lands now (review 8d84d014 F1).
pub fn unproven_carriage(carrier: &Value) -> Option<String> {
    unproven_carriage_at(carrier, landing_head(carrier).as_deref())
}

/// PURE: [`unproven_carriage`] judged at `lands`, the head the carrier
/// lands — passed in by a door about to write that head, which has not
/// landed on the record yet ([`carriage_hold`]).
///
/// The reason names both roads back (review ecb0a95f N1): a live fold is
/// undone with `--undo`, and a claim no fold rests on — one stopped
/// between its claim and its mark — is withdrawn with `--undo --stranded
/// <carrier>`, where a plain `--undo` answers "carries no fold".
pub fn unproven_carriage_at(carrier: &Value, lands: Option<&str>) -> Option<String> {
    let claimed = review_md(carrier).get(CARRIES)?.as_object()?;
    let lands = lands.map(str::trim).filter(|h| !h.is_empty());
    let mut ids: Vec<&String> = claimed.keys().collect();
    ids.sort();
    ids.into_iter().find_map(|id| {
        let proved = claimed[id]
            .get("head")
            .and_then(Value::as_str)
            .map(str::trim);
        (proved.is_none() || proved != lands).then(|| {
            let c = short(carrier);
            format!(
                "carrier car {c} lands {} but car {}'s fold was proved at {} — it does not board \
                 a head no fold was proved on. `boss car fold <that car> --undo --why <reason>` \
                 ends that fold (a claim no fold rests on: `boss car fold <that car> --undo \
                 --stranded {c} --why <reason>`); fold it again on the head the carrier lands, \
                 then release the carrier",
                lands.unwrap_or("no green head"),
                &id[..8.min(id.len())],
                proved.unwrap_or("no recorded head")
            )
        })
    })
}

/// PURE: the hold a door that REPLACES a carrier's green head writes when
/// a car claimed on the carrier was proved at another head than `head`,
/// the one the door is about to give it — or `None`: every claim was
/// proved on `head`, nothing is claimed, the review step is finished or
/// absent, or a hold is on already (that hold stands, and the release
/// that would lift it is refused by name: [`refuse_release`]).
///
/// WHY (review ecb0a95f B1, Codex 2026-11-27). The F1 repair made the
/// conductor refuse to board such a carrier, and nothing else said so:
/// `parked_ready` kept only `is_some()` of [`unproven_carriage`], the dock
/// walk skipped the car with no skip reason, the loading-dock row still
/// counted it boardable, and the refresh door reported success. A
/// carrier re-gated after a CHANGES review then stalled with the change
/// folded into it and no reason on any record. Its three doors — the
/// auto-park refresh (`ParkAction::Refresh`), `boss rerail --finish` and
/// `boss park` (review 5c2f0b26 B1-residual), all through the one re-gate
/// builder `crate::car::regate`, which asks this —
/// write the hold before the new head lands, so the carrier stands HELD with
/// the reason, which every hold reader already shows: the dock row, the
/// yard's held lane, `boss orient`.
///
/// Judged on the review step's hold, its head and the claims as read
/// ([`crate::car::hold_as_judged`] plus [`CARRIES`]): a hold placed, or a
/// fold undone or proved again, since the read refuses the write, and the
/// door judges again on a fresh read.
pub fn carriage_hold(carrier: &Value, head: &str) -> Option<FoldWrites> {
    let reason = unproven_carriage_at(carrier, Some(head))?;
    let review = find_step(carrier, REVIEW_SLUG, REVIEW)?;
    if matches!(str_at(review, "/status"), "completed" | "skipped") {
        return None;
    }
    let (review_step, md) = review_step_id(carrier).ok()?;
    if crate::stranded::marked(md, "hold").is_some() {
        return None;
    }
    let mut expect = crate::car::hold_as_judged(md);
    expect.insert(CARRIES.into(), as_read(md, CARRIES));
    Some(FoldWrites {
        review_step,
        body: hold_body(md, &reason),
        expect,
    })
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

fn short(car: &Value) -> &str {
    let id = str_at(car, "/id");
    &id[..8.min(id.len())]
}

fn target(car: &Value) -> &str {
    let branch = str_at(car, "/metadata/branch");
    if branch.is_empty() {
        short(car)
    } else {
        branch
    }
}

fn review_md(car: &Value) -> &Value {
    find_step(car, REVIEW_SLUG, REVIEW)
        .and_then(|s| s.get("metadata"))
        .unwrap_or(&Value::Null)
}

/// The carrier a car is folded into, read off its review step the way
/// every marker is read (`stranded::marked`: `null`, `false` and blank
/// are no fold).
pub fn folded_into(car: &Value) -> Option<String> {
    crate::stranded::marked(review_md(car), FOLDED_INTO)
}

/// The cars a carrier's review step claims ([`CARRIES`]), by id, sorted.
pub fn carries(car: &Value) -> Vec<String> {
    let mut ids: Vec<String> = review_md(car)
        .get(CARRIES)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    ids.sort();
    ids
}

/// The claim tokens `carrier`'s entry for `car_id` holds, in order.
pub fn claim_tokens(carrier: &Value, car_id: &str) -> Vec<String> {
    review_md(carrier)
        .pointer(&format!("/{CARRIES}/{car_id}/claims"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The claim token a folded car's mark rests on ([`FOLD_CLAIM`]).
pub fn fold_claim(car: &Value) -> Option<String> {
    crate::stranded::marked(review_md(car), FOLD_CLAIM)
}

/// Is `token` one of `car`'s retired claims ([`FOLD_CLAIMS_RETIRED`])?
pub fn claim_retired(car: &Value, token: &str) -> bool {
    review_md(car)
        .get(FOLD_CLAIMS_RETIRED)
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(token))
}

/// PURE: the tokens `carrier` holds for `car` that no live fold of `car`
/// rests on — every one, unless `car` is folded into THIS carrier, when
/// its mark's own token ([`FOLD_CLAIM`]) is kept out. Bounded by the
/// carrier's entry for the car.
pub fn stranded_claims(car: &Value, carrier: &Value) -> Vec<String> {
    let car_id = str_at(car, "/id");
    let live = (folded_into(car).as_deref() == Some(str_at(carrier, "/id")))
        .then(|| fold_claim(car))
        .flatten();
    claim_tokens(carrier, car_id)
        .into_iter()
        .filter(|t| Some(t) != live.as_ref())
        .collect()
}

/// PURE: the merge that RETIRES `token` on `car`'s review step before it
/// is withdrawn from `carrier_id` as stranded ([`FOLD_CLAIMS_RETIRED`]),
/// judged on the car's fold, its mark's token and its retired tokens as
/// read — so a mark that lands on `token` first refuses it. `None` when
/// no retirement is needed: the token is retired already, or the car's
/// review step is terminal, where no mark can land at all. `Err` for the
/// token a live fold of `car` into `carrier_id` rests on, and for a blank
/// reason — the recovery is recorded with why.
pub fn retire_claim(
    car: &Value,
    carrier_id: &str,
    token: &str,
    by: &str,
    at: &str,
    why: &str,
) -> Result<Option<FoldWrites>, String> {
    if why.trim().is_empty() {
        return Err("--why is blank — withdrawing a stranded claim says why, on the record".into());
    }
    if folded_into(car).as_deref() == Some(carrier_id) && fold_claim(car).as_deref() == Some(token)
    {
        return Err(format!(
            "claim {token} is the one car {}'s fold into car {} rests on — it is live, not \
             stranded; `boss car fold {} --undo --why <reason>` ends that fold",
            short(car),
            &carrier_id[..8.min(carrier_id.len())],
            target(car)
        ));
    }
    if claim_retired(car, token) {
        return Ok(None);
    }
    let review = find_step(car, REVIEW_SLUG, REVIEW)
        .ok_or_else(|| format!("car {} has no review step", short(car)))?;
    if matches!(str_at(review, "/status"), "completed" | "skipped") || !is_open(car) {
        return Ok(None);
    }
    let (review_step, md) = review_step_id(car)?;
    let mut retired = md
        .get(FOLD_CLAIMS_RETIRED)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    retired.insert(
        token.to_string(),
        json!({ "carrier": carrier_id, "by": by, "at": at, "why": why.trim() }),
    );
    let mut expect = serde_json::Map::new();
    for key in [FOLDED_INTO, FOLD_CLAIM, FOLD_CLAIMS_RETIRED] {
        expect.insert(key.into(), as_read(md, key));
    }
    Ok(Some(FoldWrites {
        review_step,
        body: json!({ (FOLD_CLAIMS_RETIRED): retired }),
        expect,
    }))
}

/// The review step's value of `key` exactly as read (`null` = absent),
/// for the judgement a write carries.
fn as_read(review_md: &Value, key: &str) -> Value {
    review_md.get(key).cloned().unwrap_or(Value::Null)
}

fn review_step_id(car: &Value) -> Result<(String, &Value), String> {
    let review = find_step(car, REVIEW_SLUG, REVIEW)
        .ok_or_else(|| format!("car {} has no review step", short(car)))?;
    let id = str_at(review, "/id").to_string();
    if id.is_empty() {
        return Err(format!("car {}'s review step has no id", short(car)));
    }
    Ok((id, review.get("metadata").unwrap_or(&Value::Null)))
}

/// PURE: the release door's refusal for a folded car (design 2f75d67d
/// Q1). `Ok` for a car that carries no fold. The refusal binds every
/// actor, a person included, and names the recorded road back.
///
/// A CARRIER WHOSE CARRIAGE IS UNPROVEN AT THE HEAD IT LANDS is refused
/// too (review ecb0a95f B1): a hold placed for another reason — a gate's
/// `--hold`, a review hold — would otherwise lift into a car the
/// conductor skips with no record. Judged only on a read that names the
/// head it lands: the step merge door reads the review step and the job's
/// metadata, not the gate step, so a carrier never re-gated since its
/// fold (its green on the gate step, the head the fold proved) reads no
/// head there. Every head a door gives a carrier after its fold is
/// written to the job's `regate_receipt`, which that read carries.
pub fn refuse_release(car: &Value) -> Result<(), String> {
    if let Some(why) = landing_head(car)
        .is_some()
        .then(|| unproven_carriage(car))
        .flatten()
    {
        return Err(format!(
            "{why}. No release lifts its hold until then, a person's included (review ecb0a95f \
             B1). Nothing was written."
        ));
    }
    let Some(into) = folded_into(car) else {
        return Ok(());
    };
    let target = target(car);
    Err(format!(
        "car {} {target} is folded into car {} — its commits ride on that car's branch and it \
         lands when that car lands, so no release lifts its hold, a person's included (design \
         2f75d67d Q1). Nothing was written. The road back is recorded: `boss car fold {target} \
         --undo --why <reason>` puts it back on the dock, still held, and then it releases as \
         any held car does.",
        short(car),
        &into[..8.min(into.len())],
    ))
}

/// One judged merge onto one car's review step — a fold's mark
/// ([`fold_writes`]), its claim on the carrier ([`claim_writes`]) or the
/// claim's withdrawal ([`withdraw_claim`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FoldWrites {
    /// The review step written — for the mark, the car's, the row the
    /// hold and the marker share; for a claim, the carrier's.
    pub review_step: String,
    /// The merge: [`FOLDED_INTO`] and [`FOLD_EVIDENCE`], plus the hold
    /// when the car is not held already. A car already held keeps its own
    /// hold and reason; this body does not touch them.
    pub body: Value,
    /// The keys the plan was judged on, as read — the release door's own
    /// judgement ([`crate::car_release::release_write_expectation`]: the
    /// hold, its head, its releaser and [`FOLDED_INTO`]). Sent in
    /// [`crate::step_metadata_write::EXPECT_HEADER`], so a row that moved
    /// since the read refuses the write whole (409 `step_changed`) and the
    /// writer reads again: a fold planned on a hold that has since been
    /// lifted never lands without one.
    pub expect: serde_json::Map<String, Value>,
}

/// PURE: may `car` be folded into `carrier`? Every refusal names the
/// fact. Checked before any git is read, and again by [`fold_writes`].
///
/// - both are open cars, and not the same car;
/// - the car stands at the dock (its review step open) and is aboard no
///   train — a car in transit is the train's;
/// - the car is not folded already (undo first), and the carrier is not
///   itself folded — a fold names the car that will land;
/// - nothing is claimed on the car ([`CARRIES`]): a car others ride on is
///   a carrier, and folding it would leave them riding on a car that will
///   not land (review c975bf9e P2);
/// - the carrier is aboard no train: it would land the head it BOARDED,
///   which the commits pushed onto its branch since are not in.
pub fn may_fold(car: &Value, carrier: &Value) -> Result<(), String> {
    let id = short(car);
    if str_at(car, "/id").is_empty() || str_at(car, "/id") == str_at(carrier, "/id") {
        return Err(format!("car {id} cannot be folded into itself"));
    }
    if !is_open(car) {
        return Err(format!(
            "car {id} is {} — only a car at the dock is folded",
            str_at(car, "/status")
        ));
    }
    if let Some(into) = folded_into(car) {
        return Err(format!(
            "car {id} is already folded into car {} — undo that fold first (`boss car fold \
             {} --undo --why <reason>`)",
            &into[..8.min(into.len())],
            target(car)
        ));
    }
    let riding = carries(car);
    if !riding.is_empty() {
        return Err(format!(
            "car {id} carries car(s) {} — a car others are folded into is a carrier, and \
             folding it would leave them riding on a car that will not land. Undo those folds \
             first (`boss car fold <that car> --undo --why <reason>`); a claim no fold rests \
             on is a fold that stopped between its two writes — withdraw it on the record with \
             `boss car fold <that car> --undo --stranded {} --why <reason>`",
            riding
                .iter()
                .map(|r| &r[..8.min(r.len())])
                .collect::<Vec<_>>()
                .join(", "),
            target(car)
        ));
    }
    for (who, c) in [("car", car), ("carrier car", carrier)] {
        if crate::stranded::marked(c.get("metadata").unwrap_or(&Value::Null), "train").is_some() {
            return Err(format!(
                "{who} {} is aboard train {} — a car in transit is the train's, and it lands \
                 the head it boarded. Fold once the train has left it at the dock.",
                short(c),
                &str_at(c, "/metadata/train")[..8.min(str_at(c, "/metadata/train").len())]
            ));
        }
    }
    crate::car_release::holdable(car)?;
    if !is_open(carrier) {
        return Err(format!(
            "carrier car {} is {} — a fold names an OPEN car that will land; a car whose \
             carrier already landed is retired: `boss car retire {} --carried-by <carrier>`",
            short(carrier),
            str_at(carrier, "/status"),
            target(car)
        ));
    }
    if let Some(into) = folded_into(carrier) {
        return Err(format!(
            "carrier car {} is itself folded into car {} — fold into the car that will land",
            short(carrier),
            &into[..8.min(into.len())]
        ));
    }
    Ok(())
}

/// PURE: the fold's FIRST write — `car` claimed on `carrier`'s review
/// step ([`CARRIES`]), judged on the carrier's [`FOLDED_INTO`] and
/// [`CARRIES`] as read: a carrier folded since the read refuses it, and
/// so does another claim landing first (the writer reads again). Writing
/// a claim already there is harmless: it re-judges the carrier unfolded.
pub fn claim_writes(
    car: &Value,
    carrier: &Value,
    token: &str,
    proof: &FoldProof,
) -> Result<FoldWrites, String> {
    may_fold(car, carrier)?;
    lands_the_proved_head(carrier, proof)?;
    if token.trim().is_empty() {
        return Err("a claim names the fold that laid it, and its token is blank".into());
    }
    if claim_retired(car, token) {
        return Err(format!(
            "this fold's claim on car {} was withdrawn as stranded while it ran (car {}'s {}); \
             fold again",
            short(carrier),
            short(car),
            FOLD_CLAIMS_RETIRED
        ));
    }
    let (review_step, md) = review_step_id(carrier)?;
    let mut claimed = md
        .get(CARRIES)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let car_id = str_at(car, "/id").to_string();
    let mut tokens = claim_tokens(carrier, &car_id);
    if !tokens.iter().any(|t| t == token) {
        tokens.push(token.to_string());
    }
    claimed.insert(
        car_id,
        json!({ "branch": target(car), "claims": tokens, "head": proof.carrier_head.trim() }),
    );
    let mut expect = serde_json::Map::new();
    expect.insert(FOLDED_INTO.into(), as_read(md, FOLDED_INTO));
    expect.insert(CARRIES.into(), as_read(md, CARRIES));
    Ok(FoldWrites {
        review_step,
        body: json!({ (CARRIES): claimed }),
        expect,
    })
}

/// PURE: the merge that withdraws ONE claim — `token`, laid for `car_id`
/// — from `carrier`, judged on the claims as read; `None` when the
/// carrier's entry holds no such token. Only the token's owner withdraws
/// it: the fold that laid it, once its own mark is known not to have
/// landed, or the undo of the fold whose mark recorded it, after that
/// mark is cleared — never before, which would leave a folded car whose
/// carrier could then be folded. Every other fold's token, and so the
/// entry, stays (review f23cfd03 P2); the entry goes with its last token.
pub fn withdraw_claim(
    carrier: &Value,
    car_id: &str,
    token: &str,
) -> Result<Option<FoldWrites>, String> {
    let (review_step, md) = review_step_id(carrier)?;
    let Some(mut claimed) = md.get(CARRIES).and_then(Value::as_object).cloned() else {
        return Ok(None);
    };
    let tokens = claim_tokens(carrier, car_id);
    if !tokens.iter().any(|t| t == token) {
        return Ok(None);
    }
    let rest: Vec<&String> = tokens.iter().filter(|t| *t != token).collect();
    if rest.is_empty() {
        claimed.remove(car_id);
    } else if let Some(Value::Object(entry)) = claimed.get_mut(car_id) {
        entry.insert("claims".into(), json!(rest));
    }
    let left = if claimed.is_empty() {
        Value::Null
    } else {
        Value::Object(claimed)
    };
    let mut expect = serde_json::Map::new();
    expect.insert(CARRIES.into(), as_read(md, CARRIES));
    Ok(Some(FoldWrites {
        review_step,
        body: json!({ (CARRIES): left }),
        expect,
    }))
}

/// PURE: the fold's SECOND write, the mark — `car` folded into `carrier`
/// on `evidence` — or the refusal. The proof is the CLI's to judge (git
/// lives there); this refuses a blank one, because no evidence is not a
/// pass. Plan it on a read taken AFTER the proof and after the claim:
/// [`may_fold`] runs again here, so a car or carrier that boarded or was
/// folded meanwhile is refused at the write, and a carrier whose entry
/// for the car does not hold THIS fold's `token` is refused too — the
/// mark never lands before its own claim, nor on another fold's.
pub fn fold_writes(
    car: &Value,
    carrier: &Value,
    proof: &FoldProof,
    token: &str,
) -> Result<FoldWrites, String> {
    may_fold(car, carrier)?;
    let evidence = proof.evidence.as_str();
    if evidence.trim().is_empty() {
        return Err(
            "a fold records the PROOF that the carrier carries every commit, and it is blank \
             — no evidence is not a pass"
                .into(),
        );
    }
    let car_id = str_at(car, "/id");
    if claim_retired(car, token) {
        return Err(format!(
            "this fold's claim on car {} was withdrawn as stranded while it ran (car {}'s {}) \
             — nothing was written; fold again",
            short(carrier),
            short(car),
            FOLD_CLAIMS_RETIRED
        ));
    }
    if token.trim().is_empty() || !claim_tokens(carrier, car_id).iter().any(|t| t == token) {
        return Err(format!(
            "carrier car {} does not hold this fold's claim on car {} — a fold claims the car \
             on its carrier first, then marks it; nothing was written",
            short(carrier),
            short(car)
        ));
    }
    // The carrier as read AFTER the claim lands the head proved, and its
    // claim was laid at that head: a re-rail since the proof refuses the
    // mark (review 8d84d014 F1).
    lands_the_proved_head(carrier, proof)?;
    let claimed_at = review_md(carrier)
        .pointer(&format!("/{CARRIES}/{car_id}/head"))
        .and_then(Value::as_str)
        .map(str::trim);
    if claimed_at != Some(proof.carrier_head.trim()) {
        return Err(format!(
            "carrier car {}'s claim on car {} was laid at {} and this fold proved {} — nothing \
             was written; fold again",
            short(carrier),
            short(car),
            claimed_at.unwrap_or("no head"),
            proof.carrier_head.trim()
        ));
    }
    let (review_step, review_md) = review_step_id(car)?;
    let mut body = json!({
        (FOLDED_INTO): str_at(carrier, "/id"),
        (FOLD_EVIDENCE): evidence.trim(),
        (FOLD_CLAIM): token,
        (FOLD_HEADS): proof.heads(),
    });
    if crate::stranded::marked(review_md, "hold").is_none()
        && let (Some(md), Value::Object(hold)) = (
            body.as_object_mut(),
            hold_body(
                review_md,
                &format!(
                    "folded into car {} ({}) — it lands when that car lands",
                    short(carrier),
                    target(carrier)
                ),
            ),
        )
    {
        md.extend(hold);
    }
    // The release door's judgement, plus the car's own claims: a claim
    // landing on this car after the read makes it a carrier, and the mark
    // is refused rather than fold a car others now ride on (c975bf9e P2).
    let mut expect = crate::car_release::release_write_expectation(car);
    expect.insert(CARRIES.into(), as_read(review_md, CARRIES));
    expect.insert(FOLD_CLAIM.into(), as_read(review_md, FOLD_CLAIM));
    expect.insert(FOLD_HEADS.into(), as_read(review_md, FOLD_HEADS));
    // A token retired as stranded after this read refuses the mark.
    expect.insert(
        FOLD_CLAIMS_RETIRED.into(),
        as_read(review_md, FOLD_CLAIMS_RETIRED),
    );
    Ok(FoldWrites {
        review_step,
        body,
        expect,
    })
}

/// PURE: the review-step merge that undoes a fold (design 2f75d67d Q1):
/// the marker and its proof deleted, and [`UNFOLDED`] recording what was
/// undone, by whom, when and why. The hold is not written: the car stays
/// held, and then it releases as any held car does.
pub fn unfold_body(car: &Value, by: &str, at: &str, why: &str) -> Result<Value, String> {
    let Some(into) = folded_into(car) else {
        return Err(format!(
            "car {} carries no fold — there is nothing to undo",
            short(car)
        ));
    };
    if why.trim().is_empty() {
        return Err(
            "--why is blank — an undone fold says why the two changes no longer land \
             together, on the record"
                .into(),
        );
    }
    Ok(json!({
        (FOLDED_INTO): Value::Null,
        (FOLD_EVIDENCE): Value::Null,
        (FOLD_CLAIM): Value::Null,
        (FOLD_HEADS): Value::Null,
        (UNFOLDED): {
            "from": into,
            "evidence": review_md(car).get(FOLD_EVIDENCE).cloned().unwrap_or(Value::Null),
            "heads": review_md(car).get(FOLD_HEADS).cloned().unwrap_or(Value::Null),
            // The claim the undo withdraws next: a rerun of an undo whose
            // withdrawal did not land finishes it from this record.
            "claim": review_md(car).get(FOLD_CLAIM).cloned().unwrap_or(Value::Null),
            "by": by,
            "at": at,
            "why": why.trim(),
        },
    }))
}

/// The review-step keys a live fold writes on the folded car — every one
/// an end of the fold clears, and every one it is judged on.
pub const FOLD_KEYS: [&str; 4] = [FOLDED_INTO, FOLD_EVIDENCE, FOLD_CLAIM, FOLD_HEADS];

/// PURE: the judged merge a RETIREMENT through `slug` writes to end the
/// fold it read on `car` — `None` for a car carrying no fold. The body
/// clears [`FOLD_KEYS`] and records [`UNFOLDED`]; the expectation is
/// those keys AS READ.
///
/// WHY JUDGED (review 8d84d014 F2, Codex 2026-11-26). The first cut sent
/// this merge with no expectation. A retirement planned on fold A, when A
/// was undone and a new fold B committed before its write, cleared B's
/// marker and proof with A's evidence and left B's token on both packets
/// — and the hold clear after it then saw the erased marker rather than
/// the fold it should have kept. Judged on the fold as read, that write
/// is refused (409 `step_changed`) and B stands.
pub fn retire_unfold(car: &Value, slug: &str) -> Option<FoldWrites> {
    let into = folded_into(car)?;
    let (review_step, md) = review_step_id(car).ok()?;
    let mut body = serde_json::Map::new();
    let mut expect = serde_json::Map::new();
    for key in FOLD_KEYS {
        body.insert(key.into(), Value::Null);
        expect.insert(key.into(), as_read(md, key));
    }
    body.insert(
        UNFOLDED.into(),
        json!({
            "from": into,
            "evidence": as_read(md, FOLD_EVIDENCE),
            "claim": as_read(md, FOLD_CLAIM),
            "heads": as_read(md, FOLD_HEADS),
            "why": retired_through(slug),
        }),
    );
    Some(FoldWrites {
        review_step,
        body: Value::Object(body),
        expect,
    })
}

/// The `why` a retirement's unfold records ([`retire_unfold`]) — ONE
/// spelling, read back by [`carried_home`] to tell a retirement stopped
/// after its unfold from a person's undo (CLAUDE.md §9a).
fn retired_through(slug: &str) -> String {
    format!("retired through `{slug}`")
}

/// PURE: the retirement `car` is owed now that `carrier` — the car it is
/// folded into — has landed, or why it is left alone (design 2f75d67d D2,
/// car 2 of the plan; backlog 6e6ab9ac).
///
/// WHY. Car 1 built the fold and left its end to a person: a folded car
/// stood held at the dock after its carrier landed until someone ran
/// `boss car retire --carried-by`. The decision was that the carrier's
/// landing retires it `landed-twin`, because the retirement `boss car
/// retire` writes already covers the terminal — so this answers the same
/// [`crate::car_retire::Retirement`] that verb builds, and the writes are
/// [`crate::car_retire::retire_writes`]'s.
///
/// NO NEW GIT PROOF. The fold proved by patch-id that the carrier head
/// [`FOLD_HEADS`] names holds every commit of the car, and the conductor
/// refuses to board a carrier landing any other head
/// ([`unproven_carriage`]). So the carriage is proven when the carrier
/// BOARDED that head (`boarded_head`, the conductor's write) and merged,
/// and was not unlanded since. Anything short of that is refused by name,
/// and the car stays folded and held: no evidence is not a pass.
///
/// RESUMABLE. A retirement's first review-step write ends the fold
/// ([`retire_unfold`]), so a retirement stopped after it reads unfolded.
/// The [`UNFOLDED`] record that write left — this carrier, the
/// retirement's own `why` — carries the proof and heads, and answers the
/// same retirement again. A person's undo records a reason of their own
/// and is never finished as a retirement.
///
/// A PERSON'S BRAKE STAYS A PERSON'S. An operator stop or a reserved
/// release ([`crate::car::RELEASER`]) on the review step is lifted by no
/// automation ([`crate::car_release::may_release_as`]), so the car is
/// left for a person rather than half retired.
pub fn carried_home(car: &Value, carrier: &Value) -> Result<crate::car_retire::Retirement, String> {
    let carrier_id = str_at(carrier, "/id");
    let c8 = short(carrier);
    let md = review_md(car);
    let resumed = (retiring_from(md) == Some(carrier_id))
        .then(|| md.get(UNFOLDED).cloned())
        .flatten();
    let (evidence, heads) = match (folded_into(car), resumed) {
        (Some(into), _) if into == carrier_id => {
            (as_read(md, FOLD_EVIDENCE), as_read(md, FOLD_HEADS))
        }
        (_, Some(u)) => (
            u.get("evidence").cloned().unwrap_or(Value::Null),
            u.get("heads").cloned().unwrap_or(Value::Null),
        ),
        _ => {
            return Err(format!(
                "car {} is not folded into carrier car {c8}, and no retirement through it was \
                 stopped part-way — nothing to carry home",
                short(car)
            ));
        }
    };
    for key in [crate::car::OPERATOR_STOP, crate::car::RELEASER] {
        if md.get(key).is_some() {
            return Err(format!(
                "car {} carries {key} on its review step, which no automation lifts — it is a \
                 person's to retire: `boss car retire {} --carried-by {}`",
                short(car),
                target(car),
                target(carrier)
            ));
        }
    }
    if str_at(carrier, "/metadata/merged") != "true" {
        return Err(format!(
            "carrier car {c8} has not landed (no merged marker) — car {} waits folded",
            short(car)
        ));
    }
    if str_at(carrier, "/metadata/unlanded") == "true" {
        return Err(format!(
            "carrier car {c8} was unlanded after its merge — car {} waits folded",
            short(car)
        ));
    }
    let proved = heads
        .get("carrier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            format!(
                "car {}'s fold records no full head for carrier car {c8} — no landing can be \
                 matched to a proof that binds nothing; retire it by hand",
                short(car)
            )
        })?;
    let boarded = str_at(carrier, "/metadata/boarded_head");
    if boarded != proved {
        return Err(format!(
            "carrier car {c8} landed {} but car {}'s fold proved its commits on {proved} — the \
             landing does not prove the carriage; retire it by hand once measured",
            if boarded.is_empty() {
                "no recorded head"
            } else {
                boarded
            },
            short(car)
        ));
    }
    let evidence = evidence
        .as_str()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or_else(|| format!("car {}'s fold records no evidence", short(car)))?;
    let train = str_at(carrier, "/metadata/train");
    Ok(crate::car_retire::Retirement::CarriedBy {
        by: target(carrier).to_string(),
        evidence: format!(
            "{evidence}; folded into carrier car {c8}, which landed {proved} on train {} \
             (design 2f75d67d D2)",
            &train[..8.min(train.len())]
        ),
    })
}

/// The carrier an [`UNFOLDED`] record on `review_md` names when a
/// retirement through `landed-twin` wrote it ([`retire_unfold`]) — never
/// a person's undo, which records a reason of its own. ONE reading, for
/// [`carried_home`]'s resume and [`stopped_retirement`] (CLAUDE.md §9a).
fn retiring_from(review_md: &Value) -> Option<&str> {
    let u = review_md.get(UNFOLDED)?;
    if u.get("why").and_then(Value::as_str)
        != Some(retired_through(crate::car_retire::LANDED_TWIN_SLUG).as_str())
    {
        return None;
    }
    u.get("from")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|f| !f.is_empty())
}

/// PURE: the carrier a retirement through `landed-twin` was retiring `car`
/// through when it STOPPED PART-WAY — its unfold landed, its terminal did
/// not — or `None`. Only an open car at the dock (review step open) with
/// no fold standing answers: a live fold is its carrier's arrival's to
/// retire, and a closed car is retired already.
///
/// WHY (landed review 2e45592d F1/F2 on car 8b0ba597, 2026-12-03). The
/// arrival pass visits only carriers aboard the ARRIVING train, listed
/// OPEN. A pass killed after the hold lift and before the marker (kill
/// -9, OOM, node loss — no in-process restore runs) left the car unfolded
/// and UNHELD, and only a redelivery of that same arrival could find it —
/// none once the event was acked or dead-lettered, or once
/// `jobs.run-car-probes` closed the carrier on the same arrival. The
/// record the unfold left names the carrier by id, so every arrival can
/// find the car on its own and read its carrier whatever its status.
pub fn stopped_retirement(car: &Value) -> Option<String> {
    if !is_open(car) || folded_into(car).is_some() {
        return None;
    }
    let review = find_step(car, REVIEW_SLUG, REVIEW)?;
    if !matches!(str_at(review, "/status"), "pending" | "ready" | "active") {
        return None;
    }
    retiring_from(review_md(car)).map(str::to_string)
}

/// The key [`stopped_retirement_hold`] sets inside the [`UNFOLDED`]
/// record when it puts the brake back: that stopped retirement has been
/// held again ONCE, and is never held again by an arrival (review
/// 0700203c B1). Inside the record, not beside it, so it belongs to that
/// one retirement: a later retirement writes a fresh record without it.
pub const HELD_AGAIN: &str = "held_again";

/// PURE: the hold that puts the brake back on a [`stopped_retirement`]
/// left UNHELD that cannot be finished now — `why` is the judgement that
/// refused it ([`carried_home`] or [`crate::car_retire::retire_writes`])
/// — or `None` when nothing is owed: the car is not a stopped retirement,
/// it is held already, a person has stopped or reserved it (their brake,
/// their call — [`crate::car::OPERATOR_STOP`], [`crate::car::RELEASER`]),
/// it is aboard a train, which is the train's, or this retirement was
/// held again once already ([`HELD_AGAIN`]).
///
/// WHY (landed review 2e45592d F1). Unheld, unfolded and open, a car whose
/// commits are already on main boards the next train on an empty diff.
/// Held, it waits for a person or for a later pass that can judge the
/// carriage again, which lifts this hold as it lifts any other. Judged on
/// the release door's own keys as read
/// ([`crate::car_release::release_write_expectation`]) and on the
/// [`UNFOLDED`] record as read, so a hold, a release, a fold or another
/// retirement landing since the read refuses the write whole.
///
/// ONCE (review 0700203c B1, 2026-12-04). The release door writes `{hold:
/// null, operator_stop: null, release: {...}}` and keeps no releaser, so
/// a car held again because its carrier was unlanded — its commits NOT on
/// main, to board on their own — and then released by a person was held
/// again by every arrival before a departure, with no door to end it.
/// The write marks the record [`HELD_AGAIN`], and a marked record is never
/// held again: whoever lifts this hold, the lift is final. A PERSON'S
/// BRAKE STAYS A PERSON'S, and so does a person's release.
pub fn stopped_retirement_hold(car: &Value, why: &str) -> Option<FoldWrites> {
    let from = stopped_retirement(car)?;
    if crate::stranded::marked(car.get("metadata").unwrap_or(&Value::Null), "train").is_some() {
        return None;
    }
    let (review_step, md) = review_step_id(car).ok()?;
    let unfolded = md.get(UNFOLDED)?;
    if crate::stranded::marked(md, "hold").is_some()
        || [crate::car::OPERATOR_STOP, crate::car::RELEASER]
            .into_iter()
            .any(|key| md.get(key).is_some())
        || unfolded.get(HELD_AGAIN).is_some()
    {
        return None;
    }
    let target = target(car);
    let reason = format!(
        "a retirement through `{slug}` stopped part-way: it ended this car's fold into car {f8} \
         and lifted its hold, and its marker never landed. It cannot be finished now: {why}. \
         Held again, once, so it does not board on its own (landed review 2e45592d F1); a \
         later arrival finishes it once the carriage judges, or by hand once measured: `boss \
         car retire {target} --carried-by <the carrier's branch>`. If its commits are NOT on \
         main, `boss release {target}` lets it board on its own; no arrival holds it again.",
        slug = crate::car_retire::LANDED_TWIN_SLUG,
        f8 = &from[..8.min(from.len())],
        why = why.trim().trim_end_matches('.'),
    );
    let mut marked = unfolded.as_object()?.clone();
    marked.insert(HELD_AGAIN.into(), Value::Bool(true));
    let mut body = hold_body(md, &reason);
    body[UNFOLDED] = Value::Object(marked);
    let mut expect = crate::car_release::release_write_expectation(car);
    expect.insert(UNFOLDED.into(), unfolded.clone());
    Some(FoldWrites {
        review_step,
        body,
        expect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: &str = "ade746a1-772c-4699-a52e-e6a8152c0c08";
    const CARRIER: &str = "a4d3f84e-0000-4000-8000-000000000000";

    fn parked(id: &str, branch: &str, review_md: Value) -> Value {
        json!({"id": id, "kind": "ship-a-change", "status": "open",
               "metadata": {"branch": branch},
               "steps": [{"id": format!("{id}-review"), "spec_slug": "review",
                          "title": REVIEW, "status": "ready", "metadata": review_md}]})
    }

    fn car() -> Value {
        parked(CAR, "fix/the-gate-builds-the-web-app-once", json!({}))
    }

    fn bare_carrier() -> Value {
        parked(CARRIER, "fix/bun-cache-on-the-seed-volume", json!({}))
    }

    /// The carrier as the dock holds it: green, landing [`H1`].
    fn carrier() -> Value {
        landing_at(bare_carrier(), H1)
    }

    fn folded_on(mut c: Value, into: Value) -> Value {
        c["steps"][0]["metadata"][FOLDED_INTO] = into;
        c
    }

    fn folded() -> Value {
        folded_on(car(), json!(CARRIER))
    }

    /// `c` with `w` merged onto its review step, as the door would.
    fn merged(mut c: Value, w: &FoldWrites) -> Value {
        for (k, v) in w.body.as_object().unwrap() {
            if v.is_null() {
                c["steps"][0]["metadata"].as_object_mut().unwrap().remove(k);
            } else {
                c["steps"][0]["metadata"][k] = v.clone();
            }
        }
        c
    }

    /// The carrier once the fold's first write (its claim on `car`) landed.
    fn claimed(car: &Value, carrier: Value) -> Value {
        claimed_as(car, carrier, "t1")
    }

    fn claimed_as(car: &Value, carrier: Value, token: &str) -> Value {
        let w = claim_writes(car, &carrier, token, &proof_at(H1)).unwrap();
        merged(carrier, &w)
    }

    /// THE 10-16 SHAPE: an unheld car folded into a live carrier is held
    /// and marked in ONE write on its review step, and the hold names the
    /// carrier. The write is judged on the unheld, unfolded row it read.
    #[test]
    fn a_fold_holds_the_car_and_names_its_carrier_with_the_proof() {
        let w = fold_writes(&car(), &claimed(&car(), carrier()), &proof_at(H1), "t1").unwrap();
        assert_eq!(w.body[FOLD_CLAIM], "t1", "the mark records its claim");
        assert_eq!(w.review_step, format!("{CAR}-review"));
        let reason = w.body["hold"]
            .as_str()
            .expect("an unheld car is held by its fold, in the same write");
        assert!(reason.contains("a4d3f84e"), "{reason}");
        assert!(
            reason.contains("fix/bun-cache-on-the-seed-volume"),
            "{reason}"
        );
        assert_eq!(w.body[FOLDED_INTO], CARRIER);
        assert_eq!(w.body[FOLD_EVIDENCE], "1 commit(s) carried by car a4d3f84e");
        for key in [
            "hold",
            crate::car::HOLD_SHA,
            crate::car::RELEASER,
            FOLDED_INTO,
            CARRIES,
            FOLD_CLAIM,
        ] {
            assert_eq!(w.expect.get(key), Some(&Value::Null), "{key}: {w:?}");
        }
    }

    /// REVIEW e01261bd P2: a claim no fold rests on is STRANDED; the live
    /// fold's own token never is. Retiring a stranded token is judged on
    /// the car's fold, and a retired token can neither be claimed nor
    /// marked again.
    #[test]
    fn a_stranded_claim_is_retired_on_the_car_and_the_live_one_is_kept() {
        let both = claimed_as(&car(), claimed_as(&car(), carrier(), "t0"), "t2");
        // Unfolded: every token is stranded.
        assert_eq!(stranded_claims(&car(), &both), vec!["t0", "t2"]);
        // Folded into this carrier on t2: only t0 is.
        let mut live = folded();
        live["steps"][0]["metadata"][FOLD_CLAIM] = json!("t2");
        assert_eq!(stranded_claims(&live, &both), vec!["t0"]);
        let why = retire_claim(&live, CARRIER, "t2", "emp-david", "t", "w").unwrap_err();
        assert!(why.contains("is live, not stranded"), "{why}");
        assert!(retire_claim(&live, CARRIER, "t0", "emp-david", "t", " ").is_err());

        let w = retire_claim(&live, CARRIER, "t0", "emp-david", "t", " stopped ")
            .unwrap()
            .unwrap();
        assert_eq!(w.review_step, format!("{CAR}-review"));
        assert_eq!(
            w.body[FOLD_CLAIMS_RETIRED]["t0"],
            json!({"carrier": CARRIER, "by": "emp-david", "at": "t", "why": "stopped"})
        );
        assert_eq!(w.expect[FOLDED_INTO], json!(CARRIER));
        assert_eq!(w.expect[FOLD_CLAIM], json!("t2"));
        assert_eq!(w.expect[FOLD_CLAIMS_RETIRED], Value::Null);

        // Retired: no second retirement, no claim, no mark on it.
        let retired = merged(
            car(),
            &retire_claim(&car(), CARRIER, "t0", "x", "t", "w")
                .unwrap()
                .unwrap(),
        );
        assert!(claim_retired(&retired, "t0"));
        assert!(
            retire_claim(&retired, CARRIER, "t0", "x", "t", "w")
                .unwrap()
                .is_none()
        );
        assert!(
            claim_writes(&retired, &carrier(), "t0", &proof_at(H1))
                .unwrap_err()
                .contains("withdrawn as stranded")
        );
        assert!(
            fold_writes(
                &retired,
                &claimed_as(&car(), carrier(), "t0"),
                &proof_at(H1),
                "t0"
            )
            .unwrap_err()
            .contains("withdrawn as stranded")
        );
        // A car whose review step is terminal can take no mark: no retirement needed.
        let mut gone = car();
        gone["steps"][0]["status"] = json!("completed");
        assert!(
            retire_claim(&gone, CARRIER, "t0", "x", "t", "w")
                .unwrap()
                .is_none()
        );
        // The mark judges the retired tokens as read.
        let w = fold_writes(
            &car(),
            &claimed(&car(), carrier()),
            &FoldProof {
                evidence: "p".into(),
                ..proof_at(H1)
            },
            "t1",
        )
        .unwrap();
        assert_eq!(w.expect[FOLD_CLAIMS_RETIRED], Value::Null);
    }

    /// REVIEW f23cfd03 P2: two folds of ONE car into ONE carrier each lay
    /// a token in the same entry, a mark rests only on its own, and a
    /// withdrawal removes only its own — so the fold whose mark lost
    /// cannot take away the claim the landed fold rests on.
    #[test]
    fn a_claim_belongs_to_the_fold_that_laid_it() {
        let both = claimed_as(&car(), claimed_as(&car(), carrier(), "t1"), "t2");
        assert_eq!(claim_tokens(&both, CAR), vec!["t1", "t2"]);
        assert_eq!(carries(&both), vec![CAR.to_string()]);
        // Laying the same token again keeps one copy.
        assert_eq!(
            claim_tokens(&claimed_as(&car(), both.clone(), "t2"), CAR),
            vec!["t1", "t2"]
        );
        // t2's fold marks; t1's mark lost and it withdraws its own token.
        fold_writes(
            &car(),
            &both,
            &FoldProof {
                evidence: "proof".into(),
                ..proof_at(H1)
            },
            "t2",
        )
        .expect("t2's claim stands");
        let off = withdraw_claim(&both, CAR, "t1").unwrap().unwrap();
        let after = merged(both.clone(), &off);
        assert_eq!(claim_tokens(&after, CAR), vec!["t2"]);
        assert_eq!(carries(&after), vec![CAR.to_string()]);
        assert_eq!(
            after["steps"][0]["metadata"][CARRIES][CAR]["branch"],
            "fix/the-gate-builds-the-web-app-once"
        );
        // A mark never rests on another fold's token, nor on a blank one.
        assert!(
            fold_writes(
                &car(),
                &after,
                &FoldProof {
                    evidence: "proof".into(),
                    ..proof_at(H1)
                },
                "t1"
            )
            .is_err()
        );
        assert!(
            fold_writes(
                &car(),
                &after,
                &FoldProof {
                    evidence: "proof".into(),
                    ..proof_at(H1)
                },
                " "
            )
            .is_err()
        );
        assert!(claim_writes(&car(), &carrier(), "", &proof_at(H1)).is_err());
        // A token that is not there withdraws nothing; the last deletes the key.
        assert!(withdraw_claim(&after, CAR, "t1").unwrap().is_none());
        let last = withdraw_claim(&after, CAR, "t2").unwrap().unwrap();
        assert_eq!(last.body[CARRIES], Value::Null);
    }

    /// REVIEW c975bf9e P2: the fold's first write claims the car on the
    /// carrier, judged on the carrier being unfolded; the mark is refused
    /// until that claim is in the record, and a car something is claimed
    /// on is a carrier and is not folded. Together they keep "folded" and
    /// "carrying" apart on every row, which is what rules out a cycle.
    #[test]
    fn a_fold_claims_its_carrier_first_and_a_carrier_is_never_folded() {
        let claim = claim_writes(&car(), &carrier(), "t1", &proof_at(H1)).unwrap();
        assert_eq!(claim.review_step, format!("{CARRIER}-review"));
        assert_eq!(
            claim.body[CARRIES][CAR],
            json!({"branch": "fix/the-gate-builds-the-web-app-once", "claims": ["t1"],
                   "head": H1})
        );
        assert_eq!(claim.expect[FOLDED_INTO], Value::Null);
        assert_eq!(claim.expect[CARRIES], Value::Null);

        // No mark before its claim.
        let why = fold_writes(
            &car(),
            &carrier(),
            &FoldProof {
                evidence: "proof".into(),
                ..proof_at(H1)
            },
            "t1",
        )
        .unwrap_err();
        assert!(
            why.contains("does not hold this fold's claim on car ade746a1"),
            "{why}"
        );

        // A second car's claim keeps the first, and is judged on it.
        let other = parked(
            "0ddba11e-0000-4000-8000-000000000000",
            "fix/other",
            json!({}),
        );
        let with_one = claimed(&car(), carrier());
        let second = claim_writes(&other, &with_one, "t9", &proof_at(H1)).unwrap();
        assert_eq!(
            second.expect[CARRIES],
            with_one["steps"][0]["metadata"][CARRIES]
        );
        assert_eq!(
            carries(&merged(with_one.clone(), &second)),
            vec![
                "0ddba11e-0000-4000-8000-000000000000".to_string(),
                CAR.into()
            ]
        );

        // The opposite fold: B, carrying A, cannot be folded into A.
        let why = claim_writes(&with_one, &car(), "t2", &proof_at(H1)).unwrap_err();
        assert!(why.contains("carries car(s) ade746a1"), "{why}");
        let mut claims_b = car();
        claims_b["steps"][0]["metadata"][CARRIES] =
            json!({ CARRIER: {"branch": "fix/b", "claims": ["t2"]} });
        let why = fold_writes(
            &with_one,
            &claims_b,
            &FoldProof {
                evidence: "p".into(),
                ..proof_at(H1)
            },
            "t2",
        )
        .unwrap_err();
        assert!(why.contains("carries car(s) ade746a1"), "{why}");

        // Withdrawn: the last claim deletes the key; a missing one is None.
        let off = withdraw_claim(&with_one, CAR, "t1").unwrap().unwrap();
        assert_eq!(off.body[CARRIES], Value::Null);
        assert_eq!(
            off.expect[CARRIES],
            with_one["steps"][0]["metadata"][CARRIES]
        );
        assert!(carries(&merged(with_one.clone(), &off)).is_empty());
        assert!(withdraw_claim(&carrier(), CAR, "t1").unwrap().is_none());
    }

    /// A car held already keeps its own hold and reason: the fold adds
    /// the marker, and an undo leaves it held for what held it before.
    /// The write is judged on that hold, so a release that lifts it
    /// after the read refuses the fold rather than leaving it unheld
    /// (review e1dfd7f8 P1).
    #[test]
    fn a_held_car_keeps_its_own_hold_and_the_fold_is_judged_on_it() {
        let c = parked(
            CAR,
            "fix/x",
            json!({"hold": "awaiting review", "hold_sha": "abc"}),
        );
        let w = fold_writes(
            &c,
            &claimed(&c, carrier()),
            &FoldProof {
                evidence: "proof".into(),
                ..proof_at(H1)
            },
            "t1",
        )
        .unwrap();
        assert!(w.body.get("hold").is_none(), "{w:?}");
        assert!(w.body.get(crate::car::HOLD_SHA).is_none(), "{w:?}");
        assert_eq!(w.expect["hold"], "awaiting review");
        assert_eq!(w.expect[crate::car::HOLD_SHA], "abc");
        assert_eq!(w.expect[FOLDED_INTO], Value::Null);
    }

    #[test]
    fn a_fold_is_refused_on_every_shape_that_cannot_land_as_one_car() {
        let refused = |car: &Value, carrier: &Value, evidence: &str, says: &str| {
            let proof = FoldProof {
                evidence: evidence.into(),
                ..proof_at(H1)
            };
            let why = fold_writes(car, carrier, &proof, "t1").unwrap_err();
            assert!(why.contains(says), "{says:?} not in {why}");
        };
        refused(&car(), &car(), "p", "into itself");
        refused(&car(), &carrier(), "  ", "no evidence is not a pass");
        refused(&folded(), &carrier(), "p", "already folded");
        let mut aboard = car();
        aboard["metadata"]["train"] = json!("7a1b2c3d-0000-4000-8000-000000000000");
        refused(&aboard, &carrier(), "p", "aboard train 7a1b2c3d");
        let mut carrier_aboard = carrier();
        carrier_aboard["metadata"]["train"] = json!("7a1b2c3d-0000-4000-8000-000000000000");
        refused(&car(), &carrier_aboard, "p", "lands the head it boarded");
        let mut landed = carrier();
        landed["status"] = json!("closed");
        refused(&car(), &landed, "p", "boss car retire");
        let chained = folded_on(carrier(), json!("0ddba11e-0000-4000-8000-000000000000"));
        refused(&car(), &chained, "p", "itself folded into car 0ddba11e");
        let mut gone_past = car();
        gone_past["steps"][0]["status"] = json!("completed");
        refused(&gone_past, &carrier(), "p", "review");
    }

    /// Q1: a folded car refuses every release, naming its carrier and the
    /// recorded road back; an unfolded one is not refused here.
    #[test]
    fn a_folded_car_refuses_its_release_and_names_the_road_back() {
        assert!(refuse_release(&car()).is_ok());
        let why = refuse_release(&folded()).unwrap_err();
        assert!(why.contains("folded into car a4d3f84e"), "{why}");
        assert!(why.contains("a person's included"), "{why}");
        assert!(
            why.contains("boss car fold fix/the-gate-builds-the-web-app-once --undo"),
            "{why}"
        );
        // The marker shape every reader shares: a released marker is none.
        for none in [json!(null), json!(false), json!("  ")] {
            let c = folded_on(car(), none.clone());
            assert!(refuse_release(&c).is_ok(), "{none}");
        }
        // The marker is the REVIEW STEP's, beside the hold it keeps on: a
        // job-metadata key of that name is not a fold.
        let mut on_the_job = car();
        on_the_job["metadata"][FOLDED_INTO] = json!(CARRIER);
        assert!(refuse_release(&on_the_job).is_ok());
    }

    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    const SRC: &str = "5555555555555555555555555555555555555555";

    fn landing_at(mut c: Value, head: &str) -> Value {
        c["metadata"]["regate_receipt"] = json!({ "head": head });
        c
    }

    fn proof_at(carrier_head: &str) -> FoldProof {
        FoldProof {
            evidence: "1 commit(s) carried by car a4d3f84e".into(),
            source_head: SRC.into(),
            carrier_head: carrier_head.into(),
        }
    }

    /// REVIEW 8d84d014 F1: the proof is bound to the FULL heads it was
    /// read at — the folded car's head and the carrier head that holds its
    /// commits, which must be the head the carrier LANDS (its receipt's).
    /// A carrier re-railed to another head after the proof refuses both
    /// writes; an abbreviated head is no binding at all.
    #[test]
    fn a_fold_is_bound_to_the_full_heads_it_proved() {
        let carrier = landing_at(carrier(), H1);
        let claim = claim_writes(&car(), &carrier, "t1", &proof_at(H1)).unwrap();
        assert_eq!(claim.body[CARRIES][CAR]["head"], H1, "{claim:?}");
        let claimed = merged(carrier.clone(), &claim);
        let mark = fold_writes(&car(), &claimed, &proof_at(H1), "t1").unwrap();
        assert_eq!(mark.body[FOLD_HEADS], json!({"source": SRC, "carrier": H1}));
        assert_eq!(mark.expect[FOLD_HEADS], Value::Null);

        // Re-railed to H2 after the proof read H1: neither write lands.
        let moved = landing_at(claimed.clone(), H2);
        let why = fold_writes(&car(), &moved, &proof_at(H1), "t1").unwrap_err();
        assert!(why.contains(H2) && why.contains(H1), "{why}");
        let why =
            claim_writes(&car(), &landing_at(bare_carrier(), H2), "t1", &proof_at(H1)).unwrap_err();
        assert!(why.contains("lands"), "{why}");
        // A carrier with no green receipt lands no head that was proved.
        assert!(claim_writes(&car(), &bare_carrier(), "t1", &proof_at(H1)).is_err());
        // The claim on the carrier was laid at another head than the proof.
        let other = merged(
            carrier.clone(),
            &claim_writes(&car(), &carrier, "t1", &proof_at(H1)).unwrap(),
        );
        let mut other = other;
        other["steps"][0]["metadata"][CARRIES][CAR]["head"] = json!(H2);
        assert!(fold_writes(&car(), &other, &proof_at(H1), "t1").is_err());
        // Abbreviated heads bind nothing.
        let short_proof = FoldProof {
            carrier_head: H1[..12].into(),
            ..proof_at(H1)
        };
        assert!(claim_writes(&car(), &carrier, "t1", &short_proof).is_err());
        let short_src = FoldProof {
            source_head: "5555555".into(),
            ..proof_at(H1)
        };
        assert!(fold_writes(&car(), &claimed, &short_src, "t1").is_err());
    }

    /// REVIEW 8d84d014 F1, the replacement head: a carrier whose head was
    /// refreshed past the head its folds were proved on does not land
    /// that head — the boarding reader is told why, and a claim that
    /// names no head (laid before heads were bound) fails closed.
    #[test]
    fn a_carrier_lands_only_the_head_its_folds_were_proved_on() {
        let carrier = landing_at(carrier(), H1);
        assert_eq!(unproven_carriage(&carrier), None, "nothing carried");
        let claimed = merged(
            carrier.clone(),
            &claim_writes(&car(), &carrier, "t1", &proof_at(H1)).unwrap(),
        );
        assert_eq!(unproven_carriage(&claimed), None);
        let refreshed = landing_at(claimed.clone(), H2);
        let why = unproven_carriage(&refreshed).expect("H2 was never proved");
        assert!(why.contains("ade746a1") && why.contains(H2), "{why}");
        let mut headless = claimed;
        headless["steps"][0]["metadata"][CARRIES][CAR]
            .as_object_mut()
            .unwrap()
            .remove("head");
        assert!(unproven_carriage(&headless).is_some());
    }

    /// REVIEW ecb0a95f B1: a door that REPLACES a carrier's green head
    /// with one no fold was proved on (the auto-park refresh, `boss rerail
    /// --finish`) holds the carrier ON ITS REVIEW STEP with the reason, so
    /// the dock row, the yard's held lane and orient say why it does not
    /// board — where the conductor used to skip it with no record. The
    /// hold is judged on the hold and the claims as read; a carrier held
    /// already keeps its own hold, and its release is refused by name
    /// (the test below). The reason names both roads back (N1).
    #[test]
    fn a_refresh_past_the_proved_head_holds_the_carrier_with_the_reason() {
        let proved = claimed(&car(), carrier());
        assert_eq!(carriage_hold(&proved, H1), None, "the proved head lands");
        assert_eq!(carriage_hold(&carrier(), H2), None, "nothing is carried");
        let w = carriage_hold(&proved, H2).expect("H2 was never proved");
        assert_eq!(w.review_step, format!("{CARRIER}-review"));
        assert_eq!(w.expect["hold"], Value::Null);
        assert_eq!(w.expect[crate::car::HOLD_SHA], Value::Null);
        assert_eq!(w.expect[CARRIES], proved["steps"][0]["metadata"][CARRIES]);
        let held = merged(proved.clone(), &w);
        let why = crate::stranded::marked(&held["steps"][0]["metadata"], "hold")
            .expect("the refreshed carrier carries a visible reason");
        assert!(why.contains("ade746a1") && why.contains(H2), "{why}");
        assert!(why.contains("--undo --why"), "{why}");
        assert!(
            why.contains(&format!("--undo --stranded {}", &CARRIER[..8])),
            "a stranded claim names its own road (N1): {why}"
        );
        // Held already: that hold stands, and nothing is written over it.
        let mut held_before = proved.clone();
        held_before["steps"][0]["metadata"]["hold"] = json!("waits for its review");
        assert_eq!(carriage_hold(&held_before, H2), None);
        // A finished review step takes no write.
        let mut boarded = proved;
        boarded["steps"][0]["status"] = json!("completed");
        assert_eq!(carriage_hold(&boarded, H2), None);
    }

    /// REVIEW ecb0a95f B1, the other half: a carrier whose carriage is
    /// unproven at the head it lands is released by no one, and the
    /// refusal says why — so a hold placed for another reason (a gate's
    /// `--hold`, a review hold) never lifts into a silent skip.
    #[test]
    fn an_unproven_carrier_refuses_its_release_and_says_why() {
        let proved = claimed(&car(), carrier());
        assert_eq!(refuse_release(&proved), Ok(()));
        let why = refuse_release(&landing_at(proved, H2)).unwrap_err();
        assert!(why.contains("ade746a1") && why.contains(H2), "{why}");
        assert!(why.contains("Nothing was written"), "{why}");
    }

    /// REVIEW 8d84d014 F2: a retirement ends ONLY the fold it read. Its
    /// unfold is judged on the fold's marker, claim, proof and heads as
    /// read, so a newer fold committed after that read refuses the write
    /// rather than being erased with the old fold's evidence.
    #[test]
    fn a_retirement_ends_only_the_fold_it_read() {
        assert!(retire_unfold(&car(), "landed-twin").is_none());
        let mut c = folded();
        c["steps"][0]["metadata"][FOLD_EVIDENCE] = json!("proof");
        c["steps"][0]["metadata"][FOLD_CLAIM] = json!("t1");
        c["steps"][0]["metadata"][FOLD_HEADS] = json!({"source": SRC, "carrier": H1});
        let w = retire_unfold(&c, "landed-twin").unwrap();
        assert_eq!(w.review_step, format!("{CAR}-review"));
        for key in [FOLDED_INTO, FOLD_EVIDENCE, FOLD_CLAIM, FOLD_HEADS] {
            assert!(w.body.get(key).is_some_and(Value::is_null), "{key}: {w:?}");
            assert_eq!(
                w.expect.get(key),
                c["steps"][0]["metadata"].get(key),
                "{key}"
            );
        }
        assert_eq!(w.body[UNFOLDED]["from"], CARRIER);
        assert_eq!(w.body[UNFOLDED]["claim"], "t1");
        assert_eq!(w.body[UNFOLDED]["heads"]["carrier"], H1);
        assert!(w.body.get("hold").is_none(), "{w:?}");
    }

    #[test]
    fn an_undo_records_what_it_undid_and_leaves_the_hold() {
        let mut c = folded();
        c["steps"][0]["metadata"][FOLD_EVIDENCE] = json!("proof");
        let body = unfold_body(
            &c,
            "emp-david",
            "2026-11-13T19:00:00Z",
            " no longer paired ",
        )
        .unwrap();
        assert!(body[FOLDED_INTO].is_null() && body.get(FOLDED_INTO).is_some());
        assert!(body[FOLD_EVIDENCE].is_null());
        assert_eq!(body[UNFOLDED]["from"], CARRIER);
        assert_eq!(body[UNFOLDED]["evidence"], "proof");
        assert_eq!(body[UNFOLDED]["by"], "emp-david");
        assert_eq!(body[UNFOLDED]["why"], "no longer paired");
        assert!(
            body.get("hold").is_none(),
            "the undo writes no hold: {body}"
        );
        assert!(unfold_body(&c, "emp-david", "t", " ").is_err());
        assert!(unfold_body(&car(), "emp-david", "t", "why").is_err());
    }

    const TRAIN: &str = "7a1e0000-0000-4000-8000-000000000000";

    /// A car folded into CARRIER the way `boss car fold` leaves it: held,
    /// marked, with the proof bound to the carrier head [`H1`].
    fn proved_fold() -> Value {
        let mut c = folded();
        let md = &mut c["steps"][0]["metadata"];
        md["hold"] = json!("folded into car a4d3f84e");
        md[FOLD_EVIDENCE] = json!("1 commit(s) carried by car a4d3f84e");
        md[FOLD_CLAIM] = json!("t1");
        md[FOLD_HEADS] = json!({"source": SRC, "carrier": H1});
        c
    }

    /// The carrier once its train merged it at `head`, as the conductor
    /// leaves it: `merged`, the train it rode and the head it boarded.
    fn landed(head: &str) -> Value {
        let mut c = carrier();
        c["metadata"]["merged"] = json!("true");
        c["metadata"]["train"] = json!(TRAIN);
        c["metadata"]["boarded_head"] = json!(head);
        c
    }

    /// DESIGN 2f75d67d D2, car 2: the carrier's landing retires the car
    /// folded into it `landed-twin`. The carrier the retirement names is
    /// its branch, and the evidence carries the fold's own proof plus the
    /// head the carrier landed — the head that proof was bound to.
    #[test]
    fn a_folded_car_is_carried_home_when_its_carrier_lands_the_proved_head() {
        let r = carried_home(&proved_fold(), &landed(H1)).unwrap();
        let crate::car_retire::Retirement::CarriedBy { by, evidence } = r else {
            panic!("a landed carrier retires its folded car as carried: {r:?}");
        };
        assert_eq!(by, "fix/bun-cache-on-the-seed-volume");
        for needle in ["1 commit(s) carried by car a4d3f84e", H1, "7a1e0000"] {
            assert!(evidence.contains(needle), "{needle}: {evidence}");
        }
    }

    /// Everything short of "the carrier landed the head the fold proved"
    /// leaves the car folded and held, and says which fact is missing.
    #[test]
    fn a_folded_car_waits_while_its_carrier_has_not_landed_the_proved_head() {
        let unmerged = carried_home(&proved_fold(), &carrier()).unwrap_err();
        assert!(unmerged.contains("has not landed"), "{unmerged}");

        let elsewhere = carried_home(&proved_fold(), &landed(H2)).unwrap_err();
        assert!(
            elsewhere.contains(H2) && elsewhere.contains(H1),
            "{elsewhere}"
        );

        let mut unlanded = landed(H1);
        unlanded["metadata"]["unlanded"] = json!("true");
        let lost = carried_home(&proved_fold(), &unlanded).unwrap_err();
        assert!(lost.contains("unlanded"), "{lost}");

        let mut headless = proved_fold();
        headless["steps"][0]["metadata"][FOLD_HEADS] = Value::Null;
        let unbound = carried_home(&headless, &landed(H1)).unwrap_err();
        assert!(unbound.contains("no full head"), "{unbound}");

        let other = folded_on(car(), json!("b0b0b0b0-0000-4000-8000-000000000000"));
        let not_this = carried_home(&other, &landed(H1)).unwrap_err();
        assert!(not_this.contains("is not folded into"), "{not_this}");
        assert!(carried_home(&car(), &landed(H1)).is_err());
    }

    /// RESUMABLE: a retirement stopped after its unfold (the car no longer
    /// reads folded) is still carried home by the record that unfold left;
    /// a PERSON's undo is not a retirement, and is never finished as one.
    #[test]
    fn a_retirement_stopped_after_its_unfold_is_carried_home_again() {
        let c = proved_fold();
        let stopped = merged(
            c.clone(),
            &retire_unfold(&c, crate::car_retire::LANDED_TWIN_SLUG).unwrap(),
        );
        assert!(folded_into(&stopped).is_none());
        assert!(carried_home(&stopped, &landed(H1)).is_ok());

        let mut undone = c.clone();
        let body = unfold_body(&c, "emp-david", "t", "no longer paired").unwrap();
        for (k, v) in body.as_object().unwrap() {
            undone["steps"][0]["metadata"][k] = v.clone();
        }
        assert!(carried_home(&undone, &landed(H1)).is_err());
    }

    /// A folded car a person has stopped or reserved is a person's to
    /// retire: no rule lifts an operator stop or a reserved release.
    #[test]
    fn a_folded_car_a_person_stopped_or_reserved_is_left_for_a_person() {
        for (key, value) in [
            (crate::car::OPERATOR_STOP, json!({"by": "emp-david"})),
            (crate::car::RELEASER, json!("emp-david")),
        ] {
            let mut c = proved_fold();
            c["steps"][0]["metadata"][key] = value;
            let why = carried_home(&c, &landed(H1)).unwrap_err();
            assert!(why.contains(key), "{key}: {why}");
        }
    }

    /// `c` as a retirement through `landed-twin` leaves it when it stops
    /// after its unfold: unfolded, the record naming CARRIER — and, when
    /// `lifted`, after the hold lift too (landed review 2e45592d F1).
    fn stopped(lifted: bool) -> Value {
        let c = proved_fold();
        let mut s = merged(
            c.clone(),
            &retire_unfold(&c, crate::car_retire::LANDED_TWIN_SLUG).unwrap(),
        );
        if lifted {
            s["steps"][0]["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("hold");
        }
        s
    }

    /// LANDED REVIEW 2e45592d F1/F2: a retirement stopped part-way names
    /// the carrier it was retiring through, held or not — and only a
    /// retirement does: a live fold, a person's undo and a car never
    /// folded name none, and a closed car is no one's to finish.
    #[test]
    fn a_retirement_stopped_part_way_names_its_carrier() {
        assert_eq!(
            stopped_retirement(&stopped(false)).as_deref(),
            Some(CARRIER)
        );
        assert_eq!(stopped_retirement(&stopped(true)).as_deref(), Some(CARRIER));

        assert_eq!(stopped_retirement(&proved_fold()), None, "a live fold");
        assert_eq!(stopped_retirement(&car()), None, "never folded");
        let c = proved_fold();
        let mut undone = c.clone();
        let body = unfold_body(&c, "emp-david", "t", "no longer paired").unwrap();
        for (k, v) in body.as_object().unwrap() {
            undone["steps"][0]["metadata"][k] = v.clone();
        }
        assert_eq!(stopped_retirement(&undone), None, "a person's undo");
        let mut closed = stopped(true);
        closed["status"] = json!("closed");
        assert_eq!(stopped_retirement(&closed), None, "a closed car");
    }

    /// LANDED REVIEW 2e45592d F1: a retirement killed between its hold
    /// lift and its marker leaves an open car UNHELD at the dock. When it
    /// cannot be finished, the brake goes back on — judged on the step as
    /// read, so a hold, release or fold landing since refuses it — naming
    /// why and the road that finishes it by hand. A car still held, a car
    /// a person stopped or reserved, and a car aboard a train (the
    /// train's) are not written.
    #[test]
    fn a_stopped_retirement_left_unheld_is_held_again() {
        let s = stopped(true);
        let w = stopped_retirement_hold(&s, "carrier car a4d3f84e was unlanded").unwrap();
        assert_eq!(w.review_step, format!("{CAR}-review"));
        let reason = w.body["hold"].as_str().unwrap();
        for needle in [
            "a4d3f84e",
            "was unlanded",
            "boss car retire fix/the-gate-builds-the-web-app-once --carried-by",
        ] {
            assert!(reason.contains(needle), "{needle}: {reason}");
        }
        assert_eq!(w.expect["hold"], Value::Null, "{:?}", w.expect);
        assert_eq!(w.expect[FOLDED_INTO], Value::Null, "{:?}", w.expect);
        for key in [crate::car::RELEASER, crate::car::OPERATOR_STOP] {
            assert!(w.expect.contains_key(key), "{key}: {:?}", w.expect);
        }

        assert!(
            stopped_retirement_hold(&stopped(false), "x").is_none(),
            "held"
        );
        assert!(
            stopped_retirement_hold(&proved_fold(), "x").is_none(),
            "folded"
        );
        for (key, value) in [
            (crate::car::OPERATOR_STOP, json!(true)),
            (crate::car::RELEASER, json!("emp-david")),
        ] {
            let mut p = stopped(true);
            p["steps"][0]["metadata"][key] = value;
            assert!(stopped_retirement_hold(&p, "x").is_none(), "{key}");
        }
        let mut aboard = stopped(true);
        aboard["metadata"]["train"] = json!(TRAIN);
        assert!(stopped_retirement_hold(&aboard, "x").is_none(), "aboard");
    }

    /// REVIEW 0700203c B1: the brake goes back on ONCE per stopped
    /// retirement, so a person's release of it is final. The release
    /// door writes `{hold: null, operator_stop: null, release: {...}}`
    /// and keeps no releaser, so a car whose carrier was unlanded — its
    /// commits not on main, its road to board on its own — was held
    /// again by every arrival before a departure, over David's release,
    /// with no door to end it. The hold's reason names that road.
    #[test]
    fn a_persons_release_of_a_stopped_retirements_hold_is_final() {
        let s = stopped(true);
        let w = stopped_retirement_hold(&s, "carrier car a4d3f84e was unlanded").unwrap();
        let reason = w.body["hold"].as_str().unwrap();
        assert!(
            reason.contains("boss release fix/the-gate-builds-the-web-app-once"),
            "the board-alone road: {reason}"
        );
        assert_eq!(
            w.expect.get(UNFOLDED),
            Some(&s["steps"][0]["metadata"][UNFOLDED]),
            "the mark is judged on the unfold record as read"
        );
        let held = merged(s, &w);
        assert_eq!(stopped_retirement(&held).as_deref(), Some(CARRIER));
        assert!(stopped_retirement_hold(&held, "x").is_none(), "held");

        let released = merged(
            held,
            &FoldWrites {
                review_step: format!("{CAR}-review"),
                body: json!({"hold": null, (crate::car::OPERATOR_STOP): null,
                    (crate::car::RELEASE): {"by": "emp-david", "sha": H1}}),
                expect: serde_json::Map::new(),
            },
        );
        assert!(
            stopped_retirement_hold(&released, "carrier car a4d3f84e was unlanded").is_none(),
            "a person's release is held again"
        );
    }
}
