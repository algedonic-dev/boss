//! THE RELEASE RULE, IN ONE PLACE (backlog ed8e5c85, David 2026-10-09).
//!
//! WHY IT LIVES HERE. Until this module, the rule that frees a car held
//! for its adversarial review lived only in `boss-cli`
//! (`review_verdict.rs`). So the only way to release a car was a pasted
//! `boss release <branch> --review <run>`, one line per car. Measured
//! 2026-10-09T13:36Z: seven reviewed cars sat HELD, each waiting on a
//! line from a chat message. The yard had no way to act on them. A web
//! control could not call a CLI, and a second copy of the rule in the
//! page is the drift CLAUDE.md 9a forbids. The rule therefore moved into
//! core. `POST /api/jobs/{car}/release` (`http/release.rs`) is the one
//! door. `boss release --review` and the yard's Release control both
//! call it, and the yard's held-car rows show the same judgement
//! ([`decision`]) that the door would apply.
//!
//! WHAT THE RULE IS. It did not change in the move; design 7cedfa29 and
//! backlog b7b02024 explain it. A RELEASE IS A REVIEW VERDICT BOUND TO
//! THE HEAD IT JUDGED:
//!
//! - the named run is an agent-run, not the car's builder run, and not a
//!   run of the car's LATEST EDITOR in any spelling the agents registry
//!   ties to it ([`BuilderActor`], backlog 8e97a4ec; since backlog
//!   72756166 the latest editor of decision 197882a9, not the first
//!   builder), and (when it was dispatched) was opened on THIS car's
//!   `review` step;
//! - it records a review of this car, the verdict is RELEASE, and the
//!   head it read is the head the release is given at ([`vouches`]);
//! - the shell releasing is not the car's builder run
//!   ([`may_release_identity`]);
//! - only the named actor and its registered aliases release a car
//!   whose review step reserves it (design 6fa9c790 Q1)
//!   ([`may_release_by`]);
//! - the pinned executor requirement is met ([`read_executor_eligibility`]);
//! - the review step records no release by this same review at that
//!   head already: a hold placed after a release is not that review's to
//!   lift, while a fresh review is (review 4822764d B1 and re-review
//!   6c1788dc B2, the one rule added in the move, [`released_already`]).
//!   A hold written after a release records no head at all (backlog
//!   6c463c66, [`crate::car::hold_body`]), and a request naming none is
//!   then refused with the bare road ([`unbound`]).
//!
//! The release record is `{sha, review, verdict, by,
//! at, main_sha, reviewer_model, agent_shell, run?}` ([`release_record`],
//! [`reviewer_model`], which counts only the launcher's record of the
//! model it started, [`launch_record`]).
//! Legacy workflows write it on Review. The separately pinned Release
//! phase (efb0e44d D4) requires the completed review's dispatched run,
//! the current release holder, and both independence rules. Its hold
//! and reservation must have moved to Release before the writer acts.
//!
//! WHICH HEAD. The CLI reads the car's head from the forge and sends it
//! (`head`). The jobs API cannot read the forge, so a caller that sends
//! no head (the yard) is judged at the head the car's hold was placed
//! at, `hold_sha` ([`crate::car::HOLD_SHA`]). That loses nothing:
//! the conductor re-reads the LIVE forge head at boarding and holds again
//! any car whose release names another head (`mutating_verb::dock` in
//! boss-cli). A release at a stale head is therefore no release. The
//! same reasoning covers `main_sha`: it is a record only (design
//! 6af5acdf made the train gate the backstop). The yard records it as
//! null, and the CLI still sends the main it read.
//!
//! WHO. The release's `by` is the request's authenticated actor, which
//! for the yard is the passkey session. The handler stamps it and the
//! body cannot supply it. Presence: the stamp is the approval (design
//! 1ce67f7e), so there is no second prompt.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The agent-run packet key a review's verdict lives under.
pub const REVIEW_KEY: &str = "review";
pub(crate) const REVIEW_HISTORY_LIMIT: i64 = 200;

/// The verdict that releases a car.
pub const RELEASE: &str = "release";

/// Every verdict `boss review` records.
pub const VERDICTS: [&str; 2] = [RELEASE, "changes"];

/// The shell variable naming the run a shell is. It has one spelling,
/// which the CLI reads through `gate::AGENT_RUN_ENV`.
pub const AGENT_RUN_ENV: &str = "BOSS_AGENT_RUN";

/// The agent-run key `boss dispatch --report` writes the model its
/// transcript observed under (backlog 2f7b8c00).
pub const MODEL_OBSERVED_KEY: &str = "model_observed";

/// The first record a LAUNCHER writes on a run's Building step, naming
/// the model it handed the harness (backlog e6b05dd6, D2 of design
/// fb9ba887): `{model, harness, via, ...}`, written through the
/// first-record door before the run can act, so the run never writes
/// it. The one key both sides use: `boss dispatch --from-hook` and
/// `--launch` write it, [`reviewer_model`] reads it.
pub const LAUNCHED_MODEL_KEY: &str = "launch.model";

/// An agent-run's own work step, where its immutable receipts live.
pub const BUILDING_SLUG: &str = "building";

/// The release record's key for [`reviewer_model`].
pub const REVIEWER_MODEL_KEY: &str = "reviewer_model";

/// The first-record key an immutable verdict is written under.
pub const ORIGINAL_VERDICT_KEY: &str = "review.verdict";

/// The reviewer's own one-line answer to "may this car go without
/// David?". Reviewer briefs ask for a line that starts with it, and the
/// yard shows that line beside the Release control. It is shown and
/// never judged: the verdict is the record the door checks.
pub const SAFE_LINE_PREFIX: &str = "SAFE TO RELEASE WITHOUT DAVID";

fn str_at<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

/// The recorded actors who answer for this review, including its filer
/// when it was opened by hand or the run names no agent.
pub fn review_run_actors(run: &Value) -> Vec<&str> {
    let agent = str_at(run, "/metadata/agent");
    let filer = str_at(
        run,
        &format!("/metadata/{}", crate::opened_by::OPENED_BY_KEY),
    );
    let hand_filed = str_at(run, "/metadata/packet").is_empty();
    [
        Some(agent),
        (hand_filed || agent.is_empty()).then_some(filer),
    ]
    .into_iter()
    .flatten()
    .filter(|actor| !actor.is_empty())
    .collect()
}

fn short(id: &str) -> &str {
    &id[..id.floor_char_boundary(8)]
}

/// A packet's steps, as the jobs API serves them.
fn steps(row: &Value) -> Vec<&Value> {
    row.get("steps")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

/// The full 36-character id shape (8-4-4-4-12): the record carries the
/// id that was checked, never whatever was typed.
pub fn looks_like_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The run that built this car: its `agent_run`, or `None` for a car
/// gated by hand.
pub fn builder_run(car: &Value) -> Option<&str> {
    Some(str_at(car, "/metadata/agent_run")).filter(|s| !s.is_empty())
}

/// The ACTOR whose review of this car is no review (backlog 8e97a4ec):
/// its LATEST EDITOR, [`crate::eligibility::latest_editor_of`], the one
/// predicate the claim door and the station pull judge by. That is the
/// `metadata.agent` of the run its `agent_run` names (the run of its last
/// green, so after a repair the repairer), else its `built_by`, the login
/// its builder signed the car with. `builder` is that run's packet as
/// read, and counts only when it IS the run the car names; without it,
/// `built_by` alone. `None` for a car gated by hand with neither.
///
/// THE LATEST EDITOR, NOT THE FIRST (backlog 72756166, decision
/// 197882a9: "a change's reviewer may not be its most recent editor;
/// earlier editors may"). Until this car the run was read only when the
/// car recorded no `built_by`, so measured 2026-12-09 on car 465dff41 the
/// claim door admitted claude@, its builder, to review agent-claude-b's
/// repair, and `boss review` then refused claude@'s verdict as
/// `built_by`'s: a review run spent for a verdict it might not record.
///
/// Beside [`builder_run`] because the run is the narrower of the two:
/// measured 2026-11-13 (review 5775e4cd), a builder opened a second run
/// of its own, recorded RELEASE in it and released its own car, because
/// every check here compared runs. The claim door already refused the
/// builder ACTOR its review step (2b927025); a run that never passed
/// that door did not meet it.
pub fn builder_actor<'a>(car: &'a Value, builder: Option<&'a Value>) -> Option<&'a str> {
    use crate::eligibility::{RunFact, latest_editor_of};
    let run = match (builder_run(car), builder) {
        (Some(id), Some(packet)) if str_at(packet, "/id").eq_ignore_ascii_case(id) => {
            RunFact::Read(Some(str_at(packet, "/metadata/agent")))
        }
        _ => RunFact::NotRead,
    };
    latest_editor_of(car.get("metadata").unwrap_or(&Value::Null), run).map(|e| e.actor)
}

/// The car's builder as the agents registry spells it, read during this
/// operation ([`read_builder_actor`]): the actor [`builder_actor`]
/// names, and every spelling a registry row that names it (as its id or
/// one of its aliases) ties to it. Empty for a car with no builder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuilderActor {
    actor: Option<String>,
    spellings: Vec<String>,
    registered_ids: Vec<String>,
}

impl BuilderActor {
    /// PURE: `actor`, and every spelling of each row in `rows` (one
    /// agents-registry snapshot) whose id or alias is `actor`. A login
    /// two rows list ties BOTH rows to the builder: an ambiguous alias
    /// refuses more, never less. The tie is followed through every row a
    /// tied spelling names (backlog 72756166): the actor is now often a
    /// run's registered id, and a login its row shares with another row
    /// still ties that row, as it did when the actor was the login.
    pub fn of(actor: &str, rows: &[Value]) -> Self {
        let actor = actor.trim();
        let mut spellings = vec![actor.to_string()];
        let mut registered_ids = Vec::new();
        let mut tied = vec![false; rows.len()];
        // Each pass ties at least one more row or stops, so at most
        // `rows.len()` passes.
        loop {
            let mut grew = false;
            for (row, tied) in rows.iter().zip(tied.iter_mut()) {
                let aliases = row["aliases"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let names: Vec<&str> = std::iter::once(&row["id"])
                    .chain(aliases)
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let same = |n: &&str| spellings.iter().any(|s| s.eq_ignore_ascii_case(n));
                if *tied || !names.iter().any(same) {
                    continue;
                }
                *tied = true;
                grew = true;
                if let Some(id) = row["id"].as_str() {
                    registered_ids.push(id.to_string());
                }
                spellings.extend(names.into_iter().map(str::to_string));
            }
            if !grew {
                break;
            }
        }
        Self {
            actor: Some(actor.to_string()),
            spellings,
            registered_ids,
        }
    }

    /// PURE: the builder as the car alone records it, `built_by` in its
    /// own spelling, with no registry. Only [`vouches`] judges this way;
    /// every door reads the registry ([`read_builder_actor`]).
    pub fn recorded(car: &Value) -> Self {
        builder_actor(car, None)
            .map(|actor| Self::of(actor, &[]))
            .unwrap_or_default()
    }

    /// PURE: is `login` this builder, in any spelling the snapshot ties
    /// to it? The same spellings [`Self::independent`] refuses, asked of
    /// one login rather than a run: the reviewer nominator
    /// ([`crate::review_nominee`]) asks it of each registry row, so the
    /// nominee and the door cannot disagree on who built the car
    /// (backlog 95f660c1).
    pub fn ties(&self, login: &str) -> bool {
        let login = login.trim();
        !login.is_empty() && self.spellings.iter().any(|s| s.eq_ignore_ascii_case(login))
    }

    /// PURE: may `run`'s review count as independent of this builder?
    /// Refused when the actor the run reviews as is the builder in any
    /// spelling. That actor is the run's `metadata.agent`; a run no
    /// dispatch opened (it names no `packet`) also answers for its filer,
    /// `opened_by`, which admission stamps from the signer and no body
    /// can supply, because the hole this closes is the builder filing a
    /// run of its own by hand. A run that names neither cannot be told
    /// from the builder, and is refused.
    pub fn independent(&self, run: &Value) -> Result<(), String> {
        let Some(builder) = &self.actor else {
            return Ok(());
        };
        let run_id = short(str_at(run, "/id"));
        let names = review_run_actors(run);
        if names.is_empty() {
            return Err(format!(
                "run {run_id} names no agent and no filer, so its review cannot be told from \
                 the car's builder {builder}"
            ));
        }
        match names
            .into_iter()
            .find(|n| self.spellings.iter().any(|s| s.eq_ignore_ascii_case(n)))
        {
            Some(same) => Err(format!(
                "run {run_id} reviews as {same}, and the agents registry ties {same} to \
                 {builder}, this car's latest editor (the agent of the run of its last \
                 green, else its built_by) — a change's reviewer may not be its most \
                 recent editor (decision 197882a9): its review is no review, from any run \
                 of its own (backlog 8e97a4ec); an earlier editor or another actor reviews it"
            )),
            None => Ok(()),
        }
    }
}

/// Explanatory data only (design d0c1d10f, PARTIAL 6faa8274). Its actor
/// result comes from the SAME reader and predicate as the review door;
/// it neither supplies nor replaces a claim, exact-head verdict or native
/// executor judgement. No packet's arbitrary metadata is copied here.
/// Values are bounded before a caller prints or retains this view.
pub fn review_identity_diagnostic(
    car: &Value,
    reviewer: Option<&Value>,
    builder: Result<&BuilderActor, &str>,
) -> Value {
    fn text(value: &str) -> Value {
        if value.is_empty() {
            Value::Null
        } else if value.len() > 256 {
            json!("unavailable: exceeds diagnostic bound")
        } else {
            json!(value)
        }
    }
    let mut out = json!({
        "basis": "recorded identity evidence; explanatory only",
        "builder_asserted_actor": text(builder_actor(car, None).unwrap_or_default()),
        "builder_registered_ids": null,
        "builder_run": text(builder_run(car).unwrap_or_default()),
        "reviewer_run": reviewer.map(|r| text(str_at(r, "/id"))).unwrap_or(Value::Null),
        "reviewer_asserted_actor": reviewer.map(|r| text(str_at(r, "/metadata/agent"))).unwrap_or(Value::Null),
        "reviewer_recorded_filer": reviewer.map(|r| text(str_at(r, &format!("/metadata/{}", crate::opened_by::OPENED_BY_KEY)))).unwrap_or(Value::Null),
        "authenticated_principal": "unknown",
        "native_binding": "unavailable: not read by this diagnostic",
        "complete_review_eligibility": "not judged by this diagnostic",
        "actor_check": "unknown",
        "reason": null
    });
    match builder {
        Err(why) => out["reason"] = text(why),
        Ok(builder) => {
            out["builder_asserted_actor"] = text(builder.actor.as_deref().unwrap_or_default());
            out["builder_registered_ids"] = if builder.actor.is_none() {
                Value::Null
            } else if builder.registered_ids.len() > 8 {
                json!("unavailable: exceeds diagnostic bound")
            } else {
                Value::Array(builder.registered_ids.iter().map(|id| text(id)).collect())
            };
            match reviewer {
                None => out["actor_check"] = json!("not-judged: no reviewer run supplied"),
                Some(run) => match builder.independent(run) {
                    Ok(()) => out["actor_check"] = json!("passes-actor-check-only"),
                    Err(why) => {
                        out["actor_check"] = json!("refused");
                        out["reason"] = text(&why);
                    }
                },
            }
        }
    }
    out
}

/// The car's latest editor, read ([`BuilderActor`]): [`builder_actor`]
/// of the car and the run its `agent_run` names, read whenever it names
/// one (backlog 72756166: the run's agent is the latest editor, so a
/// `built_by` beside it no longer saves the read), then one
/// agents-registry snapshot. As the claim door reads it, a named run the
/// record does not serve, or one naming no agent, leaves `built_by` the
/// latest editor. FAILS CLOSED: a run read that errors, a car with no
/// `built_by` whose run is absent or names no agent, or a registry that
/// cannot be read, is an error, never an absent builder, because the
/// answer it would otherwise give is "independent" (rule 21.2 of the
/// builder rules).
pub async fn read_builder_actor(
    reader: &impl ExecutorRecordReader,
    car: &Value,
) -> Result<BuilderActor> {
    let recorded = builder_actor(car, None);
    let run = match builder_run(car) {
        Some(id) => {
            let run = reader.job_packet(id).await.with_context(|| {
                format!(
                    "reading run {}, the car's last green, to name its latest editor",
                    short(id)
                )
            })?;
            if run.is_none() && recorded.is_none() {
                bail!(
                    "the car records no built_by and its builder run {} is not in the system \
                     of record",
                    short(id)
                );
            }
            run
        }
        None => None,
    };
    let Some(actor) = builder_actor(car, run.as_ref()) else {
        if let Some(id) = builder_run(car) {
            bail!(
                "the car records no built_by and its builder run {} names no agent, so its \
                 builder cannot be told from a reviewer",
                short(id)
            );
        }
        return Ok(BuilderActor::default());
    };
    let rows = reader
        .release_actor_rows()
        .await
        .context("reading the agents registry to tell the car's builder from its reviewer")?;
    Ok(BuilderActor::of(actor, &rows))
}

/// One complete agents-registry snapshot, as `GET /api/agents` answers
/// it: `{data, total}`, refused when the rows do not add up to the
/// total. The one reading every HTTP reader of [`ExecutorRecordReader`]
/// uses, so the CLI and the conductor cannot judge two snapshots.
pub fn agents_snapshot(body: Option<Value>) -> Result<Vec<Value>> {
    let body = body.context("the agents registry returned no body")?;
    let rows = body
        .get("data")
        .and_then(Value::as_array)
        .context("the agents registry returned no rows")?;
    let total = body
        .get("total")
        .and_then(Value::as_u64)
        .context("the agents registry returned no total")?;
    anyhow::ensure!(
        total == rows.len() as u64,
        "the agents registry returned an incomplete snapshot"
    );
    Ok(rows.clone())
}

/// The car's review step: the step the hold and the release live on.
pub fn review_step(car: &Value) -> Option<&Value> {
    crate::car::find_step(car, crate::car::REVIEW_SLUG, crate::car::REVIEW)
}

/// The Release step declared at admission, regardless of the Review status.
/// A pending Release step's presence grants no write authority.
pub fn separate_release_step(car: &Value) -> Option<&Value> {
    steps(car)
        .into_iter()
        .find(|step| step["spec_slug"] == crate::eligibility::RELEASE_STEP)
}

fn release_authority_step(car: &Value) -> Option<&Value> {
    separate_release_step(car).or_else(|| review_step(car))
}

/// PURE: the car's own Release step, once its review is completed and the
/// hold and the release live there and nowhere else (backlog 74515a2c).
/// `None` for every car whose protocol declares no such step, which is
/// every car of a version published by 2026-12-16, and for one whose
/// review is still open: that car's hold remains on Review.
pub fn release_phase(car: &Value) -> Option<&Value> {
    let reviewed = car["kind"] == "ship-a-change"
        && review_step(car).is_some_and(|review| review["status"] == "completed");
    separate_release_step(car).filter(|_| reviewed)
}

/// PURE: the record of the car's release, on the one step that owns it.
pub fn recorded_release(car: &Value) -> Option<&Value> {
    release_authority_step(car)?
        .get("metadata")?
        .get(crate::car::RELEASE)
        .filter(|release| release.is_object())
}

/// PURE: every car declaring a separate Release must complete Review and
/// have a standing release at `head` (design e35dc601 Q3, backlog 74515a2c).
/// A car-level stop bars boarding even with a standing release (Q2).
/// Cars without a separate Release step keep the legacy boarding judgment.
///
/// NO REPLAY IS ACCEPTED IN ITS PLACE. Today's dock carries a release over
/// its own replay by rewriting the record on Review; the Release step's
/// record is written by the release door alone, so such a carry could be
/// acted on and never recorded.
pub fn boards_on_its_release(car: &Value, head: &str) -> Result<(), String> {
    if car["kind"] != "ship-a-change" || separate_release_step(car).is_none() {
        return Ok(());
    }
    if let Some(stopped) = crate::car::car_stop(&car["metadata"]) {
        return Err(stopped);
    }
    let step = release_phase(car).ok_or_else(|| {
        "its separate Release requires a completed Review before boarding (backlog 74515a2c)"
            .to_owned()
    })?;
    let released = str_at(step, "/metadata/release/sha");
    if !released_at_its_head(&step["metadata"]) {
        return Err(
            "its release step records no release that stands: it boards once that step is \
             released at this head (backlog 74515a2c)"
                .into(),
        );
    }
    let head_is_read = full_head(head);
    if !head_is_read || head != released {
        let released = short(released);
        return Err(if !head_is_read {
            format!(
                "released at {released}, head is unread: cannot verify its release against the current \
                 gated head (backlog 74515a2c)"
            )
        } else {
            format!(
                "released at {released}, head is {}: its release step was released at another head, \
                 and no door puts a released car back to review yet (backlog 74515a2c)",
                short(head),
            )
        });
    }
    Ok(())
}

/// PURE: does `car`'s own record still owe it a release, whatever its hold
/// marker says (backlog 9d7a6b57)? A cleared marker is no release: a bare
/// one or a metadata merge takes it off a car the dock will hold again. The
/// two rules are the dock's own. A car whose protocol declares a Release
/// step waits for that step's ([`boards_on_its_release`]). On any other, an
/// open review that was held at a head, or ever released, waits for a
/// release at the head the car's gate vouches for.
///
/// The gated head, not `hold_sha`: a release the dock's replay carried
/// moves to the new head and leaves `hold_sha` at the old one. A car with
/// neither record owes nothing here; whether its diff needs a hold is read
/// by the gate and the dock, which hold the diff.
pub(crate) fn owes_a_release(car: &Value) -> bool {
    if car["kind"] != crate::regions::CAR_KIND {
        return false;
    }
    let receipt = crate::car::select_receipt(car).unwrap_or_default();
    let head = str_at(&receipt, "/head");
    if separate_release_step(car).is_some() {
        return boards_on_its_release(car, head).is_err();
    }
    let open = review_step(car)
        .is_some_and(|review| !matches!(str_at(review, "/status"), "completed" | "skipped"));
    let release = recorded_release(car);
    let judged = hold_sha(car).is_some() || release.is_some();
    let stands = release.is_some_and(|release| {
        release["verdict"] == RELEASE
            && !str_at(release, "/review").is_empty()
            && full_head(head)
            && str_at(release, "/sha") == head
    });
    open && judged && !stands
}

/// The car's open review step when its hold is still marked.
pub fn held_review(car: &Value) -> Option<&Value> {
    let step = review_step(car)?;
    let open = matches!(str_at(step, "/status"), "ready" | "active");
    let held = crate::stranded::marked(step.get("metadata").unwrap_or(&Value::Null), "hold");
    (open && held.is_some()).then_some(step)
}

/// The head a car's review hold was placed at, when the hold recorded one.
pub fn hold_sha(car: &Value) -> Option<&str> {
    review_step(car)
        .map(|s| str_at(s, &format!("/metadata/{}", crate::car::HOLD_SHA)))
        .filter(|s| !s.is_empty())
}

/// The head a verdict on `car` is read at: the one its hold binds, else, for
/// a hold bound to none (an operator's own hold), the one its current green
/// vouches for ([`crate::car::select_receipt`]). Every door that asks
/// whether a review is decided reads this one (backlogs 6b7ce015,
/// d13c6642); the release door binds only [`hold_sha`].
pub fn standing_head(car: &Value) -> Option<String> {
    if let Some(held_at) = hold_sha(car) {
        return Some(held_at.to_string());
    }
    let receipt = crate::car::select_receipt(car)?;
    let head = receipt["head"].as_str().map(str::trim)?;
    (!head.is_empty()).then(|| head.to_string())
}

/// Compare the recorded heads for a CHANGES verdict. An absent or abbreviated
/// object ID leaves the repair obligation unjudged.
pub fn reviewed_head_matches(held: &str, reviewed: &str) -> Option<bool> {
    (full_head(held) && full_head(reviewed)).then_some(held == reviewed)
}

/// A whole object ID, SHA-1 or SHA-256, never an abbreviation.
fn full_head(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The run the car's review step was dispatched to. A held car's
/// reviewer is named there by `boss dispatch`.
pub fn dispatched_reviewer(car: &Value) -> Option<&str> {
    review_step(car)
        .map(|s| str_at(s, "/metadata/agent_run"))
        .filter(|s| !s.is_empty())
}

/// The dispatched run bound to the completed review for a separate release
/// step (design efb0e44d D4). Its verdict still has to vouch for the held head.
pub(crate) fn completed_review_run(car: &Value) -> Option<&str> {
    let review = review_step(car)?;
    if review["spec_slug"] != crate::car::REVIEW_SLUG || review["status"] != "completed" {
        return None;
    }
    dispatched_reviewer(car).filter(|run| looks_like_uuid(run))
}

/// The run whose recorded review the car's review step stands on: the
/// run it names now ([`dispatched_reviewer`]), else the run `boss step
/// release` freed it from (`released.from_run`, backlog 091ed832), which
/// a later release naming no run carries on
/// ([`crate::step_release::last_run`], backlog 6d28de49).
/// Measured 2026-11-19: on cars 5b6ed675 and 5a1cbc09 a finished
/// reviewer's claim was freed after its CHANGES verdict, the release
/// nulled `agent_run` as it must (the run's delivery follows that edge),
/// and the repair door, the partial-car repair and the decided-review
/// door all read the step as never reviewed. Whether that run's review
/// is OF THIS CAR is the readers' check (`review_of_this_car` in the
/// CLI), as for the step's own run. Kept beside, not inside,
/// `dispatched_reviewer`: the release-on-verdict rule and the release
/// door act only on the reviewer the step names now.
pub fn reviewer_of_record(car: &Value) -> Option<&str> {
    crate::step_release::last_run(review_step(car)?.get("metadata")?)
}

/// PURE: was `run` opened by a dispatch onto `car_id`'s review step?
pub fn opened_on_review(run: &Value, car_id: &str) -> bool {
    !car_id.is_empty()
        && str_at(run, "/metadata/packet") == car_id
        && str_at(run, "/metadata/step") == crate::car::REVIEW_SLUG
}

/// PURE: the review run a car is judged on when its step names one with no
/// verdict: the newest by `opened_at` of the runs opened on `car_id`'s
/// review step that CARRY a verdict (backlog 6ba6bb80). Measured
/// 2026-10-21: seven held cars had a newer review run that closed
/// `refused` with no verdict, and reading only the newest run let that
/// refusal mask the standing `changes` at the same head. The repair door
/// and the yard's owed state both read this one (backlog 44e257f0).
///
/// A run with no review key is skipped however new it is; `None` when no
/// run carries one. A run whose key is PRESENT counts whatever its shape,
/// so a malformed record is the one judged, and refused, rather than
/// skipped for an older verdict (review 3335b3aa B1: skipping it failed
/// open where main refused). Ordered by the run's `opened_at`, not the
/// record's own `at`: the step is claimed by one run at a time, so
/// overlapping runs are rare (review 3335b3aa N1).
pub fn newest_verdict_run<'a>(car_id: &str, runs: &'a [Value]) -> Option<&'a Value> {
    let at = |r: &Value| {
        r.get("opened_at")
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<chrono::DateTime<chrono::Utc>>().ok())
    };
    runs.iter()
        .filter(|r| {
            opened_on_review(r, car_id) && r.pointer(&format!("/metadata/{REVIEW_KEY}")).is_some()
        })
        .max_by_key(|r| at(r))
}

/// PURE: has `run` ended with no verdict recorded? Such a run answers
/// nothing, so an earlier verdict still stands behind it. A run still
/// open is a review at work, and is waited for.
pub fn ended_without_verdict(run: &Value) -> bool {
    matches!(str_at(run, "/status"), "closed" | "cancelled")
        && run.pointer(&format!("/metadata/{REVIEW_KEY}")).is_none()
}

/// PURE: the run whose verdict stands on `car_id`'s review, given its
/// reviewer of record and the car's review `history`: that run, unless it
/// ended without a verdict, and then the newest run that carries one, or
/// that run again when none does. The yard and the claim door's kept slot
/// both read it (backlog c39bfeae, review 7e559d27).
pub(crate) fn standing_run<'a>(
    car_id: &str,
    of_record: &'a Value,
    history: &'a [Value],
) -> &'a Value {
    if !ended_without_verdict(of_record) {
        return of_record;
    }
    newest_verdict_run(car_id, history).unwrap_or(of_record)
}

/// PURE: the sentence a held car's refusal adds when the run its review
/// step stands on ended without a verdict and `standing` is the run whose
/// verdict it hid.
pub fn hidden_verdict_note(ended: &Value, standing: &Value) -> String {
    let verdict = |key: &str| str_at(standing, &format!("/metadata/{REVIEW_KEY}/{key}"));
    format!(
        "Run {} ended without a verdict. The latest recorded verdict is run {}'s {:?} at {}.",
        short(str_at(ended, "/id")),
        short(str_at(standing, "/id")),
        verdict("verdict"),
        short(verdict("reviewed_sha")),
    )
}

/// PURE: does `verdict`, recorded by `run`, still stand on `car`'s review
/// step, so that no fresh review is owed there? One definition for every
/// reader that counts a held car as reviewed: the dispatch door, the
/// urgent-first door and the held-review age watch (backlog 1f3f000d).
///
/// A RELEASE stands only while the step still NAMES its run
/// ([`dispatched_reviewer`]), the run the release-on-verdict rule and the
/// yard's release control act on. Freed from it, neither sees a verdict:
/// on 2026-11-29 car b09cabc8's review step was released over run
/// 37ed65c7's RELEASE, the yard read "no reviewer has been dispatched to
/// its review step yet", and the dispatch door refused the re-review David
/// ordered as already decided. So a freed RELEASE is owed a fresh review.
/// CHANGES stands on the run of record ([`reviewer_of_record`]), freed or
/// not: what a freed CHANGES is owed is its repair (backlog 091ed832).
pub fn verdict_stands(car: &Value, run: &str, verdict: &str) -> bool {
    let reviewer = if verdict == RELEASE {
        dispatched_reviewer(car)
    } else {
        reviewer_of_record(car)
    };
    !run.is_empty() && reviewer == Some(run)
}

/// PURE: is a held car's review step reserved past any source review —
/// an operator STOP, or a release reserved to a named releaser
/// ([`crate::car::RELEASER`])? Either waits on a named actor, not on a
/// reviewer, so no reviewer is owed to it: the held-review age watch
/// does not count it and the review nominator neither nominates nor
/// alarms it (backlog bf4fb1bd: car 909a8593, reserved to
/// codex@algedonic.dev, drew five NO ELIGIBLE REVIEWER alarms).
pub fn review_reserved(review_md: &Value) -> bool {
    crate::car::has_operator_stop(review_md) || review_md.get(crate::car::RELEASER).is_some()
}

/// PURE: did `run` already give the release `car` records, with a hold
/// standing over it now? That release is SPENT: the hold came after it,
/// and the release door never grants the same review twice at one head
/// ([`released_already`]), so the review decides nothing any more
/// (backlog 8493ca22, bundle member e72a2609).
///
/// ONLY WHILE A HOLD STANDS. A release leaves `hold_sha` on the step and
/// clears `hold` (read on car 5309c91e, 2026-12-25). Counted as spent, a
/// car on its way to a train would be offered another review.
///
/// The id compares without case, as that door's does.
pub fn release_spent(car: &Value, run: &str) -> bool {
    held_review(car).is_some()
        && recorded_release(car).is_some_and(|release| {
            let gave = str_at(release, "/review");
            !gave.is_empty() && gave.eq_ignore_ascii_case(run)
        })
}

/// The release door spends the same review at either head named by the
/// release record. A head outside that record needs its own judgment.
pub fn release_record_spent_at(release: &Value, head: &str, review: &str) -> bool {
    let recorded_review = str_at(release, "/review");
    let read = str_at(release, "/reviewed_sha");
    // The door accepts UUIDs written with upper-case hex.
    !recorded_review.is_empty()
        && recorded_review.eq_ignore_ascii_case(review)
        && (str_at(release, "/sha") == head || (!read.is_empty() && read == head))
}

/// PURE: has `run`, the car's reviewer of record as read, decided `car`
/// at `head` — a RELEASE or CHANGES verdict ([`VERDICTS`]) on this car,
/// read at exactly that head, that still stands ([`verdict_stands`]) and
/// is not a RELEASE already spent ([`release_spent`])? A decided review is
/// owed its release or its repair, never another reviewer. One reading for
/// the held-review age watch, the review nominator and the detach door
/// (backlog bf4fb1bd); a verdict at an earlier head decides nothing here.
pub fn decided_at(car: &Value, run: &Value, head: &str) -> bool {
    let Some(review) = run.get("metadata").and_then(|m| m.get(REVIEW_KEY)) else {
        return false;
    };
    let verdict = str_at(review, "/verdict");
    let car_id = str_at(car, "/id");
    str_at(run, "/kind") == "agent-run"
        && VERDICTS.contains(&verdict)
        && verdict_stands(car, str_at(run, "/id"), verdict)
        && !(verdict == RELEASE && release_spent(car, str_at(run, "/id")))
        && !car_id.is_empty()
        && str_at(review, "/car") == car_id
        && !head.is_empty()
        && str_at(review, "/reviewed_sha") == head
}

/// PURE: may a release free this car's review step at all? Only while
/// the step is open, which means the car stands at the dock. This is the
/// CLI's `steps::holdable` rule, asked by the door.
///
/// WHERE `boss hold` WRITES ON A CAR WITH ITS OWN RELEASE STEP (settled
/// 2026-12-16, backlog 74515a2c): here too, on Review while it is open,
/// and nowhere after. The Release step is braked by its own hold until
/// its release and takes none after it ([`judge_ordinary_write`]), so a
/// hold asked for then is refused before it is written, and says so.
pub fn holdable(car: &Value) -> Result<&Value, String> {
    let id = short(str_at(car, "/id"));
    let review = review_step(car).ok_or_else(|| {
        format!(
            "car {id} ({}) has no review step — a hold brakes a car at the dock, and this \
             packet is not one",
            str_at(car, "/kind")
        )
    })?;
    match str_at(review, "/status") {
        "ready" | "active" => Ok(review),
        other => Err(format!(
            "car {id}'s review is {other} — a hold brakes a car standing at the dock (review \
             open){}",
            separate_release_step(car).map_or("", |step| release_step_brake(&step["metadata"]))
        )),
    }
}

/// What brakes a car's Release step now, for a hold asked for past its
/// review. It said "keeps its own hold" of a released and of a free step
/// too (review 2e203f89 F3).
fn release_step_brake(md: &Value) -> &'static str {
    if records_a_release(md) {
        ", and its release step records a release and takes no hold after it: \
         `boss hold <car> --car-stop --reason <why>` stops the car itself"
    } else if crate::stranded::marked(md, "hold").is_some() {
        ", and its release step keeps its own hold until its release"
    } else if crate::car::has_operator_stop(md) {
        ", and an operator's stop stands on its release step"
    } else {
        ", and nothing holds its release step: a hold there is laid with the head it binds \
         (hold_sha), not by this verb"
    }
}

/// PURE: does `run`'s recorded review vouch for `car` at `head`? `Ok`
/// only when every fact holds: the run is an agent-run that is not the
/// car's builder, it records a review OF THIS CAR, the verdict is
/// RELEASE, and it read exactly `head`. Each refusal names the fact.
///
/// The builder actor is judged here as the car alone records it
/// ([`BuilderActor::recorded`]); the doors ask [`vouches_with_executor`],
/// which judges the builder the registry spells.
pub fn vouches(run: &Value, car: &Value, head: &str) -> Result<(), String> {
    executor_review_eligibility(car)?;
    vouches_inner(run, car, head, &BuilderActor::recorded(car))
}

fn verdict_refusal(run_id: &str, verdict: &str) -> String {
    format!(
        "run {}'s verdict is {verdict:?}, not {RELEASE:?}",
        short(run_id)
    )
}

fn vouches_inner(
    run: &Value,
    car: &Value,
    head: &str,
    builder: &BuilderActor,
) -> Result<(), String> {
    let run_id = str_at(run, "/id");
    let car_id = str_at(car, "/id");
    if run_id.is_empty() {
        return Err("the named review run carries no id".into());
    }
    if str_at(run, "/kind") != "agent-run" {
        return Err(format!(
            "{} is a {} packet, not an agent-run — a review verdict is recorded on the \
             reviewer's run by boss review",
            short(run_id),
            str_at(run, "/kind")
        ));
    }
    if builder_run(car) == Some(run_id) {
        return Err(format!(
            "run {} built this car (its agent_run) — the builder's review is no review",
            short(run_id)
        ));
    }
    // A DISPATCHED run names the packet and step it claimed (`boss
    // dispatch` writes both). Held to them, a run opened on car A's
    // review cannot vouch for car B (review 0545d1b1, 2026-09-30). A
    // hand-filed run names none, and is judged as before.
    let opened_on = str_at(run, "/metadata/packet");
    if !opened_on.is_empty() {
        if opened_on != car_id {
            return Err(format!(
                "run {} was opened on {}, not on car {} — a reviewer vouches only for the \
                 car it was dispatched to",
                short(run_id),
                short(opened_on),
                short(car_id)
            ));
        }
        let step = str_at(run, "/metadata/step");
        if step != crate::car::REVIEW_SLUG {
            return Err(format!(
                "run {} was opened on step `{step}` of car {}, not on its `{}` step",
                short(run_id),
                short(car_id),
                crate::car::REVIEW_SLUG
            ));
        }
    }
    let Some(review) = run
        .pointer(&format!("/metadata/{REVIEW_KEY}"))
        .filter(|r| r.is_object())
    else {
        return Err(format!(
            "run {} records no review verdict — the reviewer runs boss review <car> --verdict \
             release inside its own run",
            short(run_id)
        ));
    };
    let reviewed = str_at(review, "/car");
    if reviewed != car_id {
        return Err(format!(
            "run {}'s review is of car {}, not {}",
            short(run_id),
            short(reviewed),
            short(car_id)
        ));
    }
    let verdict = str_at(review, "/verdict");
    if verdict != RELEASE {
        return Err(verdict_refusal(run_id, verdict));
    }
    let sha = str_at(review, "/reviewed_sha");
    if head.is_empty() || sha != head {
        return Err(format!(
            "run {} reviewed {}, and the car's head is {} — a review of another head is no \
             review of this one",
            short(run_id),
            short(sha),
            short(head)
        ));
    }
    // The builder-run check above is the narrow case of this one: the
    // builder is an ACTOR, and a second run of its own is still its
    // review, dispatched or hand-filed (backlog 8e97a4ec). Asked last, so
    // every refusal above still reads as it did, and a review that would
    // otherwise vouch is refused for whose it is.
    builder.independent(run)
}

/// What the release rule reads besides the two packets: the pinned
/// protocol row and the immutable first records. The jobs API answers
/// from its own stores (`http/release.rs`). The CLI and the conductor
/// answer over HTTP.
#[async_trait::async_trait]
pub trait ExecutorRecordReader: Sync {
    /// Every review-run row for this car, or an error if the set is incomplete.
    async fn review_runs(&self, car: &str) -> Result<Vec<Value>> {
        bail!("this reader cannot read review history for car {car}")
    }
    /// One complete native agents/aliases snapshot. A missing adapter refuses
    /// alias-based authority; exact named identity needs no lookup.
    async fn release_actor_rows(&self) -> Result<Vec<Value>> {
        bail!("the agents registry is not configured for release aliases")
    }
    /// A packet as `GET /api/jobs/{id}` serves it, `None` when there is
    /// none: read for the run a car's `agent_run` names, whose agent is
    /// its latest editor ([`read_builder_actor`]). A missing adapter
    /// refuses.
    async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
        bail!("this reader cannot read packet {}", short(id))
    }
    /// The protocol row `kind` v`version`, as `GET
    /// /api/workflows/{kind}/versions/{version}` serves it.
    async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>>;
    async fn executor_original(
        &self,
        job: uuid::Uuid,
        step: uuid::Uuid,
        key: &str,
    ) -> Result<Option<crate::first_record::FirstRecord>>;
}

/// A dispatched run's originating review step takes precedence. A hand-filed
/// run without a dispatch edge is bound by the car named in its review.
/// `boss review` asks it before any write, of the run as its verdict would
/// leave it, so no verdict is recorded where this history cannot read it
/// (review eb532274 F2).
pub fn review_history_member(metadata: &Value, car: &str) -> bool {
    let packet = str_at(metadata, "/packet");
    if packet.is_empty() {
        str_at(metadata, "/review/car") == car
    } else {
        packet == car && str_at(metadata, "/step") == crate::car::REVIEW_SLUG
    }
}

pub(crate) fn review_history_building(
    steps: &[boss_core::job::Step],
) -> Option<&boss_core::job::Step> {
    steps
        .iter()
        .filter(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
        .min_by_key(|step| (step.sort_order, *step.id.inner().as_uuid()))
}

pub(crate) fn review_history_row(
    job: &boss_core::job::Job,
    steps: &[boss_core::job::Step],
) -> Value {
    let metadata = [
        "packet",
        "step",
        "agent",
        crate::opened_by::OPENED_BY_KEY,
        REVIEW_KEY,
    ]
    .into_iter()
    .filter_map(|key| {
        job.metadata
            .get(key)
            .map(|value| (key.into(), value.clone()))
    })
    .collect::<serde_json::Map<_, _>>();
    let building = review_history_building(steps)
        .map(|step| json!({"id": step.id, "spec_slug": BUILDING_SLUG}));
    json!({"id": job.id, "kind": job.kind, "metadata": metadata,
        "steps": building.into_iter().collect::<Vec<_>>()})
}

pub fn review_history_path(car: &str) -> String {
    format!("/api/jobs/{car}/review-history")
}

pub fn review_history_snapshot(car: &str, body: Option<Value>) -> Result<Vec<Value>> {
    let body = body.context("the car's review history returned no body")?;
    let rows = body["data"]
        .as_array()
        .context("the car's review history returned no rows")?;
    ensure_review_history(car, rows, body["total"].as_u64())?;
    anyhow::ensure!(body["car"] == car, "the review history names another car");
    Ok(rows.clone())
}

fn ensure_review_history(car: &str, rows: &[Value], total: Option<u64>) -> Result<()> {
    anyhow::ensure!(
        total == Some(rows.len() as u64) && rows.len() <= REVIEW_HISTORY_LIMIT as usize,
        "the car's review history was not read whole"
    );
    let mut ids = std::collections::HashSet::new();
    for row in rows {
        let run: uuid::Uuid = str_at(row, "/id")
            .parse()
            .context("a review history row has no full run id")?;
        anyhow::ensure!(
            ids.insert(run)
                && row["kind"] == "agent-run"
                && review_history_member(&row["metadata"], car),
            "review history for car {car} returned unexpected or duplicate run {run}"
        );
    }
    Ok(())
}

/// All seats whose recorded RELEASE needs separation from the releaser.
/// The held head and the verdict bind the review to this decision. The
/// review step's current assignment can change independently of either.
pub(crate) async fn reviewers_at_held_head(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    head: &str,
    rows: &[Value],
) -> Result<Vec<crate::eligibility::Reviewer>> {
    use crate::executor_attestation::ExecutorProvenanceRequirement;

    let car_id = str_at(car, "/id");
    ensure_review_history(car_id, rows, Some(rows.len() as u64))?;
    let require_verified =
        pinned_executor_requirement(reader, car).await? == ExecutorProvenanceRequirement::Verified;
    let mut reviewers = Vec::new();
    for row in rows {
        let run = str_at(row, "/id");
        let review = &row["metadata"][REVIEW_KEY];
        let reviewed = str_at(review, "/reviewed_sha");
        if str_at(review, "/car") != car_id
            || str_at(review, "/verdict") != RELEASE
            || (reviewed_head_matches(head, reviewed) != Some(true)
                && crate::review_carry::carried(car, reviewed, head).is_none())
        {
            continue;
        }
        // For advisory reviews the release door reads the run's recorded
        // verdict and actor. An auxiliary first record supplies a signer
        // only when the pinned executor protocol verifies that binding.
        let mut identities: Vec<String> = review_run_actors(row)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if require_verified {
            let eligibility = read_executor_eligibility(reader, row, car, reviewed).await?;
            vouches_with_executor(row, car, reviewed, &eligibility).map_err(anyhow::Error::msg)?;
            let actor = eligibility
                .original_verdict()
                .context("the verified review has no verdict signer")?
                .actor
                .to_string();
            if !identities.contains(&actor) {
                identities.push(actor);
            }
        }
        if identities.is_empty() {
            // One unknown author leaves every seat's independence unknown.
            return Ok(Vec::new());
        }
        reviewers.extend(
            identities
                .into_iter()
                .map(|actor| crate::eligibility::Reviewer {
                    run: run.to_owned(),
                    actor,
                }),
        );
    }
    Ok(reviewers)
}

/// Read the same closure evidence before the CLI records a verdict and
/// before the release door acts on it. The candidate's own row is excluded
/// so a retry cannot consume the answers it is being asked to record.
pub async fn judge_prior_findings(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    run_id: &str,
    candidate: &Value,
    builder: &BuilderActor,
    recorded_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<()> {
    let car_id = str_at(car, "/id");
    let run_id: uuid::Uuid = run_id
        .parse()
        .context("the candidate has no full review run id")?;
    let rows = reader
        .review_runs(car_id)
        .await
        .context("reading the car's review history")?;
    let candidate_at = prior_candidate_at(candidate, recorded_at);
    read_blockers(reader, car_id, &rows, Some(run_id), builder, candidate_at)
        .await?
        .judge(candidate, candidate_at)
}

fn prior_candidate_at(
    candidate: &Value,
    recorded_at: Option<crate::review_findings::When>,
) -> Option<crate::review_findings::When> {
    recorded_at.or_else(|| crate::review_findings::judgment_at(candidate).ok())
}

/// The findings a review of `car` recorded at `at` would answer, from the
/// reading the door itself judges ([`read_blockers`]). `rows` is the car's
/// whole review history as `reader` serves it.
pub async fn applicable_findings(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    rows: &[Value],
    at: chrono::DateTime<chrono::Utc>,
) -> Result<crate::review_findings::Applicable> {
    let builder = read_builder_actor(reader, car).await?;
    let blockers =
        read_blockers(reader, str_at(car, "/id"), rows, None, &builder, Some(at)).await?;
    Ok(blockers.applicable())
}

/// Every blocking finding of a car's review history, as a verdict recorded
/// at `candidate_at` meets it, and the recorded reviews left out.
async fn read_blockers(
    reader: &impl ExecutorRecordReader,
    car_id: &str,
    rows: &[Value],
    candidate: Option<uuid::Uuid>,
    builder: &BuilderActor,
    candidate_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<crate::review_findings::Blockers> {
    ensure_review_history(car_id, rows, Some(rows.len() as u64))?;
    let mut history = Vec::with_capacity(rows.len());
    for run in rows {
        let id = str_at(run, "/id").parse()?;
        if Some(id) != candidate {
            let verdict = read_historical_verdict(reader, run, id)
                .await
                .with_context(|| {
                    format!("reading original verdict evidence for review run {id}")
                })?;
            history.push((id, run, verdict));
        }
    }
    Ok(blockers_from_history(
        car_id,
        history,
        builder,
        candidate_at,
    ))
}

fn blockers_from_history<'a>(
    car_id: &str,
    history: impl IntoIterator<Item = (uuid::Uuid, &'a Value, HistoricalVerdict<'a>)>,
    builder: &BuilderActor,
    candidate_at: Option<crate::review_findings::When>,
) -> crate::review_findings::Blockers {
    use crate::review_findings::{self, Blockers, PROTOCOL, PROTOCOL_KEY};

    let mut blockers = Blockers::default();
    let mut ordered = Vec::new();
    for (id, run, historical) in history {
        let (review, recorded_at) = match historical {
            HistoricalVerdict::Missing => continue,
            HistoricalVerdict::Recorded(review, at) => (std::borrow::Cow::Borrowed(review), at),
            HistoricalVerdict::Original(review, at) => (std::borrow::Cow::Owned(review), Some(at)),
            HistoricalVerdict::Unreadable(why) => {
                // There is no usable judgment time. Keep the obligation
                // before any later judgment without crediting any answers.
                blockers.unreadable(id, chrono::DateTime::<chrono::Utc>::MIN_UTC, &anyhow!(why));
                continue;
            }
        };
        if !review_findings::is_structured(&review) {
            blockers.leave_out(id, &review);
            continue;
        }
        let protocol = review.get(PROTOCOL_KEY);
        // The record is bound to this car by its id (membership above) and
        // to the head it read. NOT by branch: `boss rerail --finish` onto a
        // new name rewrites the car's `metadata.branch` and keeps the old
        // one only in `rerail_origins`, so demanding the review's branch
        // equal the car's current one refused every judgment of a renamed
        // car, for good (review eb532274 F1). The branch a review recorded
        // stays on it as what it read, and judges nothing.
        let at = recorded_at
            .map(Ok)
            .unwrap_or_else(|| review_findings::judgment_at(&review));
        // A FILER'S TIME NEVER ORDERS A BLOCKER AFTER AN ANSWER (review
        // bb8b447d F2). With no immutable original, `at` is whatever the
        // run's filer wrote, so it still orders this record's own answers
        // among the history, but its blockers open at the start of time:
        // dated 2099 they opened after every candidate and no answer could
        // ever meet them. Only a server-recorded time opens a blocker later.
        let opened = recorded_at.unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
        let readable = if protocol.is_some_and(|protocol| protocol != PROTOCOL) {
            // A protocol this reader does not know is not skipped: a
            // newer writer's blockers would vanish in an older reader. It
            // is not refused either, which let one hand-filed run wedge
            // any car. It is judged unreadable, one answerable blocker.
            Err(anyhow::anyhow!("it records an unknown findings protocol"))
        } else if review["car"] != car_id
            || str_at(&review, "/reviewed_sha").is_empty()
            || !review["verdict"]
                .as_str()
                .is_some_and(|verdict| VERDICTS.contains(&verdict))
        {
            Err(anyhow::anyhow!(
                "it does not name this car, a reviewed head and a verdict"
            ))
        } else {
            at.as_ref()
                .map(|_| ())
                .map_err(|why| anyhow::anyhow!("{why:#}"))
        };
        // An unreadable time sorts first: any later answer may meet it.
        let at = at.unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
        // A later repair can change who built the car. Keep the old
        // blockers and leave their answers to an independent reviewer.
        // A record with no marker opens its blockers and closes none: no
        // door that asked for answers wrote it, so crediting one would
        // release a car the rule holds (backlog 66646900).
        let answers_count = protocol.is_some() && builder.independent(run).is_ok();
        ordered.push((at, id, review, opened, answers_count, readable));
    }
    ordered.sort_unstable_by_key(|(at, id, ..)| (*at, *id));

    let start = chrono::DateTime::<chrono::Utc>::MIN_UTC;
    for (at, id, review, opened, answers_count, readable) in ordered {
        let credit = answers_count && candidate_at.is_some_and(|candidate| at < candidate);
        if let Err(why) = readable.and_then(|()| blockers.apply(id, &review, at, opened, credit)) {
            // Unreadable, it opens at the start of time as above (review
            // bb8b447d F2): its parsed time is no more the server's.
            blockers.unreadable(id, start, &why);
        }
    }
    blockers
}

#[derive(Debug)]
enum HistoricalVerdict<'a> {
    Missing,
    /// The projection, with no immutable original behind it: its time is
    /// whatever its filer wrote.
    Recorded(&'a Value, Option<crate::review_findings::When>),
    /// The immutable original, at its server-recorded time.
    Original(Value, crate::review_findings::When),
    Unreadable(&'static str),
}

impl<'a> HistoricalVerdict<'a> {
    fn projection(review: Option<&'a Value>, at: Option<crate::review_findings::When>) -> Self {
        match review {
            None => Self::Missing,
            Some(review) if review.is_object() => Self::Recorded(review, at),
            Some(_) => Self::Unreadable("the verdict projection is not a record"),
        }
    }
}

/// Classify a settled read that found no original verdict. A projection
/// that claims an executor binding with no immutable verdict behind it, or
/// is not a record at all, earns no verdict and no answer credit: it stands
/// as ONE answerable blocker. It never refuses the whole judgment. A run's
/// `packet` and `step` are written by whoever files it, so they are no
/// dispatch identity, and a missing original is an absence, not a mismatch
/// (review ae3bd1e8 F1). An original that does exist is judged in place of
/// its projection, never refused (review bb8b447d F1,
/// [`read_historical_verdict`]): only a failed store read refuses.
fn missing_historical_verdict<'a>(
    review: Option<&'a Value>,
    missing_required_evidence: Option<&'static str>,
) -> HistoricalVerdict<'a> {
    match missing_required_evidence {
        Some(why) => HistoricalVerdict::Unreadable(why),
        None => HistoricalVerdict::projection(review, None),
    }
}

async fn read_historical_verdict<'a>(
    reader: &impl ExecutorRecordReader,
    run: &'a Value,
    id: uuid::Uuid,
) -> Result<HistoricalVerdict<'a>> {
    let building = historical_building(run)?;
    let original = match building {
        Some(building) => {
            reader
                .executor_original(id, building, ORIGINAL_VERDICT_KEY)
                .await?
        }
        None => None,
    };
    Ok(historical_verdict(run, building, original))
}

fn historical_building(run: &Value) -> Result<Option<uuid::Uuid>> {
    steps(run)
        .into_iter()
        .find(|step| step["spec_slug"] == BUILDING_SLUG)
        .map(|step| {
            str_at(step, "/id")
                .parse()
                .context("the historical Building id is invalid")
        })
        .transpose()
}

fn historical_verdict(
    run: &Value,
    building: Option<uuid::Uuid>,
    original: Option<crate::first_record::FirstRecord>,
) -> HistoricalVerdict<'_> {
    let metadata = &run["metadata"];
    let review = metadata.get(REVIEW_KEY);
    let claims_binding = review
        .and_then(|review| review.get("executor_binding"))
        .is_some();
    if building.is_none() {
        return missing_historical_verdict(
            review,
            claims_binding.then_some("the review binding has no Building identity"),
        );
    }
    let Some(original) = original else {
        // No immutable verdict: whatever the projection or the run's
        // filer-written dispatch edge claims, there is nothing to
        // mismatch, so the record stands as one answerable blocker
        // (review ae3bd1e8 F1). A failed read of the original above still
        // fails the whole judgment: that is the store, not the record.
        return missing_historical_verdict(
            review,
            claims_binding.then_some("the review binding has no immutable verdict"),
        );
    };
    // AN ORIGINAL IS JUDGED, NEVER A REFUSAL OF THE WHOLE JUDGMENT (review
    // bb8b447d F1). Its receipt, order and projection used to be required
    // to conserve, and any mismatch refused every judgment of the car. But
    // anyone who can file an agent-run naming this car's review step can
    // write the first `review.verdict` on its own Building step, since
    // nothing reserves the key, and a genuine run's projection can be
    // PATCHed after its original. When they all conserve, the projection
    // IS the original and its time IS the original's server time, so the
    // judgment below is the same one. When they do not, the original is
    // still the record and `recorded_at` is still server time: an edited
    // projection can neither wedge the car nor drop the findings recorded
    // first. Who wrote it is judged as for every run (`builder.independent`).
    if !original.value.is_object() {
        return HistoricalVerdict::Unreadable("the immutable verdict is not a record");
    }
    HistoricalVerdict::Original(original.value, original.recorded_at)
}

pub fn immutable_record_resource(
    record: &crate::first_record::FirstRecord,
    job: uuid::Uuid,
    step: uuid::Uuid,
    key: &str,
) -> Result<()> {
    if record.job_id.inner().as_uuid() != &job
        || record.step_id.inner().as_uuid() != &step
        || record.key != key
    {
        bail!("the immutable record response belongs to another resource");
    }
    Ok(())
}

/// Resolve the admitted protocol, never the mutable convenience projection.
pub async fn pinned_executor_requirement(
    reader: &impl ExecutorRecordReader,
    car: &Value,
) -> Result<crate::executor_attestation::ExecutorProvenanceRequirement> {
    use crate::executor_attestation::ExecutorProvenanceRequirement;
    let row = pinned_source_protocol(reader, car).await?;
    let step = row
        .get("steps")
        .and_then(Value::as_array)
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["title"] == crate::car::REVIEW_SLUG)
        })
        .context("the pinned protocol has no review step")?;
    match step.get("agent") {
        None | Some(Value::Null) => Ok(ExecutorProvenanceRequirement::Advisory),
        Some(value) => {
            let agent: crate::agent_spec::AgentSpec = serde_json::from_value(value.clone())
                .context("the pinned executor declaration is unreadable")?;
            Ok(agent.executor_provenance)
        }
    }
}

async fn pinned_source_protocol(reader: &impl ExecutorRecordReader, car: &Value) -> Result<Value> {
    let kind = car
        .get("kind")
        .and_then(Value::as_str)
        .context("the source packet has no protocol kind")?;
    let version = car
        .get("workflow_version")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .context("the source packet has no pinned protocol version")?;
    let row = reader
        .protocol_version(kind, version)
        .await?
        .context("the pinned source protocol is unavailable")?;
    if row["kind"] != kind
        || row["version"] != version
        || !matches!(row["status"].as_str(), Some("active" | "retired"))
    {
        bail!("the source protocol read does not match its immutable pin");
    }
    Ok(row)
}

/// Authority read during this operation. Neither callers nor metadata can
/// construct it. A verified result retains the original receipt's identity.
#[derive(Debug)]
pub struct ExecutorReviewEligibility {
    car: String,
    head: String,
    verified: Option<crate::executor_attestation::VerifiedExecutor>,
    original_verdict: Option<crate::first_record::FirstRecord>,
    original_receipt: Option<crate::first_record::FirstRecord>,
    /// The car's builder, read with the rest (backlog 8e97a4ec), so every
    /// caller of [`vouches_with_executor`] refuses its review.
    builder: BuilderActor,
}

pub fn judgment_time(
    value: &Value,
    receipt: &crate::first_record::FirstRecord,
) -> Result<chrono::DateTime<chrono::Utc>, String> {
    let at = value
        .get("at")
        .and_then(Value::as_str)
        .and_then(|at| at.parse::<chrono::DateTime<chrono::Utc>>().ok())
        .ok_or("the original verdict judgment time is unreadable")?;
    if receipt.recorded_at > at {
        return Err(
            "an executor receipt recorded after judgment cannot be bound to that verdict".into(),
        );
    }
    Ok(at)
}

pub fn original_verdict_matches(
    original: &crate::first_record::FirstRecord,
    run: &Value,
    building: uuid::Uuid,
    receipt: &crate::first_record::FirstRecord,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let scalar: Value = serde_json::from_str(&original.value_json)
        .map_err(|_| "the original verdict scalar is unreadable")?;
    let canonical = boss_core::job::canonical_json_bytes(&scalar);
    let judged_at = judgment_time(&scalar, receipt)?;
    if original.job_id.to_string() != str_at(run, "/id")
        || original.step_id.to_string() != building.to_string()
        || original.key != ORIGINAL_VERDICT_KEY
        || scalar != original.value
        || canonical != original.canonical
        || hex::encode(Sha256::digest(&canonical)) != original.digest
        || run.pointer(&format!("/metadata/{REVIEW_KEY}")) != Some(&original.value)
        || receipt.job_id != original.job_id
        || receipt.step_id != original.step_id
        || receipt.key != crate::executor_attestation::EXECUTOR_BINDING_KEY
        || receipt.value.get("actor").and_then(Value::as_str)
            != Some(original.actor.to_string().as_str())
        || receipt.recorded_at > original.recorded_at
        || judged_at > original.recorded_at
        || original.value.get("executor_binding")
            != Some(&json!({"digest":receipt.digest,"event_id":receipt.event_id}))
    {
        return Err(
            "the verdict does not conserve its original receipt, actor, bytes and order".into(),
        );
    }
    Ok(())
}

impl ExecutorReviewEligibility {
    pub fn record_binding(&self) -> Option<Value> {
        self.verified
            .as_ref()
            .map(|executor| json!({"digest":executor.digest(),"event_id":executor.event_id()}))
    }

    /// Whether an authenticated launch receipt verified the executor.
    pub fn is_verified(&self) -> bool {
        self.verified.is_some()
    }

    /// The immutable verdict already on record, if any.
    pub fn original_verdict(&self) -> Option<&crate::first_record::FirstRecord> {
        self.original_verdict.as_ref()
    }

    /// The immutable launch receipt this eligibility was read from.
    pub fn original_receipt(&self) -> Option<&crate::first_record::FirstRecord> {
        self.original_receipt.as_ref()
    }
}

pub fn vouches_with_executor(
    run: &Value,
    car: &Value,
    head: &str,
    eligibility: &ExecutorReviewEligibility,
) -> Result<(), String> {
    if eligibility.car != str_at(car, "/id") || eligibility.head != head {
        return Err("executor eligibility belongs to another source claim/head".into());
    }
    let binding = eligibility.record_binding();
    if run.pointer(&format!("/metadata/{REVIEW_KEY}/executor_binding")) != binding.as_ref() {
        return Err("the verdict does not retain the original verified executor receipt".into());
    }
    if eligibility.verified.is_some() {
        let original = eligibility
            .original_verdict
            .as_ref()
            .ok_or("verified review has no original immutable verdict")?;
        let receipt = eligibility
            .original_receipt
            .as_ref()
            .ok_or("verified review has no original immutable receipt")?;
        let building = steps(run)
            .into_iter()
            .find(|step| step["spec_slug"] == BUILDING_SLUG)
            .and_then(|step| step["id"].as_str())
            .and_then(|id| id.parse().ok())
            .ok_or("verified review has no valid Building identity")?;
        original_verdict_matches(original, run, building, receipt)?;
    }
    vouches_inner(run, car, head, &eligibility.builder)
}

/// A car's branch, or a refusal naming the car.
pub fn branch_of(car: &Value) -> Result<&str> {
    Some(str_at(car, "/metadata/branch"))
        .filter(|b| !b.is_empty())
        .ok_or_else(|| anyhow!("car {} names no branch", short(str_at(car, "/id"))))
}

/// Original immutable records are read from storage. The current production
/// verifier refuses because no authenticated host/tool issuer is installed.
pub async fn read_executor_eligibility(
    reader: &impl ExecutorRecordReader,
    run: &Value,
    car: &Value,
    head: &str,
) -> Result<ExecutorReviewEligibility> {
    use crate::executor_attestation::{
        EXECUTOR_BINDING_KEY, ExecutorExpectation, ExecutorProvenanceRequirement, SOURCE_CLAIM_KEY,
        UnavailableLaunchReceiptVerifier, executor_eligibility,
    };
    let requirement = pinned_executor_requirement(reader, car).await?;
    let builder = read_builder_actor(reader, car)
        .await
        .context("the car's builder actor could not be read")?;
    let advisory = || ExecutorReviewEligibility {
        car: str_at(car, "/id").into(),
        head: head.into(),
        verified: None,
        original_verdict: None,
        original_receipt: None,
        builder: builder.clone(),
    };
    let native = str_at(run, "/id");
    let building = steps(run)
        .into_iter()
        .find(|step| step["spec_slug"] == BUILDING_SLUG);
    let Some(building) = building else {
        if requirement == ExecutorProvenanceRequirement::Advisory {
            return Ok(advisory());
        }
        bail!("the native run has no Building claim");
    };
    let building_id = building
        .get("id")
        .and_then(Value::as_str)
        .context("the Building claim has no id")?;
    let native_id: uuid::Uuid = native.parse().context("the native run id is invalid")?;
    let building_uuid: uuid::Uuid = building_id
        .parse()
        .context("the Building claim id is invalid")?;
    let source = reader
        .executor_original(native_id, building_uuid, SOURCE_CLAIM_KEY)
        .await?;
    let Some(source) = source else {
        if requirement == ExecutorProvenanceRequirement::Advisory {
            return Ok(advisory());
        }
        bail!("verified executor requires the original immutable source claim");
    };
    let claim = crate::executor_attestation::read_source_claim(&source)?;
    let source_step = review_step(car).context("the source packet has no review step")?;
    let reference = format!("refs/heads/{}", branch_of(car)?);
    if claim.native_run.to_string() != native
        || claim.source_job.to_string() != str_at(car, "/id")
        || claim.source_step.to_string() != str_at(source_step, "/id")
        || claim.source_slug != crate::car::REVIEW_SLUG
        || Some(i64::from(claim.protocol_version)) != car["workflow_version"].as_i64()
        || claim.executor_provenance != requirement
        || claim
            .source_ref
            .as_deref()
            .is_some_and(|value| value != reference)
        || claim
            .source_head
            .as_deref()
            .is_some_and(|value| value != head)
    {
        bail!(
            "the original source claim cannot be downgraded or reused after its protocol/head changes"
        );
    }
    if requirement == ExecutorProvenanceRequirement::Advisory {
        return Ok(advisory());
    }
    let record = reader
        .executor_original(native_id, building_uuid, EXECUTOR_BINDING_KEY)
        .await?
        .context("verified executor requires an immutable launch receipt")?;
    let mut expectation: ExecutorExpectation = serde_json::from_value(record.value.clone())
        .context("the executor binding is unreadable")?;
    if expectation.native_run.to_string() != native
        || expectation.source_job.to_string() != str_at(car, "/id")
        || expectation.source_step.to_string() != str_at(source_step, "/id")
        || expectation.source_slug != crate::car::REVIEW_SLUG
        || Some(i64::from(expectation.protocol_version)) != car["workflow_version"].as_i64()
        || expectation.source_ref.as_deref() != Some(reference.as_str())
        || expectation.source_head.as_deref() != Some(head)
        || record.step_id.to_string() != building_id
        || building
            .get("assignee_id")
            .and_then(Value::as_str)
            .is_some_and(|actor| actor != expectation.actor)
        || source_step
            .get("assignee_id")
            .and_then(Value::as_str)
            .is_some_and(|actor| actor != expectation.actor)
    {
        bail!("the immutable executor binding does not match the exact current source claim/head");
    }
    expectation.source_claim = Some(source);
    let verified = executor_eligibility(
        requirement,
        Some(&record),
        Some(&expectation),
        &UnavailableLaunchReceiptVerifier,
    )?;
    let original_verdict = reader
        .executor_original(native_id, building_uuid, ORIGINAL_VERDICT_KEY)
        .await?;
    Ok(ExecutorReviewEligibility {
        car: str_at(car, "/id").into(),
        head: head.into(),
        verified,
        original_verdict,
        original_receipt: Some(record),
        builder,
    })
}

pub fn executor_review_eligibility(car: &Value) -> Result<(), String> {
    use crate::executor_attestation::{
        ExecutorProvenanceRequirement, UnavailableLaunchReceiptVerifier, executor_eligibility,
    };
    let declaration = review_step(car)
        .and_then(|step| step["metadata"].get(crate::agent_spec::EXECUTOR_PROVENANCE_KEY));
    let requirement = match declaration {
        None => ExecutorProvenanceRequirement::Advisory,
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| "the pinned executor provenance declaration is unreadable".to_string())?,
    };
    // There is no authenticated host/tool receipt adapter in this deployment.
    // An actor header, model metadata or self-attestation must not stand in
    // for that authority. The same domain predicate keeps every door closed.
    executor_eligibility(requirement, None, None, &UnavailableLaunchReceiptVerifier)
        .map(|_| ())
        .map_err(|why| format!("the pinned FORMAL executor requirement is unmet: {why}; no authenticated host/tool receipt adapter is available"))
}

/// PURE: may the run this shell is (`releaser`, its `BOSS_AGENT_RUN`)
/// release `car`? Refused when it is not a full run id, and when it is
/// the car's builder run (backlog b7b02024 car 3, design 7cedfa29 Q1,
/// design b08725c2 row A). Asked of both release forms. The bare form
/// asks it through [`may_release`], and the review form asks it at the
/// door.
///
/// THE BUILDER RUN is the car's `agent_run`. That is the run the gate
/// that filed the car stamped, re-stamped by every later green that
/// carries a run (the auto-park refresh). A green with NO run keeps the
/// one before, so after a hand repair the refusal still binds the run
/// that built the car (review 5aa91689 N1: fails open, locks no one out).
///
/// No run in the shell, another run, or a car with no builder run is
/// not refused. The refusal binds agent runs and never a person. The
/// yard's control is a person's (its request carries no run), so it is
/// never refused here.
pub fn may_release(car: &Value, releaser: Option<&str>) -> Result<(), String> {
    executor_review_eligibility(car)?;
    may_release_identity(car, releaser)
}

pub fn may_release_identity(car: &Value, releaser: Option<&str>) -> Result<(), String> {
    let env = AGENT_RUN_ENV;
    let id = str_at(car, "/id");
    let branch = str_at(car, "/metadata/branch");
    let target = if branch.is_empty() { short(id) } else { branch };
    let Some(run) = releaser.map(str::trim).filter(|r| !r.is_empty()) else {
        return Ok(());
    };
    if !looks_like_uuid(run) {
        return Err(format!(
            "boss release: REFUSED — {env}={run:?} is not a full run id (36 characters, \
             8-4-4-4-12), and a release records the run that gave it. Nothing was written. \
             Export the run's full id, or release from a shell that is no run: `env -u {env} \
             boss release {target} …`."
        ));
    }
    let Some(builder) = builder_run(car) else {
        return Ok(());
    };
    if !run.eq_ignore_ascii_case(builder) {
        return Ok(());
    }
    Err(format!(
        "boss release: REFUSED — this shell is run {builder} ({env}), the run that built car \
         {} {branch} (the car's agent_run, stamped by the green that filed or last refreshed \
         it), and the run that built a car does not release it (backlog b7b02024 car 3). \
         Nothing was written; the car stays held. The road around it: any other actor \
         releases it on its review, from a shell that is not this run — `boss release \
         {target} --review <the reviewer's run, full id>`, the three verbs `boss release \
         --help` names. A person who gated the car inside a run of his own releases from a \
         shell without it: `env -u {env} boss release {target} --review <run>`.",
        short(id)
    ))
}

/// The actor a car's release is reserved for, when its review step names
/// one ([`crate::car::RELEASER`], written by `boss hold --releaser`). A
/// blank or non-string value names no one here, and [`may_release_by`]
/// refuses every actor on it (fail closed, design 6fa9c790 Q1).
pub fn reserved_for(car: &Value) -> Option<&str> {
    reserved_for_step(review_step(car))
}

/// The step a refusal is about, as a reader of the car finds it.
fn step_called(step: Option<&Value>) -> &'static str {
    match step.map(|step| str_at(step, "/spec_slug")) {
        Some(crate::eligibility::RELEASE_STEP) => "release step",
        _ => "review step",
    }
}

fn reserved_for_step(step: Option<&Value>) -> Option<&str> {
    step.map(|row| str_at(row, &format!("/metadata/{}", crate::car::RELEASER)))
        .filter(|actor| !actor.is_empty())
}

/// PURE: only the named actor releases a reserved car (design 6fa9c790 Q1).
/// The judge separately admits aliases bound by the native agents registry.
pub fn may_release_by(car: &Value, by: &str) -> Result<(), String> {
    may_release_by_step(car, review_step(car), by)
}

fn may_release_by_step(car: &Value, step: Option<&Value>, by: &str) -> Result<(), String> {
    let id = str_at(car, "/id");
    let branch = str_at(car, "/metadata/branch");
    let target = if branch.is_empty() { short(id) } else { branch };
    let on = step_called(step);
    let Some(reserved) = reserved_for_step(step) else {
        // FAIL CLOSED (review 3af8f7e2 N1): a mark PRESENT in a shape
        // that names no one — a list, an object, a bool, null, a blank
        // string — is a hand-written merge whose intent cannot be read,
        // so no actor releases the car. Only an absent mark leaves
        // it unreserved. `boss hold --releaser` writes a string.
        let mark = step.and_then(|s| s.pointer(&format!("/metadata/{}", crate::car::RELEASER)));
        return match mark {
            Some(mark) => Err(format!(
                "car {} {target} carries {}={mark} on its {on}, which names no actor, so \
                 its release cannot be read as unreserved and {} does not release it (review \
                 3af8f7e2 N1). Nothing was written; the car stays held for a person, who \
                 releases it on its review: `boss release {target} --review <the reviewer's \
                 run, full id>`, or the yard's Release.",
                short(id),
                crate::car::RELEASER,
                by.trim()
            )),
            _ => Ok(()),
        };
    };
    if by.trim() == reserved {
        return Ok(());
    }
    Err(format!(
        "car {} {target} is reserved for {reserved}'s own release ({} on its {on}, \
         written by boss hold --releaser), so {} does not release it (design 6fa9c790 Q1). \
         Nothing was written; the car stays held for {reserved}, who releases it on its review: \
         `boss release {target} --review <the reviewer's run, full id>`, or the yard's Release.",
        short(id),
        crate::car::RELEASER,
        by.trim()
    ))
}

/// May `by` lift `car`'s hold, as any door that writes the review step
/// asks it: the step merge and evidence doors, the bare `boss release`,
/// the strike release. Strict: a reservation binds every actor but its
/// own row and that row's aliases, the verdict rule included, because
/// these doors judge no review (review f1a05d87 on 3fa58e94).
pub async fn may_release_as(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    by: &str,
) -> Result<(), String> {
    release_authority(reader, car, review_step(car), by, false)
        .await
        .map(|_| ())
}

/// Judge the exact step targeted by a metadata write. The old callers
/// that still write Review keep using [`may_release_as`].
pub(crate) async fn may_release_as_on_step(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: &Value,
    by: &str,
) -> Result<(), String> {
    release_authority(reader, car, Some(step), by, false)
        .await
        .map(|_| ())
}

/// What a metadata write that is NOT the release door's asks of a step
/// carrying a car's release authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrdinaryWrite {
    /// It touches none of the judged keys.
    Unrelated,
    /// It lands only while the judged keys read as they were judged.
    Fenced,
    /// It lifts a brake or moves a reservation: only whom
    /// [`may_release_as_on_step`] admits, and fenced as well.
    AsReleaser,
    /// It moves the head of a held Release step and nothing else. It lands
    /// only to the head of the newest green gate of the car's branch,
    /// which the door reads from the store, and fenced as well.
    MovesHead,
}

/// PURE: may an ordinary write, the step merge door's or the evidence a
/// conditional completion carries, put `patch` on `step`, the step of
/// `car` its hold and release live on?
///
/// WHY (backlog 74515a2c, reviews cb7b2fa7 and 7837c8b1, 2026-12-15).
/// Anyone with step-update rights could move the `hold_sha` of a Release
/// step held at one head to the head a review had read, and the holder's
/// release was then granted there; and on today's review step could take
/// a person's STOP off a held car, or write a release onto it. All 204.
///
/// THE WRITERS THAT MUST STILL LAND on today's review step, each driven
/// through the router in `review_step_writers.rs`: `boss hold`; the bare
/// and the strike release; a retirement's lift and put-back; the
/// conductor's red-train hold and its carry of a release over the dock's
/// replay ([`carries_release`]); the park and the refreshes that bind a
/// hold to a green's head.
///
/// THE HEAD OF A HELD RELEASE STEP MOVES ONE WAY (backlog 74515a2c,
/// 2026-12-16): alone, to a whole head, and there only as far as the
/// branch's newest green ([`OrdinaryWrite::MovesHead`]). Until then no
/// write moved it, so a car gated again was held for good at a head its
/// branch had left. It is no grant: the release door still asks for a
/// review that vouches at the head the step then names.
///
/// A BRAKE LANDS THERE ONLY WHOLE (the same item). A hold that names no
/// head, or a stop with no hold, landed (204) on a free Release step, and
/// the release door acts on neither. So what would stand after the write
/// must be a hold with a whole head; a stop may ride on that.
///
/// A RELEASED STEP TAKES NO NEW BRAKE (backlog cb0edde1, 2026-12-16). A
/// hold or a stop written onto a separate step after its release landed
/// (204) and stayed for good: no ordinary write clears one there, the
/// release door releases a car once, and [`ends_on_its_release`] refuses
/// the completion under it. So it is refused here rather than lifted by a
/// second door, which would be a second way to release. One written
/// before the release is fenced on the brakes as judged, so a release
/// landing in between refuses it too. No writer is refused by this: every
/// one of them writes Review ([`holdable`] says where `boss hold` goes).
pub(crate) fn judge_ordinary_write(
    car: &Value,
    step: &Value,
    patch: &serde_json::Map<String, Value>,
) -> Result<OrdinaryWrite, String> {
    use crate::car::{HOLD_SHA, OPERATOR_STOP, RELEASER};
    use crate::stranded::{marked, marked_value};
    let md = &step["metadata"];
    let separate = step["spec_slug"] == crate::eligibility::RELEASE_STEP;
    // A merge's `null` deletes, so it changes only a key the row has.
    let changes = |key: &str| {
        patch.get(key).is_some_and(|new| match md.get(key) {
            Some(now) => new.is_null() || new != now,
            None => !new.is_null(),
        })
    };
    let held = marked(md, "hold").is_some();
    let stopped = crate::car::has_operator_stop(md);
    let refuse = |what: &str| Err(only_the_release_door(car, step, what));
    // Stored arrays and objects keep a car held. A patch cannot lay a
    // structured hold, and a stored one cannot support a new stop (82bcff26).
    let malformed_hold = |value: &Value| matches!(value, Value::Array(_) | Value::Object(_));
    if patch.get("hold").is_some_and(malformed_hold) {
        return refuse("hold cannot be an array or object");
    }
    let clears_hold = patch
        .get("hold")
        .is_some_and(|value| marked_value(value).is_none());
    let lifts_stop = stopped && patch.get(OPERATOR_STOP).is_some_and(Value::is_null);
    let brakes = patch
        .get("hold")
        .is_some_and(|value| marked_value(value).is_some())
        || patch
            .get(OPERATOR_STOP)
            .is_some_and(|value| !value.is_null());
    if separate {
        if patch.contains_key(crate::car::RELEASE) {
            return refuse("a release is recorded only by the judged release door");
        }
        if clears_hold || patch.get(OPERATOR_STOP).is_some_and(Value::is_null) {
            return refuse("its hold and stop are lifted only by the judged release door");
        }
        if brakes && records_a_release(md) {
            return refuse("it already records a release, so it takes no new hold or stop");
        }
        let after = |key: &str| patch.get(key).or_else(|| md.get(key));
        let whole = after("hold")
            .is_some_and(|hold| !malformed_hold(hold) && marked_value(hold).is_some())
            && after(HOLD_SHA)
                .and_then(Value::as_str)
                .is_some_and(full_head);
        if brakes && !whole {
            return refuse(
                "a hold lands there only with the whole head it binds (hold_sha), and a stop \
                 only on such a hold, because the release door lifts nothing less",
            );
        }
        // The head is laid with the hold it binds, on a step that stands
        // free: a release names this head.
        let places_hold = !held && !stopped && patch.contains_key("hold");
        if changes(HOLD_SHA) && !places_hold {
            let alone = !["hold", OPERATOR_STOP, RELEASER]
                .iter()
                .any(|key| patch.contains_key(*key));
            let bound = held && !records_a_release(md) && !str_at(md, "/hold_sha").is_empty();
            if alone && bound && patch[HOLD_SHA].as_str().is_some_and(full_head) {
                return Ok(OrdinaryWrite::MovesHead);
            }
            return refuse(
                "the head its hold was placed at (hold_sha) does not move under it, except \
                 alone and to the head of its branch's newest green gate",
            );
        }
    } else {
        if changes(crate::car::RELEASE)
            && (held
                || stopped
                || !carries_release(&md[crate::car::RELEASE], &patch[crate::car::RELEASE]))
        {
            return refuse(
                "a release is recorded only by the judged release door, or carried unchanged \
                 over the dock's replay of a car that is not held",
            );
        }
        if lifts_stop && held && !clears_hold {
            return refuse("an operator's stop comes off with its hold, never on its own");
        }
    }
    let moves_reservation = md.get(RELEASER).is_some() && changes(RELEASER);
    if (held || stopped) && (clears_hold || lifts_stop || moves_reservation) {
        return Ok(OrdinaryWrite::AsReleaser);
    }
    let touched = clears_hold
        || lifts_stop
        || patch.contains_key(RELEASER)
        || patch.contains_key(crate::car::RELEASE)
        || (separate && (brakes || patch.contains_key(HOLD_SHA)));
    Ok(if touched {
        OrdinaryWrite::Fenced
    } else {
        OrdinaryWrite::Unrelated
    })
}

/// PURE: is `new` the release `old`, moved to another head over the
/// dock's replay (`review_verdict::carried_forward` in boss-cli writes
/// it)? Every fact of the release stands: who made it, on which review,
/// when, and the head that review READ. Whether the replay holds the same
/// tree is the conductor's to prove, against git.
fn carries_release(old: &Value, new: &Value) -> bool {
    let (Some(was), Some(is)) = (old.as_object(), new.as_object()) else {
        return false;
    };
    let read = Some(str_at(old, "/reviewed_sha"))
        .filter(|sha| !sha.is_empty())
        .unwrap_or(str_at(old, "/sha"));
    let moved = ["sha", "reviewed_sha", "carried_from", "carried_by"];
    let kept = |record: &serde_json::Map<String, Value>| {
        record
            .iter()
            .filter(|(key, _)| !moved.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<serde_json::Map<_, _>>()
    };
    !read.is_empty()
        && !str_at(new, "/sha").is_empty()
        && str_at(new, "/reviewed_sha") == read
        && str_at(new, "/carried_from") == str_at(old, "/sha")
        && !str_at(new, "/carried_by").is_empty()
        && kept(was) == kept(is)
}

/// A gate-run of a car's branch, as the head move reads it: when its green
/// was recorded and the head its receipt vouches for, each `None` where
/// the run does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedGreen {
    pub at: Option<chrono::DateTime<chrono::Utc>>,
    pub head: Option<String>,
    /// Why the gate-run cannot stand for the change, naming it: its record
    /// does not say whether it gated the change (review ef4e3a03 F1).
    pub unclear: Option<String>,
}

impl RecordedGreen {
    /// `None` when this step of a gate-run records no green.
    pub fn of(step: &boss_core::job::Step) -> Option<Self> {
        let green = step.spec_slug.as_deref() == Some("record-verdict")
            && step.metadata["verdict"] == "green";
        green.then(|| Self {
            at: step.completed_at,
            head: crate::car::parse_receipt(&step.metadata["receipt"])
                .map(|receipt| str_at(&receipt, "/head").to_string())
                .filter(|head| full_head(head)),
            unclear: None,
        })
    }

    /// The greens `steps` record for the gate-runs `runs`. A measurement's
    /// is a reading and no word on the car (review a364d8bb F1).
    pub fn of_runs(runs: &[boss_core::job::Job], steps: &[boss_core::job::Step]) -> Vec<Self> {
        let unclear: std::collections::BTreeMap<String, Option<String>> = runs
            .iter()
            .filter(|run| !crate::stranded::is_measurement(&run.metadata))
            .map(|run| {
                let why = crate::stranded::delivery(&run.metadata).err();
                let id = run.id.to_string();
                (id.clone(), why.map(|why| format!("gate-run {id}: {why}")))
            })
            .collect();
        steps
            .iter()
            .filter_map(|step| {
                let unclear = unclear.get(&step.job_id.to_string())?.clone();
                Self::of(step).map(|green| Self { unclear, ..green })
            })
            .collect()
    }
}

/// PURE: may the hold on `car`'s Release `step` move to `head`, given every
/// green recorded for its branch? Only when the newest of them vouches for
/// exactly that head. A green with no instant or no whole head, or two at
/// one instant for different heads, leaves the newest unknown, and an
/// unknown is not leave to move it.
///
/// WHY THE NEWEST (review 7837c8b1 A1): a step held at H2 could be moved
/// back to H1, which a review had read, and was then released there. H1 is
/// a green head of the same branch too, so "a green head" is not enough.
/// What this proves is bounded by who may write a gate-run's verdict; that
/// a car lands only what was released is boarding's own comparison
/// ([`boards_on_its_release`]).
pub(crate) fn moves_to_newest_green(
    car: &Value,
    step: &Value,
    head: &str,
    greens: &[RecordedGreen],
) -> Result<(), String> {
    let refuse = |why: &str| Err(only_the_release_door(car, step, why));
    if greens.is_empty() {
        return refuse(
            "no green gate is recorded for its branch, so there is no newest green head to move to",
        );
    }
    if greens.iter().any(|g| g.at.is_none() || g.head.is_none()) {
        return refuse(
            "a green gate of its branch records no instant or no whole head, so the newest \
             green head is unknown",
        );
    }
    let newest = greens.iter().filter_map(|g| g.at).max();
    let of_newest = || greens.iter().filter(|g| g.at == newest);
    if let Some(why) = of_newest().find_map(|g| g.unclear.as_deref()) {
        return refuse(&format!(
            "the newest green of its branch cannot move it: {why}"
        ));
    }
    let heads: std::collections::BTreeSet<&str> =
        of_newest().filter_map(|g| g.head.as_deref()).collect();
    if heads.len() == 1 && heads.contains(head) {
        return Ok(());
    }
    let heads: Vec<&str> = heads.into_iter().map(short).collect();
    refuse(&format!(
        "its hold moves only to the head of its branch's newest green gate, which is {}, not {}",
        heads.join(" and "),
        short(head),
    ))
}

/// PURE: why `car`'s separate Release step, as it would be written, may
/// not leave the open states: something still brakes it, or it records no
/// release at the head it was held at. Only the release door writes that
/// record ([`judge_ordinary_write`]), so a record that stands was judged.
pub(crate) fn ends_on_its_release(car: &Value, step: &Value) -> Result<(), String> {
    if released_at_its_head(&step["metadata"]) {
        return Ok(());
    }
    Err(only_the_release_door(
        car,
        step,
        "it is completed or skipped only on the release the judged release door recorded at \
         the head it was held at",
    ))
}

/// PURE: nothing brakes the step whose metadata is `md`, and it records a
/// release at the head its hold named.
fn released_at_its_head(md: &Value) -> bool {
    let release = &md[crate::car::RELEASE];
    let head = str_at(md, "/hold_sha");
    crate::stranded::marked(md, "hold").is_none()
        && !crate::car::has_operator_stop(md)
        && release["verdict"] == "release"
        && !str_at(release, "/review").is_empty()
        && !head.is_empty()
        && str_at(release, "/sha") == head
}

/// Any shape of release counts as one: a record nobody can read is not
/// leave to brake the step again.
fn records_a_release(md: &Value) -> bool {
    !md[crate::car::RELEASE].is_null()
}

/// PURE: why `key` is never a first record on a step that carries a car's
/// release: that record is immutable, and the release must clear it.
pub(crate) fn immutable_authority(car: &Value, step: &Value, key: &str) -> String {
    only_the_release_door(
        car,
        step,
        &format!("{key} is never an immutable first record there, because a release writes it"),
    )
}

/// A refusal that names the car, the rule, what still stands on the step
/// and the command that releases it (review 7837c8b1 A4), or what is true
/// instead where that command would be refused ([`what_acts_next`]).
fn only_the_release_door(car: &Value, step: &Value, rule: &str) -> String {
    let id = str_at(car, "/id");
    let branch = str_at(car, "/metadata/branch");
    let target = if branch.is_empty() { short(id) } else { branch };
    let md = &step["metadata"];
    let mut stands = Vec::new();
    if let Some(hold) = crate::stranded::marked(md, "hold") {
        stands.push(format!("its hold ({hold:?})"));
    }
    if crate::car::has_operator_stop(md) {
        stands.push("an operator's stop".to_string());
    }
    if let Some(mark) = md.get(crate::car::RELEASER) {
        stands.push(format!("a reservation for {mark}"));
    }
    let stands = if stands.is_empty() {
        "nothing holds it".to_string()
    } else {
        format!("still standing: {}", stands.join(", "))
    };
    format!(
        "car {} {target}, on its {}: {rule}; {stands}. Nothing was written. {}",
        short(id),
        step_called(Some(step)),
        what_acts_next(car, target, step),
    )
}

/// PURE: the act open on `step` as it stands. On a separate Release step
/// the review release acts only on a hold that names its head and only
/// once, so a refusal there does not send its reader to a door that will
/// refuse too (review ba62cb9c F1, backlog cb0edde1).
///
/// Nor does it where the door would refuse for what stands AROUND the step
/// (review 2e203f89 F2): an unfinished or still braked review, a review
/// that names no run, a step nobody holds. The first thing missing is
/// named instead, in the order it has to be put right.
fn what_acts_next(car: &Value, target: &str, step: &Value) -> String {
    let md = &step["metadata"];
    let held = crate::stranded::marked(md, "hold").is_some();
    let free = !held && !crate::car::has_operator_stop(md);
    let separate = step["spec_slug"] == crate::eligibility::RELEASE_STEP;
    if separate && released_at_its_head(md) {
        return "Its release stands; what is left is completing the step.".into();
    }
    if separate && free && !records_a_release(md) {
        return "Nothing holds it to release: its hold and the head that hold binds (hold_sha) \
                are laid together first, and the review release lifts them."
            .into();
    }
    if separate && (!held || records_a_release(md) || str_at(md, "/hold_sha").is_empty()) {
        return "No door releases the step as it stands (backlog 74515a2c).".into();
    }
    let command = format!(
        "Release the car with `boss release {target} --review <the reviewer's run, full id>`."
    );
    if !separate {
        return command;
    }
    match missing_before_release(car, step) {
        Some(missing) => format!("It cannot be released yet: {missing}."),
        None => format!(
            "{command} Only its holder, {}, may.",
            str_at(step, "/assignee_id")
        ),
    }
}

/// PURE: what the judged release of a held Release `step` still waits on
/// ([`judge_separate_release_source`], [`judge_separate_releaser`]).
fn missing_before_release(car: &Value, step: &Value) -> Option<String> {
    let Some(review) = review_step(car) else {
        return Some("the car's review step could not be read".into());
    };
    let status = str_at(review, "/status");
    if status != "completed" {
        return Some(format!(
            "the car's review step is {status}, and a release rests on a completed review"
        ));
    }
    let md = &review["metadata"];
    if crate::stranded::marked(md, "hold").is_some()
        || crate::car::has_operator_stop(md)
        || md.get(crate::car::RELEASER).is_some()
    {
        return Some("the car's review step still carries a hold, a stop or a reservation".into());
    }
    if completed_review_run(car).is_none() {
        return Some("the car's completed review names no dispatched run".into());
    }
    if str_at(step, "/status") != "active" || str_at(step, "/assignee_id").is_empty() {
        return Some(
            "nobody holds the step. An actor who neither edited the car last nor reviewed it \
             claims it, and only that holder releases it"
                .into(),
        );
    }
    None
}

/// [`may_release_as`] for a door that itself judges the dispatched
/// reviewer's RELEASE verdict at the held head before it writes: the
/// review release's [`judge`] and the refresh's
/// [`crate::car_refresh::kept_release`]. Only there does the verdict
/// rule's actor pass an AGENT's reservation; the caller's own verdict
/// checks still decide, and a refusal of any of them grants nothing.
/// The answer says which way the actor was admitted: a caller granted
/// [`ReleaseAuthority::VerdictRuleOverAgent`] owes the binding that
/// variant names.
pub async fn may_release_on_judged_verdict(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    by: &str,
) -> Result<ReleaseAuthority, String> {
    release_authority(reader, car, review_step(car), by, true).await
}

/// How a hold-lifting actor was admitted ([`may_release_on_judged_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseAuthority {
    /// As every write door admits it: the car is reserved for no one, or
    /// the actor is the reservation's own row or one of its aliases.
    Ordinary,
    /// The verdict rule, over a reservation naming an agent (backlog
    /// 3fa58e94). Valid only on the review run the review step names now,
    /// and only while it still names it at the write (review 68bc1cb7
    /// B1): [`judge`] refuses any other run and fences the raw
    /// `agent_run` edge it judged.
    VerdictRuleOverAgent,
}

async fn release_authority(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: Option<&Value>,
    by: &str,
    verdict_judged: bool,
) -> Result<ReleaseAuthority, String> {
    if crate::car_retire::withdrawal_recorded(car) {
        return Err("a recorded withdrawal owns this car's next step".into());
    }
    // A FOLDED CAR IS RELEASED BY NO ONE (design 2f75d67d Q1, backlog
    // 6e6ab9ac). Asked here because every hold-lifting door already asks
    // this function: the review release's judge, the step merge door
    // clearing a review step's hold, the bare `boss release`, the strike
    // release. A person is refused too — the 10-16 slip was a person's.
    crate::car_fold::refuse_release(car)?;
    actor_authority(reader, car, step, by, verdict_judged).await
}

/// May `by` undo `car`'s fold? The release door's judgement of the ACTOR
/// — an operator's stop no automation passes, a reservation only its own
/// actor or that row's aliases do — without its refusal of every folded
/// car, which is what an undo ends (backlog 6e6ab9ac, design 2f75d67d
/// Q1). It binds here because ending the fold is what makes the car
/// releasable again.
pub async fn may_unfold_as(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    by: &str,
) -> Result<(), String> {
    actor_authority(reader, car, review_step(car), by, false)
        .await
        .map(|_| ())
}

/// May `by` retire `car`, asked before the first write? A retirement ends
/// a car's fold and hold with the car, so a standing fold is no refusal
/// here as it is to [`may_release_as`]; everything else a hold's lift is
/// judged on is (backlog 36845335).
pub async fn may_retire_as(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    by: &str,
) -> Result<(), String> {
    if crate::car_retire::withdrawal_recorded(car) {
        return Err("a recorded withdrawal owns this car's next step".into());
    }
    may_unfold_as(reader, car, by).await
}

async fn actor_authority(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: Option<&Value>,
    by: &str,
    verdict_judged: bool,
) -> Result<ReleaseAuthority, String> {
    let md = step.and_then(|s| s.get("metadata")).unwrap_or(&Value::Null);
    if crate::car::has_operator_stop(md)
        && (by.starts_with("automation:") || by.starts_with("rule:"))
    {
        return Err(
            "operator_stop requires an explicit authorized release; automation cannot lift it"
                .into(),
        );
    }
    let Err(why) = may_release_by_step(car, step, by) else {
        return Ok(ReleaseAuthority::Ordinary);
    };
    let Some(reserved) = reserved_for_step(step).filter(|_| !by.trim().is_empty()) else {
        return Err(why);
    };
    let rows = reader
        .release_actor_rows()
        .await
        .map_err(|e| format!("{why} Release alias lookup refused: {e:#}"))?;
    // Aliases grant authority FROM the reserved registry row, never TO
    // a person whom an unrelated agent lists as its alias (7c5487ae F2).
    let mut owners = rows.iter().filter(|row| row["id"] == reserved);
    let owner = owners.next();
    let unique_owner = owner.is_some() && owners.next().is_none();
    // AN AGENT'S RESERVATION DOES NOT STOP THE VERDICT RULE (backlog
    // 3fa58e94, David's decision_20261205T001118Z on it): a RELEASE
    // verdict at the car's head, from the reviewer its step was
    // dispatched to, is released by machinery, not by the agent the car
    // was reserved for. Measured 2026-12-04: b13b8de9 and bab5a69c, both
    // reserved for agent-codex, stood RELEASE at their heads for 11 and
    // 21 days. Only the verdict rule's actor is admitted, and only over a
    // reservation that names exactly one row of the agents registry (an
    // agent); a person's reservation (an id the registry does not list)
    // still binds the rule. Admitted only where the caller judges that
    // verdict itself (`verdict_judged`): an ordinary review-step write
    // judges none, so there the reservation binds the rule as it binds
    // everyone (review f1a05d87).
    if verdict_judged && unique_owner && by.trim() == RELEASE_VERDICT_RULE_ACTOR {
        return Ok(ReleaseAuthority::VerdictRuleOverAgent);
    }
    let canonical = crate::agents::identity::canonical_actor(&rows, by.trim())
        .map_err(|e| format!("{why} Release alias lookup refused: {e:#}"))?;
    if unique_owner && canonical == reserved {
        Ok(ReleaseAuthority::Ordinary)
    } else {
        Err(why)
    }
}

/// PURE: the raw `agent_run` edge of `car`'s review step, when it names
/// `review` — the binding [`ReleaseAuthority::VerdictRuleOverAgent`] owes
/// (review 68bc1cb7 B1 on backlog 3fa58e94). The dispatcher compares its
/// verdict's run to this edge on its own read, but the door reads the car
/// again, and neither the vouch nor the write fence compared the two: a
/// review claim that moved in between let the record say the rule lifted
/// an agent's reservation on a verdict the step no longer names, with the
/// new review still outstanding. The edge is returned as stored, so the
/// write's fence compares exactly what was judged.
fn rule_names_the_run(car: &Value, review: &str) -> Result<Value, String> {
    let named = dispatched_reviewer(car).map(str::trim);
    if named.is_some_and(|run| run.eq_ignore_ascii_case(review)) {
        return Ok(review_step(car)
            .and_then(|s| s.pointer("/metadata/agent_run"))
            .cloned()
            .unwrap_or(Value::Null));
    }
    Err(format!(
        "car {} is reserved for {}, and the verdict rule passes that reservation only on the \
         review run its review step names: the step names run {}, and this release rests on \
         run {} (review 68bc1cb7 B1). Nothing was written. A review claimed again is judged \
         on its own verdict.",
        short(str_at(car, "/id")),
        reserved_for(car).unwrap_or("an agent"),
        named.map(short).unwrap_or("(none)"),
        short(review),
    ))
}

/// The recorded actor of the dispatcher rule that releases a held car on
/// its dispatched reviewer's verdict
/// (`infra/dispatcher/rules/release-a-held-car-on-its-reviewer-verdict.toml`):
/// the door stamps `User::ambient_actor`, `automation:rule:<name>`.
pub const RELEASE_VERDICT_RULE_ACTOR: &str =
    "automation:rule:release-a-held-car-on-its-reviewer-verdict";

/// The release record on the review step (`crate::car::RELEASE`).
pub fn release_record(sha: &str, review: &str, by: &str, at: &str, main_sha: &str) -> Value {
    json!({
        "sha": sha,
        "review": review,
        "verdict": RELEASE,
        "by": by,
        "at": at,
        "main_sha": main_sha,
    })
}

/// One model line: what was declared and what ran, and whether they
/// differ. Exact equality of the rate card's spellings, with no alias
/// table (backlog ad82090a).
pub fn model_line(declared: &str, observed: Option<&str>, why: Option<&str>) -> String {
    match observed {
        Some(o) if o == declared => format!("declared {declared}, observed {o}"),
        Some(o) => format!("declared {declared}, observed {o} — they DIFFER"),
        None => format!(
            "declared {declared}, observed unknown ({})",
            why.unwrap_or("the transcript was not read")
        ),
    }
}

/// What the launcher recorded on `run`: the immutable first record under
/// [`LAUNCHED_MODEL_KEY`] on its Building step, read from storage through
/// `reader` — the stored receipt, never the step's metadata, which is a
/// projection of it. `Ok(None)` is a run no launcher recorded a model on;
/// `Err` says why the record could not be read, or why a record there
/// cannot be a launch (its step does not declare the key as written
/// before the claim, [`crate::records_before_claim`]), and is never
/// absence.
pub async fn launch_record(
    reader: &impl ExecutorRecordReader,
    run: &Value,
) -> Result<Option<crate::first_record::FirstRecord>, String> {
    let building = steps(run)
        .into_iter()
        .find(|step| step["spec_slug"] == BUILDING_SLUG)
        .ok_or("the run has no building step, where a launcher records the model it started")?;
    // ONLY WHERE THE DOOR COULD REFUSE THE RUN'S OWN (review fd7f1030 F1).
    // A launcher and the run it started sign as the same agent; what tells
    // their writes apart is that the launcher's lands before the claim.
    // The first-record door holds that only on a step whose protocol
    // declares the key `records_before_claim`, so a record on any other
    // Building step — a run admitted under an older agent-run version —
    // may be the run describing itself after its claim, and is no launch.
    if !crate::records_before_claim::declares(
        building.get("metadata").unwrap_or(&Value::Null),
        LAUNCHED_MODEL_KEY,
    ) {
        return Err(format!(
            "this run's building step does not declare {LAUNCHED_MODEL_KEY} in {}, so nothing \
             refused a record written after its claim — it was admitted under an agent-run \
             version older than backlog e6b05dd6's",
            crate::records_before_claim::KEY
        ));
    }
    // ...AND ONLY WHERE A CLAIM CLOSED IT (third review 85c11887 N2). The
    // declaration says the door SHOULD refuse a post-claim record; the
    // mark says a claim ran that made it refuse. Without the mark the run
    // was never claimed, or was claimed by a jobs API older than the mark
    // (a declaring agent-run version published before that image), and
    // nothing refused a record the run wrote itself. Both orders of
    // deploy then read unknown, never a believed launch.
    if building["metadata"]
        .get(crate::records_before_claim::CLAIMED_KEY)
        .is_none()
    {
        return Err(format!(
            "this run's building step carries no {}: no claim closed its before-claim records, \
             so nothing refused a {LAUNCHED_MODEL_KEY} written after the run began",
            crate::records_before_claim::CLAIMED_KEY
        ));
    }
    let job: uuid::Uuid = str_at(run, "/id")
        .parse()
        .map_err(|_| "the run's id is not a uuid".to_string())?;
    let step: uuid::Uuid = str_at(building, "/id")
        .parse()
        .map_err(|_| "the run's building step id is not a uuid".to_string())?;
    let record = reader
        .executor_original(job, step, LAUNCHED_MODEL_KEY)
        .await
        .map_err(|e| format!("the launch record could not be read: {e:#}"))?;
    if let Some(r) = &record {
        immutable_record_resource(r, job, step, LAUNCHED_MODEL_KEY).map_err(|e| e.to_string())?;
    }
    Ok(record)
}

/// PURE: which model the review run DECLARED, which its LAUNCHER started
/// it on, and which its own report OBSERVED, as `{declared, launched,
/// launched_by, observed, matches, cross_check, says}`. The release
/// records this beside the verdict it releases on (backlog ad82090a),
/// and the yard shows `says` and `matches`.
///
/// WHY. Two reviews released cars on a declared `opus-5[1m]` that never
/// ran (runs 81840889, 0cfcae19; train #931 cancelled before merge).
///
/// ONLY THE LAUNCHER'S RECORD COUNTS (backlog e6b05dd6, David on design
/// fb9ba887 D2, 2026-10-09). `matches` compares the declaration with
/// `launch`, the first record the launcher wrote before the run could
/// act ([`launch_record`]). It used to compare it with
/// `metadata.model_observed`, which the run's own `--report` writes from
/// a transcript found on its own host: the agent describing itself, so
/// a refusal built on it would add friction without adding trust (D1).
/// The observation is now a CROSS-CHECK: `cross_check` says whether the
/// transcript agrees with the launch, and never moves `matches`.
///
/// EXACT EQUALITY, NO ALIAS TABLE (backlog ad82090a, decision 2). A
/// launch that handed the harness a name the rate card does not price —
/// Claude Code's `opus`, which that harness resolves to a model itself —
/// did not pin a model, so `matches` is `null`, never `true` and never
/// `false`: unknown is never a match. So is a missing or unread record.
///
/// RECORDED, NOT REFUSED. D1 stays record-only until David decides it
/// again on this record.
pub fn reviewer_model(
    run: &Value,
    launch: &Result<Option<crate::first_record::FirstRecord>, String>,
) -> Value {
    let declared = Some(str_at(run, "/metadata/model")).filter(|s| !s.is_empty());
    let record = launch.as_ref().ok().and_then(Option::as_ref);
    let launched = record
        .and_then(|r| r.value.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pinned = launched.filter(|l| crate::agent_spec::known_models().iter().any(|m| m == l));
    let report = run.pointer(&format!("/metadata/{MODEL_OBSERVED_KEY}"));
    let observed = report
        .and_then(|r| r.get("observed"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let matches = declared.zip(pinned).map(|(d, l)| d == l);
    let cross_check = pinned.zip(observed).map(|(l, o)| l == o);
    let d = declared.unwrap_or("nothing");
    let launch_part = match (launch, record, pinned) {
        (_, Some(_), Some(l)) if matches == Some(false) => {
            format!("declared {d}, launched {l} — they DIFFER")
        }
        (_, Some(_), Some(l)) => format!("declared {d}, launched {l}"),
        (_, Some(r), None) => {
            let who = r
                .value
                .get("harness")
                .and_then(Value::as_str)
                .unwrap_or("the harness");
            match launched {
                Some(l) => format!(
                    "declared {d}, launch pinned no model ({who} was handed `{l}`, which the \
                     rate card does not price, so it chose the model itself)"
                ),
                None => format!(
                    "declared {d}, launch pinned no model ({who} was handed none, so it chose \
                     one itself)"
                ),
            }
        }
        (Ok(_), None, _) => format!(
            "declared {d}, launched unknown (no launcher recorded a model on this run: it was \
             started before backlog e6b05dd6, or by a hand no launcher saw)"
        ),
        (Err(why), None, _) => format!("declared {d}, launched unknown ({why})"),
    };
    let observed_part = match (observed, cross_check, report) {
        (Some(o), Some(false), _) => {
            format!("observed {o} — the transcript DIFFERS from the launch")
        }
        (Some(o), _, _) => format!("observed {o}"),
        (None, _, None) => "observed unknown (the run has not reported)".to_string(),
        (None, _, Some(_)) => {
            "observed unknown (its report read no model from the transcript)".to_string()
        }
    };
    json!({
        "declared": declared,
        "launched": launched,
        "launched_by": record.map(|r| r.actor.to_string()),
        "observed": observed,
        "matches": matches,
        "cross_check": cross_check,
        "says": format!("{launch_part}; {observed_part}"),
    })
}

/// The reviewer's [`SAFE_LINE_PREFIX`] line, read from its findings. The
/// first such line wins. `None` when the review wrote none. Shown, never
/// judged.
pub fn safe_line(run: &Value) -> Option<String> {
    run.pointer(&format!("/metadata/{REVIEW_KEY}/findings"))
        .and_then(Value::as_str)?
        .lines()
        .map(str::trim)
        .map(|l| l.trim_start_matches(['*', '#', '-', '>', ' ']))
        .find(|l| l.starts_with(SAFE_LINE_PREFIX))
        // Bold markers are the report's markdown, not the reviewer's words.
        .map(|l| l.replace("**", ""))
}

/// What a release request asks: the review it rests on and the shell it
/// came from. `by` and `at` are never part of it; the door stamps them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAsk {
    /// The reviewer's agent-run, as a full id.
    pub review: String,
    /// The hold the asker judged, as it read the car ([`JudgedHold::of`]).
    /// REQUIRED: the door lifts only this hold, and refuses a car that
    /// carries another (review 792b871a N1, [`judged_hold_stands`]).
    pub hold: JudgedHold,
    /// The car head the release is given at, read by the caller from the
    /// forge. When it is absent, the head the hold was placed at
    /// (`hold_sha`) is used.
    #[serde(default)]
    pub head: Option<String>,
    /// The main the release was given against: a record only.
    #[serde(default)]
    pub main_sha: Option<String>,
    /// The run the releasing shell is (`BOSS_AGENT_RUN`), when it is one.
    /// The car's builder run is refused.
    #[serde(default)]
    pub run: Option<String>,
    /// The releasing shell is an agent's (`CLAUDECODE` set). Recorded,
    /// never trusted (review 5aa91689 B1).
    #[serde(default)]
    pub agent_shell: bool,
}

/// THE HOLD A RELEASE WAS ASKED ABOUT (review 792b871a N1). Every asker
/// judges a car as it READ it — the release rule judges when the hold
/// was placed against the verdict, the yard shows the row a person
/// clicks, `boss release` reads the packet — and the door reads the car
/// again when the POST arrives. A `boss hold` landing in between keeps
/// `hold_sha` (a hand hold over a review hold is still a review hold),
/// so a door asked with the review alone judged the NEW hold good on the
/// OLD verdict and lifted it. The ask now names the hold it judged, and
/// the door lifts that hold or nothing.
///
/// `reason` is the hold as every reader shows it
/// ([`crate::stranded::marked`]: trimmed, a bare `true` read "no
/// reason recorded"), and `None` when the asker read no hold; `sha` is
/// the head it was placed at ([`hold_sha`]). A hold rewritten with the
/// same text at the same head is the same hold to the record — the
/// release rule's own placement read says so too — so it is not refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgedHold {
    pub reason: Option<String>,
    pub sha: Option<String>,
}

impl JudgedHold {
    /// The hold the door can act on. Pinned legacy cars still carry it on
    /// Review. Once the separate phase owns it, the ask reads Release.
    pub fn of(car: &Value) -> Self {
        let md = release_authority_step(car)
            .and_then(|s| s.get("metadata"))
            .unwrap_or(&Value::Null);
        Self {
            reason: crate::stranded::marked(md, "hold"),
            sha: md
                .get(crate::car::HOLD_SHA)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|head| !head.is_empty())
                .map(str::to_owned),
        }
    }

    fn normal(&self) -> (Option<&str>, Option<&str>) {
        (normal(&self.reason), normal(&self.sha))
    }
}

/// A judged-hold field as compared: trimmed, and empty read as none.
fn normal(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// PURE: refuse unless the hold `car` carries now is the hold the asker
/// judged ([`JudgedHold`], review 792b871a N1). Nothing is written on a
/// refusal; the road is to judge the car as it stands and ask again.
pub fn judged_hold_stands(car: &Value, asked: &JudgedHold) -> Result<(), String> {
    let now = JudgedHold::of(car);
    if now.normal() == asked.normal() {
        return Ok(());
    }
    let say = |h: &JudgedHold| match h.normal() {
        (None, _) => "no hold".to_string(),
        (Some(r), None) => format!("the hold {r:?} at no head"),
        (Some(r), Some(sha)) => format!("the hold {r:?} at {}", short(sha)),
    };
    let step = if separate_release_step(car).is_some() {
        "release"
    } else {
        "review"
    };
    Err(format!(
        "car {}'s {step} step carries {} now, and this release was asked about {} — the hold \
         changed after the asker read the car, so the verdict it rests on never judged what \
         holds the car now (review 792b871a N1). Nothing was written. Read the car again and \
         judge the hold it carries.",
        short(str_at(car, "/id")),
        say(&now),
        say(asked),
    ))
}

/// A release the rule grants: the exact step it is written on, and the
/// one merge body that writes the record and lifts the hold in one act.
/// `expect` is the review step's `hold` and `hold_sha` exactly as the
/// judge read them: the write lands only while the row still carries
/// them, judged under the row's lock, so a hold written between the
/// door's read and its write is not lifted either.
#[derive(Debug, Clone, PartialEq)]
pub struct Granted {
    pub step_id: String,
    pub head: String,
    pub record: Value,
    pub patch: Value,
    pub expect: Value,
}

/// Require the pinned Release declaration and its materialized row to
/// agree about both judges that keep release authority independent.
async fn separate_release_independence(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: &Value,
) -> Result<()> {
    let protocol = pinned_source_protocol(reader, car).await?;
    let release = steps(&protocol)
        .into_iter()
        .find(|spec| spec["title"] == crate::eligibility::RELEASE_STEP);
    let both_predicates = |declared: &Value| {
        ["not-latest-editor", "not-the-reviewer"]
            .into_iter()
            .all(|rule| {
                declared
                    .as_array()
                    .is_some_and(|rules| rules.iter().any(|r| r == rule))
            })
    };
    anyhow::ensure!(
        car["kind"] == "ship-a-change"
            && release.is_some_and(|spec| both_predicates(&spec["eligibility"]))
            && both_predicates(&step["metadata"][crate::eligibility::WORKFLOW_KEY]),
        "the pinned release step must declare both independence rules"
    );
    Ok(())
}

/// Paired write values for the station's Review-to-Release transition.
/// These are full metadata snapshots for the two rows under the writer's
/// lock, never standalone PATCH bodies.
#[derive(Debug)]
pub struct ReviewTransferWrites {
    pub review_metadata: Value,
    pub release_metadata: Value,
}

/// A transfer judged on the recorded car and dispatched reviewer. The
/// writer must compare both snapshots under its lock and commit both
/// steps together. No separate write may move or lift a brake.
#[derive(Debug)]
pub struct ReviewTransfer<'a> {
    car: &'a Value,
    run: &'a Value,
    builder: BuilderActor,
    recorded_at: Option<crate::review_findings::When>,
    writes: ReviewTransferWrites,
}

pub mod transfer_write;

impl ReviewTransfer<'_> {
    /// Revalidate the pinned workflow, car state, both phase rows and
    /// verdict together, including the head and the reserved actor.
    pub fn writes_if_current(
        &self,
        car: &Value,
        run: &Value,
    ) -> Result<&ReviewTransferWrites, String> {
        if self.car != car || self.run != run {
            return Err("the car or review verdict changed while preparing the transfer".into());
        }
        Ok(&self.writes)
    }
}

/// Prepare e35dc601 Q1 on an exact-head RELEASE by the still-dispatched,
/// eligible reviewer. Transfer carries the live brakes. The separate
/// release door still decides whether anyone may lift them.
pub async fn prepare_review_transfer<'a>(
    reader: &impl ExecutorRecordReader,
    car: &'a Value,
    run: &'a Value,
) -> Result<ReviewTransfer<'a>, String> {
    prepare_transfer(reader, car, run)
        .await
        .map_err(|error| format!("{error:#}"))
}

async fn prepare_transfer<'a>(
    reader: &impl ExecutorRecordReader,
    car: &'a Value,
    run: &'a Value,
) -> Result<ReviewTransfer<'a>> {
    let review = held_review(car).context("the car has no open review hold")?;
    let release = separate_release_step(car).context("the car has no separate release step")?;
    anyhow::ensure!(
        car["status"] == "open"
            && crate::car::is_parked(car)
            && crate::dock_red::regate_red(&car["metadata"]).is_none(),
        "the car must still be open on the dock without a red re-gate"
    );
    crate::car_fold::refuse_release(car).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        review["spec_slug"] == crate::car::REVIEW_SLUG
            && review["status"] == "active"
            && release["status"] == "pending"
            && release["assignee_id"].is_null(),
        "the transfer requires active Review and unassigned pending Release"
    );
    separate_release_independence(reader, car, release).await?;

    let run_id = str_at(run, "/id");
    anyhow::ensure!(
        looks_like_uuid(run_id)
            && dispatched_reviewer(car) == Some(run_id)
            && run["metadata"]["packet"] == car["id"]
            && run["metadata"]["step"] == crate::car::REVIEW_SLUG
            && car["partition"] == run["partition"],
        "the transfer requires the dispatched run of this car's review"
    );
    let head = hold_sha(car)
        .filter(|head| full_head(head))
        .context("the review hold has no full bound head")?;
    // An unread newer receipt cannot send us back to the initial green.
    let receipt = match car.pointer("/metadata/regate_receipt") {
        Some(receipt) if !receipt.is_null() => crate::car::parse_receipt(receipt),
        _ => crate::car::select_receipt(car),
    }
    .context("the car's current gate receipt is unread")?;
    anyhow::ensure!(
        receipt["verdict"] == "green" && receipt["head"] == head,
        "the review hold must be bound to the car's current green head"
    );
    let eligibility = read_executor_eligibility(reader, run, car, head).await?;
    anyhow::ensure!(
        eligibility.builder.actor.is_some(),
        "the car's latest editor is unread"
    );
    vouches_with_executor(run, car, head, &eligibility).map_err(anyhow::Error::msg)?;

    let mut review_metadata = review["metadata"]
        .as_object()
        .context("review metadata is unread")?
        .clone();
    let mut release_metadata = release["metadata"]
        .as_object()
        .context("release metadata is unread")?
        .clone();
    let live_keys = ["hold", crate::car::OPERATOR_STOP, crate::car::RELEASER];
    anyhow::ensure!(
        !review_metadata.contains_key(crate::car::RELEASE)
            && live_keys
                .into_iter()
                .chain([crate::car::HOLD_SHA, crate::car::RELEASE, "agent_run"])
                .all(|key| !release_metadata.contains_key(key)),
        "one of the phase rows already carries release authority or evidence"
    );
    for key in live_keys {
        if let Some(value) = review_metadata.remove(key) {
            release_metadata.insert(key.into(), value);
        }
    }
    // Review keeps its historical head and run as the Release judge's
    // source. Release owns the current binding and live brakes.
    release_metadata.insert(crate::car::HOLD_SHA.into(), json!(head));
    let recorded_at = eligibility
        .original_verdict()
        .map(|record| record.recorded_at);
    Ok(ReviewTransfer {
        car,
        run,
        builder: eligibility.builder,
        recorded_at,
        writes: ReviewTransferWrites {
            review_metadata: Value::Object(review_metadata),
            release_metadata: Value::Object(release_metadata),
        },
    })
}

async fn judge_separate_release_source(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: &Value,
    run: &Value,
    review: &str,
) -> Result<()> {
    anyhow::ensure!(
        car["status"] == "open"
            && crate::car::aboard(str_at(car, "/kind"), &car["metadata"]).is_none(),
        "the car must still be open and unboarded to record a separate release"
    );
    separate_release_independence(reader, car, step).await?;
    let held = crate::stranded::marked(&step["metadata"], "hold").is_some();
    if !held {
        // A second ask is answered as one, not as a step nobody held
        // (review cb7b2fa7 F4).
        let head = str_at(step, "/metadata/hold_sha");
        released_already(car, step, head, review).map_err(|why| anyhow::anyhow!(why))?;
    }
    anyhow::ensure!(
        held && str_at(step, "/status") == "active",
        "car {}: its release step must be active and held before it can record a release; it \
         reads {} and {}",
        short(str_at(car, "/id")),
        str_at(step, "/status"),
        if held { "held" } else { "not held" }
    );
    anyhow::ensure!(
        completed_review_run(car).is_some_and(|id| id.eq_ignore_ascii_case(review))
            && str_at(run, "/id").eq_ignore_ascii_case(review)
            && str_at(run, "/metadata/packet") == str_at(car, "/id")
            && str_at(run, "/metadata/step") == crate::car::REVIEW_SLUG,
        "the release must rest on the dispatched run of the car's completed review"
    );
    let review_md = &review_step(car).context("the completed review disappeared")?["metadata"];
    anyhow::ensure!(
        crate::stranded::marked(review_md, "hold").is_none()
            && !crate::car::has_operator_stop(review_md)
            && review_md.get(crate::car::RELEASER).is_none(),
        "review still owns a hold, stop, or reservation; transfer its authority before release"
    );
    Ok(())
}

async fn judge_separate_releaser(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    step: &Value,
    editor: &BuilderActor,
    by: &str,
    head: &str,
    review: &str,
) -> Result<()> {
    use crate::agents::identity::canonical_actor;

    let rows = reader.release_actor_rows().await?;
    let holder = str_at(step, "/assignee_id");
    anyhow::ensure!(
        !holder.is_empty()
            && !by.trim().is_empty()
            && canonical_actor(&rows, holder)? == canonical_actor(&rows, by.trim())?,
        "only the current holder of the separate release step may release"
    );
    anyhow::ensure!(
        editor.actor.is_some() && !editor.ties(by),
        "the latest editor must be known and independent of the releaser"
    );
    let history = reader.review_runs(str_at(car, "/id")).await?;
    let reviewers = reviewers_at_held_head(reader, car, head, &history).await?;
    anyhow::ensure!(
        reviewers
            .iter()
            .any(|candidate| candidate.run.eq_ignore_ascii_case(review)),
        "the completed review has no readable author at the held head"
    );
    let actor = BuilderActor::of(by, &rows);
    anyhow::ensure!(
        !reviewers.iter().any(|reviewer| actor.ties(&reviewer.actor)),
        "the release step's holder cannot be a reviewer whose passing verdict applies"
    );
    Ok(())
}

/// THE RULE, as the door asks it: may `ask` release `car` on `run`'s
/// review, and what is written if so. Every refusal is the whole
/// sentence a reader needs. The checks run in the CLI's order: the step
/// is open, the shell is not the builder, the actor honors a named
/// reservation ([`may_release_by`]), there is a head, no release is
/// recorded at it already, the executor is eligible, and the review
/// vouches.
pub async fn judge(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    run: &Value,
    ask: &ReleaseAsk,
    by: &str,
    at: &str,
) -> Result<Granted, String> {
    let review = ask.review.trim();
    if !looks_like_uuid(review) {
        return Err(format!(
            "--review {review:?} is not a full run id — the record carries the id that was \
             checked, never the characters that were typed"
        ));
    }
    let separate = separate_release_step(car);
    let judged_hold = JudgedHold::of(car);
    let step = if let Some(step) = separate {
        judge_separate_release_source(reader, car, step, run, review)
            .await
            .map_err(|error| format!("{error:#}"))?;
        step
    } else {
        holdable(car)?
    };
    may_release_identity(car, ask.run.as_deref())?;
    // The judge grants nothing unless the dispatched review vouches for
    // the head below, so the verdict rule may pass an agent's reservation
    // — on the run the review step names, fenced at the write.
    let named_run = match release_authority(reader, car, Some(step), by, separate.is_none()).await?
    {
        ReleaseAuthority::Ordinary => None,
        ReleaseAuthority::VerdictRuleOverAgent => Some(rule_names_the_run(car, review)?),
    };
    let head = ask
        .head
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or(judged_hold.sha.as_deref())
        .ok_or_else(|| unbound(car, step))?
        .to_string();
    released_already(car, step, &head, review)?;
    judged_hold_stands(car, &ask.hold)?;
    if separate.is_some() && judged_hold.sha.as_deref() != Some(head.as_str()) {
        return Err("the separate release must name the head its hold records".into());
    }
    // A REVIEW SURVIVES THE GATE'S OWN CLEAN REBASE (backlog aedf1a8d).
    // When the car's replay records name one ordered patch-id list at the
    // head the review read and at this head, every head-bound check of
    // the REVIEW — its executor claim, its verdict, its frozen source —
    // is asked at the head it read, and the release is recorded at this
    // head naming both. Anything else is judged at this head, and refused
    // there in today's words. The carry is tentative until the conductor
    // independently proves the replay's content before admitting the
    // car (`review_carry`'s header).
    let read = str_at(run, &format!("/metadata/{REVIEW_KEY}/reviewed_sha"));
    let carry = crate::review_carry::carried(car, read, &head);
    let vouched = carry.as_ref().map_or(head.as_str(), |c| c.from.as_str());
    let executor = read_executor_eligibility(reader, run, car, vouched)
        .await
        .map_err(|e| format!("pinned executor eligibility refused: {e:#}"))?;
    vouches_with_executor(run, car, vouched, &executor)?;
    if let Some(step) = separate {
        judge_separate_releaser(reader, car, step, &executor.builder, by, &head, review)
            .await
            .map_err(|error| format!("{error:#}"))?;
    }
    let source = crate::release_window::judge_source_window(reader, car, run, vouched, at).await?;
    // A machine-gate enforce flip is judged on a window receipt bound to
    // one exact head; a carried review does not stretch it to another.
    if carry.is_some() && source.get("machine_gate_window").is_some() {
        return Err(format!(
            "run {} reviewed {}, and the car's head is {} — a review of another head is no \
             review of this one (a machine-gate enforce flip is not carried across a rebase, \
             backlog aedf1a8d)",
            short(str_at(run, "/id")),
            short(read),
            short(&head)
        ));
    }
    judge_prior_findings(
        reader,
        car,
        str_at(run, "/id"),
        &run["metadata"][REVIEW_KEY],
        &executor.builder,
        executor.original_verdict().map(|record| record.recorded_at),
    )
    .await
    .map_err(|e| format!("{e:#}"))?;
    let main = ask
        .main_sha
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let mut rec = release_record(&head, review, by, at, main.unwrap_or_default());
    if main.is_none() {
        rec["main_sha"] = Value::Null;
    }
    if let Some(binding) = executor.record_binding() {
        rec["executor_binding"] = binding;
    }
    rec["review_source"] = source;
    // Both heads and the list that carried the review, in the shape the
    // dock's carried release already has: `sha` is the head released,
    // `reviewed_sha` the head read, and the conductor proves the pair.
    if let Some(carry) = &carry {
        rec["reviewed_sha"] = json!(carry.from);
        rec["carried"] = carry.record();
    }
    rec[REVIEWER_MODEL_KEY] = reviewer_model(run, &launch_record(reader, run).await);
    if let Some(r) = ask.run.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        rec["run"] = json!(r);
    }
    rec["agent_shell"] = json!(ask.agent_shell);
    let patch = json!({ "hold": Value::Null, crate::car::OPERATOR_STOP: Value::Null, crate::car::RELEASE: rec.clone() });
    let mut expect = step_release_expectation(Some(step));
    if separate.is_some() {
        expect.insert(
            crate::car::RELEASE.into(),
            step["metadata"][crate::car::RELEASE].clone(),
        );
    }
    if let Some(edge) = named_run {
        // The raw edge the rule's authority was judged on, compared under
        // the write's row lock as the same-head refresh compares it
        // (`car_refresh::kept_release`).
        expect.insert("agent_run".into(), edge);
    }
    let expect = Value::Object(expect);
    Ok(Granted {
        step_id: str_at(step, "/id").to_string(),
        head,
        record: rec,
        patch,
        expect,
    })
}

/// The raw authority every hold-clearing write compares under the row lock.
///
/// [`crate::car_fold::FOLDED_INTO`] is one of its keys (review e1dfd7f8
/// P1, backlog 6e6ab9ac): a release judged on a review step that carried
/// no fold, landing after a fold did, is refused at its write — the door's
/// [`may_release_as`] could not refuse it, because the fold was not there
/// when it looked. The fold judges its own write on the same keys, so the
/// two cannot pass each other in either order.
pub fn release_write_expectation(car: &Value) -> serde_json::Map<String, Value> {
    step_release_expectation(review_step(car))
}

pub(crate) fn step_release_expectation(step: Option<&Value>) -> serde_json::Map<String, Value> {
    let md = step.and_then(|s| s.get("metadata")).unwrap_or(&Value::Null);
    [
        "hold",
        crate::car::HOLD_SHA,
        crate::car::RELEASER,
        crate::car::OPERATOR_STOP,
        crate::car_fold::FOLDED_INTO,
    ]
    .into_iter()
    .map(|key| (key.to_string(), md.get(key).cloned().unwrap_or(Value::Null)))
    .collect()
}

/// PURE: why a request that names no head is refused when the hold
/// records none either. A hold written after a release is judged at no
/// head, because its writer deletes the `hold_sha` that release lifted
/// ([`crate::car::hold_body`], backlog 6c463c66). It is not a review's
/// hold, so this refusal names the bare road that lifts it, the same
/// road [`released_already`] names to the CLI at the forge head. A step
/// with no release keeps the old answer: read the head from the forge.
fn unbound(car: &Value, step: &Value) -> String {
    let id = str_at(car, "/id");
    let md = step.get("metadata").unwrap_or(&Value::Null);
    let release = md.get(crate::car::RELEASE).filter(|r| r.is_object());
    let (Some(release), Some(hold)) = (release, crate::stranded::marked(md, "hold")) else {
        return format!(
            "car {} records no head its hold was judged at (hold_sha), and the request named \
             none — release it with boss release, which reads the forge",
            short(id)
        );
    };
    let branch = str_at(car, "/metadata/branch");
    let target = if branch.is_empty() { short(id) } else { branch };
    format!(
        "car {} {target}: the hold it carries now ({hold:?}) was placed after its release at {} \
         (on review {}, by {}, at {}) and was judged at no head, so it is not a review's to lift \
         (backlog 6c463c66). Nothing was written. Once that hold's reason is answered, lift it \
         with a bare `boss release {target}`: the conductor boards the car on the release it \
         already has, or holds it again for a review if its head has moved. A car that must \
         change is rebuilt, re-gated and its new head reviewed.",
        short(id),
        short(str_at(release, "/sha")),
        short(str_at(release, "/review")),
        str_at(release, "/by"),
        str_at(release, "/at"),
    )
}

/// PURE: a review releases a car ONCE at a head (review 4822764d B1). When
/// the review step already records a release at `head`, whatever holds
/// the car now was placed AFTER that release: the conductor's red-train
/// hold and a hand `boss hold` write `hold` alone and leave the old
/// `release`, `hold_sha` and `agent_run` in place. The review never
/// judged that hold, so naming it again would lift the hold "on review R"
/// and record a provenance R never gave. Measured by the reviewer: a
/// red-train hold over a release at the same sha read releasable, and
/// Release-all would have lifted it in bulk.
///
/// The road is the bare release, which clears the marker and leaves the
/// release it already has; the conductor then boards the car on that
/// release (`Dock::Check`) or holds it again if the head moved. A re-review
/// at a NEW head is untouched: the conductor's re-hold writes the new
/// head as `hold_sha`, which no earlier release names. Why a stale release
/// survives on the step at all is backlog 6c463c66, not this rule.
///
/// A CARRIED release counts at the head its review READ as well
/// (`reviewed_sha`, backlog 6c463c66). The dock's replay moves a
/// release to the new head (H2) and leaves `hold_sha` at H1, so a hold
/// written over it the old way, `hold` alone, was judged at H1. That
/// missed this rule and was granted on the same review, which vouches at
/// H1: measured by test, a red-train hold read releasable in the yard.
/// The writer now deletes that `hold_sha`; this covers steps written
/// before it did.
///
/// Only the SAME review is refused (re-review 6c1788dc B2). When the
/// conductor's own boarding check fails at the head the release names, it
/// holds the car at that head and asks for "boss review, then boss release
/// --review"; a fresh review, dispatched with that hold in view, is a new
/// judgement and is granted. Refusing it too left no road but a rebuild:
/// the bare release sent the car back into the check that had just failed.
fn released_already(car: &Value, step: &Value, head: &str, review: &str) -> Result<(), String> {
    let md = step.get("metadata").unwrap_or(&Value::Null);
    let Some(release) = md.get(crate::car::RELEASE).filter(|r| r.is_object()) else {
        return Ok(());
    };
    if !release_record_spent_at(release, head, review) {
        return Ok(());
    }
    let at = str_at(release, "/sha");
    let id = str_at(car, "/id");
    let branch = str_at(car, "/metadata/branch");
    let target = if branch.is_empty() { short(id) } else { branch };
    let on = step_called(Some(step));
    let Some(hold) = crate::stranded::marked(md, "hold") else {
        // N2 (re-review 6c1788dc): no hold remains, so name none.
        return Err(format!(
            "car {} {target}: already released at {} on review {}; nothing to do (by {}, at \
             {}). Nothing was written.",
            short(id),
            short(at),
            short(review),
            str_at(release, "/by"),
            str_at(release, "/at"),
        ));
    };
    Err(format!(
        "car {} {target}: its {on} already records a release at {} (on review {}, by \
         {}, at {}), so the hold it carries now ({hold:?}) was placed after that release, and \
         it is not this review's to lift — a review releases a car once at a head, and it never \
         judged what held the car again (review 4822764d B1). Nothing was written. Once that \
         hold's reason is answered, lift it with a bare `boss release {target}`: the conductor \
         boards the car on the release it already has. A car that must change is rebuilt, \
         re-gated and its new head reviewed.",
        short(id),
        short(at),
        short(review),
        str_at(release, "/by"),
        str_at(release, "/at"),
    ))
}

/// What a held car's release rests on, for the yard's row: the review,
/// its verdict, the head it read against the head the hold was placed
/// at, the reviewer's SAFE line, the models, and the door's own answer.
/// `releasable` comes from [`judge`] itself, asked as a person with no
/// run. The row explains the judge's refusal with the work the car is
/// owed when an older CHANGES verdict is the reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// The reviewer's agent-run the release would name: the run the
    /// review step was dispatched to.
    pub review: Option<String>,
    pub verdict: Option<String>,
    pub reviewed_sha: Option<String>,
    /// The head the hold was placed at (`hold_sha`).
    pub head: Option<String>,
    /// `reviewed_sha == head`, when both are known.
    pub head_matches: Option<bool>,
    /// Does that run's verdict decide this car at the held head
    /// ([`decided_at`])? `verdict` says which way. False on an older
    /// payload (backlog ee9a627a).
    #[serde(default)]
    pub verdict_stands: bool,
    /// The actor the release is reserved for ([`reserved_for`]), `None`
    /// when it is reserved for no one.
    #[serde(default)]
    pub releaser: Option<String>,
    pub safe_line: Option<String>,
    pub reviewer_model: Value,
    /// The door would grant a release asked now.
    pub releasable: bool,
    /// Why it would not, including advice when an older CHANGES verdict
    /// calls for a new review.
    pub refusal: Option<String>,
}

/// [`Decision`] for `car`. `run` is the packet of the car's reviewer of
/// record ([`reviewer_of_record`]), read by the caller, or `Err` with why it
/// could not be read. A run only its step release still names releases
/// nothing here: it says which verdict was detached (backlog d13c6642).
pub async fn decision(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    run: Result<&Value, String>,
    at: &str,
) -> Decision {
    decision_for(reader, car, run, "", at).await
}

/// The same judgement for the actual signed-in viewer of the yard.
pub async fn decision_for(
    reader: &impl ExecutorRecordReader,
    car: &Value,
    run: Result<&Value, String>,
    by: &str,
    at: &str,
) -> Decision {
    let review = dispatched_reviewer(car).map(str::to_string);
    let head = hold_sha(car).map(str::to_string);
    let opt = |v: &str| Some(v.to_string()).filter(|s| !s.is_empty());
    let verdict_stands = head
        .as_deref()
        .zip(run.as_ref().ok())
        .is_some_and(|(head, run)| decided_at(car, run, head));
    let (verdict, reviewed_sha, safe, model, outcome) = match (&review, run) {
        (None, run) => (
            None,
            None,
            None,
            Value::Null,
            Err(
                crate::detached_verdict::said(car, run.ok()).unwrap_or_else(|| {
                    "no reviewer has been dispatched to its review step yet".to_string()
                }),
            ),
        ),
        (Some(_), Err(why)) => (None, None, None, Value::Null, Err(why)),
        (Some(id), Ok(run)) => {
            // The row judges the hold it shows; its control sends the
            // same one back, so a hold rewritten before the click is
            // refused at the door (review 792b871a N1).
            let ask = ReleaseAsk {
                review: id.clone(),
                hold: JudgedHold::of(car),
                ..ReleaseAsk::default()
            };
            let reviewed_sha = str_at(run, &format!("/metadata/{REVIEW_KEY}/reviewed_sha"));
            let outcome = judge(reader, car, run, &ask, by, at)
                .await
                .map(|_| ())
                .map_err(|why| {
                    // The verdict stays on the row as history. Change only
                    // the verdict refusal, so stronger reasons still read
                    // as the door gives them (backlog 8493ca22).
                    if let Some(held) = head.as_deref()
                        && why == verdict_refusal(id, "changes")
                        && crate::yard::held_car_owed(car, Some(run))
                            == Some(crate::yard::HeldCarOwed::ReReview)
                    {
                        return format!(
                            "Run {} recorded CHANGES at {}. The held head {} requires a new review.",
                            short(id),
                            short(reviewed_sha),
                            short(held)
                        );
                    }
                    why
                });
            (
                opt(str_at(run, &format!("/metadata/{REVIEW_KEY}/verdict"))),
                opt(reviewed_sha),
                safe_line(run),
                reviewer_model(run, &launch_record(reader, run).await),
                outcome,
            )
        }
    };
    // A folded car's row names the fold first, whether or not a reviewer
    // was dispatched: the yard draws no Release control for it, and the
    // reason it gives is the one that holds (design 2f75d67d Q1).
    let outcome = crate::car_fold::refuse_release(car).and(outcome);
    Decision {
        head_matches: reviewed_sha
            .as_ref()
            .zip(head.as_ref())
            .map(|(r, h)| r == h),
        verdict_stands,
        releaser: reserved_for(car).map(str::to_string),
        review,
        verdict,
        reviewed_sha,
        head,
        safe_line: safe,
        reviewer_model: model,
        releasable: outcome.is_ok(),
        refusal: outcome.err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Newer than the branch's green, a measurement's does not keep the
    /// hold from that head, and alone it moves the hold nowhere.
    #[test]
    fn a_measurements_green_is_no_green_of_the_branch() {
        use boss_core::job::{Job, Priority, Step, StepStatus, Subject};
        let (car, held) = (serde_json::json!({}), serde_json::json!({}));
        let head = |c: &str| c.repeat(40);
        let green = |head: &str, at: &str, measured: bool| {
            let mut run = Job::new(
                "gate-run",
                Subject::new("custom", "s"),
                "gate",
                "agent-test",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 10, 18).unwrap(),
            );
            let mut source = serde_json::json!({"branch": "fix/a"});
            if measured {
                source[crate::stranded::MEASUREMENT_ONLY] =
                    crate::stranded::measurement_declaration("Time it").unwrap();
            }
            run.metadata = crate::stranded::tests::resident_green(source);
            let mut step = Step::new(run.id, "task", "Record the gate verdict", 0);
            step.spec_slug = Some("record-verdict".into());
            step.status = StepStatus::Completed;
            step.completed_at = Some(at.parse().unwrap());
            step.metadata = serde_json::json!({"verdict": "green",
                "receipt": serde_json::json!({"head": head, "verdict": "green"}).to_string()});
            (run, step)
        };
        let moves = |rows: &[(Job, Step)], to: &str| {
            let (runs, steps): (Vec<_>, Vec<_>) = rows.iter().cloned().unzip();
            moves_to_newest_green(&car, &held, to, &RecordedGreen::of_runs(&runs, &steps))
        };
        let change = green(&head("2"), "2026-10-18T10:00:00Z", false);
        for (measured, moved) in [(true, true), (false, false)] {
            let later = green(&head("1"), "2026-10-18T11:30:00Z", measured);
            let both = [change.clone(), later.clone()];
            assert_eq!(moves(&both, &head("2")).is_ok(), moved, "{measured}");
            assert_eq!(moves(&[later], &head("1")).is_ok(), !moved, "{measured}");
        }

        // Its outer annotation moved off the frozen word (review ef4e3a03
        // F1), the newest green does not say what it tested: the hold
        // moves to no head and names it. Behind a newer green of the
        // change it decides nothing.
        let mut unclear = green(&head("1"), "2026-10-18T11:30:00Z", true);
        unclear.0.metadata[crate::stranded::MEASUREMENT_ONLY] =
            serde_json::json!({"version": 1, "reason": "Another reason"});
        for to in ["1", "2"] {
            let why = moves(&[change.clone(), unclear.clone()], &head(to))
                .expect_err("an unclear green moves no hold");
            assert!(why.contains(&unclear.0.id.to_string()), "{why}");
        }
        let regated = green(&head("3"), "2026-10-18T12:30:00Z", false);
        assert!(moves(&[unclear, regated], &head("3")).is_ok());
    }

    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";
    const STEP: &str = "00000000-0000-4000-8000-000000000003";
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";

    /// A held car, standing at the dock, held at `H1`, on the
    /// ship-a-change protocol v7.
    fn held_car() -> Value {
        json!({"id": CAR, "kind": "ship-a-change", "workflow_version": 7,
               "metadata": {"branch": "feat/x", "agent_run": BUILDER},
               "steps": [{"id": STEP, "spec_slug": "review", "title": crate::car::REVIEW,
                          "status": "active",
                          "metadata": {"hold": "area policy", "hold_sha": H1,
                                       "agent_run": REVIEWER}}]})
    }

    /// A freed claim keeps its run readable (backlog 091ed832): the step's
    /// own `agent_run` first, else `released.from_run`; neither, nothing.
    /// `dispatched_reviewer` itself stays the step's current run only.
    #[test]
    fn the_reviewer_of_record_survives_a_step_release() {
        let car = held_car();
        assert_eq!(reviewer_of_record(&car), Some(REVIEWER));
        let mut freed = car.clone();
        freed["steps"][0]["metadata"]["agent_run"] = Value::Null;
        let released = json!({"why": "w", "by": "agent-claude", "at": "t",
                              crate::step_release::FROM_RUN: REVIEWER});
        freed["steps"][0]["metadata"][crate::step_release::KEY] = released;
        assert_eq!(dispatched_reviewer(&freed), None);
        assert_eq!(reviewer_of_record(&freed), Some(REVIEWER));
        // A newer claim wins over the release record.
        let mut reclaimed = freed.clone();
        reclaimed["steps"][0]["metadata"]["agent_run"] = json!(BUILDER);
        assert_eq!(reviewer_of_record(&reclaimed), Some(BUILDER));
        // No run on either record: nobody ever reviewed it. A release
        // leaves this shape only where no run was read before it
        // (`step_release::last_run`, backlog 6d28de49).
        freed["steps"][0]["metadata"][crate::step_release::KEY][crate::step_release::FROM_RUN] =
            Value::Null;
        assert_eq!(reviewer_of_record(&freed), None);
    }

    /// A freed RELEASE no longer stands, a freed CHANGES does, and a newer
    /// claim answers for neither (backlog 1f3f000d, over 091ed832).
    #[test]
    fn a_release_stands_only_while_the_step_names_its_run() {
        let car = held_car();
        let mut freed = car.clone();
        freed["steps"][0]["metadata"]["agent_run"] = Value::Null;
        freed["steps"][0]["metadata"][crate::step_release::KEY] =
            json!({crate::step_release::FROM_RUN: REVIEWER});
        let mut reclaimed = freed.clone();
        reclaimed["steps"][0]["metadata"]["agent_run"] = json!(BUILDER);
        for (case, car, release, changes) in [
            ("named", &car, true, true),
            ("freed", &freed, false, true),
            ("reclaimed", &reclaimed, false, false),
        ] {
            assert_eq!(verdict_stands(car, REVIEWER, RELEASE), release, "{case}");
            assert_eq!(verdict_stands(car, REVIEWER, "changes"), changes, "{case}");
            assert!(!verdict_stands(car, "", RELEASE), "{case}: no run");
        }
    }

    /// A release already given decides nothing while a LATER hold stands
    /// (backlog 8493ca22). A released car keeps its `hold_sha` and has no
    /// hold: its review stays decided, so nobody is asked to review it
    /// again on its way to a train.
    #[test]
    fn a_release_already_given_decides_nothing_under_a_later_hold() {
        let run = |verdict: &str| {
            json!({"id": REVIEWER, "kind": "agent-run",
                   "metadata": {"review": {"car": CAR, "reviewed_sha": H1, "verdict": verdict}}})
        };
        let given = |review: &str| {
            let mut car = held_car();
            car["steps"][0]["metadata"][crate::car::RELEASE] =
                json!({"sha": H1, "review": review, "by": "rule", "at": "t"});
            car
        };
        let released = |mut car: Value| {
            car["steps"][0]["metadata"]["hold"] = Value::Null;
            car
        };
        let upper = REVIEWER.to_uppercase();
        for (case, car, verdict, decided) in [
            ("never released", held_car(), RELEASE, true),
            (
                "released, on its way",
                released(given(REVIEWER)),
                RELEASE,
                true,
            ),
            ("held again after it", given(REVIEWER), RELEASE, false),
            ("the same run in upper case", given(&upper), RELEASE, false),
            ("another review's release", given(BUILDER), RELEASE, true),
            ("changes", given(REVIEWER), "changes", true),
        ] {
            assert_eq!(decided_at(&car, &run(verdict), H1), decided, "{case}");
        }
    }

    #[test]
    fn malformed_gate_envelope_preserves_reheld_release_refusal_reasons() {
        for poison in [json!({}), json!(null)] {
            let mut car = held_car();
            car["steps"][0]["metadata"][crate::car::RELEASE] =
                json!({"sha":H1,"review":REVIEWER,"by":"emp-david","at":"t"});
            car["steps"][0]["metadata"]["gate_submission"] = poison;
            let step = review_step(&car).unwrap();
            let why = released_already(&car, step, H1, REVIEWER).unwrap_err();
            assert!(
                why.contains("area policy"),
                "same-head refusal must name the raw hold: {why}"
            );
            let why = unbound(&car, step);
            assert!(
                why.contains("area policy"),
                "unbound refusal must name the raw hold: {why}"
            );
        }
    }

    fn review_at(sha: &str, verdict: &str, findings: &str) -> Value {
        json!({"car": CAR, "branch": "feat/x", "reviewed_sha": sha, "verdict": verdict,
               "findings": findings, "at": "2026-10-09T13:00:00Z"})
    }

    /// The actor [`BUILDER`] ran as, and the actor every other review run
    /// here runs as: two actors the registry does not tie together.
    const BUILDER_AGENT: &str = "agent-builder";
    const REVIEWER_AGENT: &str = "agent-reviewer";

    fn reviewer(review: Value) -> Value {
        json!({"id": REVIEWER, "kind": "agent-run",
               "metadata": {REVIEW_KEY: review, "model": "opus-5[1m]",
                            "agent": REVIEWER_AGENT,
                            "model_observed": {"observed": "opus-5-5"}}})
    }

    /// The car's builder run, as the system of record serves it.
    fn builder_run_packet() -> Value {
        json!({"id": BUILDER, "kind": "agent-run",
               "metadata": {"agent": BUILDER_AGENT, "packet": "the-item", "step": "build"}})
    }

    /// The pinned protocol answers advisory, and there are no first
    /// records: the shape every live car had on 2026-10-09. The agents
    /// registry is empty, and the one other packet it serves is the
    /// car's builder run.
    struct Advisory;

    const RELEASE_STEP_ID: &str = "00000000-0000-4000-8000-000000000004";

    fn separate_release_car() -> Value {
        let mut car = held_car();
        car["status"] = json!("open");
        car["steps"][0]["status"] = json!("completed");
        car["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("hold");
        car["steps"].as_array_mut().unwrap().push(json!({
            "id": RELEASE_STEP_ID,
            "spec_slug": "release",
            "status": "active",
            "assignee_id": "emp-releaser",
            "metadata": {
                "eligibility": ["not-latest-editor", "not-the-reviewer"],
                "hold": "area policy",
                "hold_sha": H1
            }
        }));
        car
    }

    #[test]
    fn a_phased_car_cannot_board_before_review_completes_even_with_a_release() {
        let mut car = separate_release_car();
        car["steps"][1]["metadata"]["hold"] = Value::Null;
        for release in [
            Value::Null,
            json!({"sha": H2, "verdict": RELEASE, "review": REVIEWER}),
            json!({"sha": H1, "verdict": RELEASE, "review": REVIEWER}),
        ] {
            car["steps"][1]["metadata"]["release"] = release;
            for status in [
                json!("pending"),
                json!("ready"),
                json!("active"),
                json!("skipped"),
                Value::Null,
            ] {
                car["steps"][0]["status"] = status;
                let result = boards_on_its_release(&car, H1);
                assert!(result.is_err(), "{car}: {result:?}");
            }
        }
        car["steps"].as_array_mut().unwrap().remove(0);
        assert!(boards_on_its_release(&car, H1).is_err());
    }

    #[test]
    fn a_car_level_stop_blocks_boarding_after_release() {
        let mut car = separate_release_car();
        car["steps"][1]["metadata"]["hold"] = Value::Null;
        let release = json!({"sha": H1, "verdict": RELEASE, "review": REVIEWER});
        car["steps"][1]["metadata"]["release"] = release.clone();
        assert_eq!(boards_on_its_release(&car, H1), Ok(()));

        for marker in [json!(true), Value::Null] {
            car["metadata"][crate::car::OPERATOR_STOP] = marker;
            let refusal = boards_on_its_release(&car, H1)
                .expect_err("a car-level stop bars a released car at its own head");
            assert!(
                refusal.contains("car is stopped by an operator"),
                "{refusal}"
            );
            assert_eq!(recorded_release(&car), Some(&release));
        }
        car["metadata"]
            .as_object_mut()
            .unwrap()
            .remove(crate::car::OPERATOR_STOP);
        assert_eq!(boards_on_its_release(&car, H1), Ok(()));
    }

    #[test]
    fn boarding_distinguishes_an_unread_gated_head_from_a_different_head() {
        let mut car = separate_release_car();
        car["steps"][1]["metadata"]["hold"] = Value::Null;
        car["steps"][1]["metadata"]["release"] =
            json!({"sha": H1, "verdict": RELEASE, "review": REVIEWER});

        assert_eq!(boards_on_its_release(&car, H1), Ok(()));
        let moved = boards_on_its_release(&car, H2).expect_err("a different head cannot board");
        assert!(moved.starts_with(&format!(
            "released at {}, head is {}: its release step was released at another head,",
            short(H1),
            short(H2),
        )));
        let unread = boards_on_its_release(&car, "").expect_err("an unread head cannot board");
        assert_eq!(
            unread,
            format!(
                "released at {}, head is unread: cannot verify its release against the current \
                 gated head (backlog 74515a2c)",
                short(H1),
            ),
        );
        assert_eq!(boards_on_its_release(&car, &H1[..8]), Err(unread));
    }

    struct SeparateRelease;

    #[async_trait::async_trait]
    impl ExecutorRecordReader for SeparateRelease {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(vec![separate_release_review()])
        }

        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Ok(vec![
                json!({"id": BUILDER_AGENT, "aliases": ["builder@login.example"]}),
                json!({"id": REVIEWER_AGENT, "aliases": ["reviewer@login.example"]}),
            ])
        }

        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }

        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Ok(Some(json!({
                "kind": kind, "version": version, "status": "active",
                "steps": [{"title": "review"},
                          {"title": "release",
                           "eligibility": ["not-latest-editor", "not-the-reviewer"]}]
            })))
        }

        async fn executor_original(
            &self,
            _: uuid::Uuid,
            _: uuid::Uuid,
            _: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Ok(None)
        }
    }

    fn separate_release_review() -> Value {
        let mut run = reviewer(review_at(H1, RELEASE, ""));
        run["metadata"]["packet"] = json!(CAR);
        run["metadata"]["step"] = json!("review");
        run
    }

    fn car_awaiting_release_transfer() -> Value {
        let mut car = separate_release_car();
        car["metadata"]["regate_receipt"] = json!({"verdict": "green", "head": H1});
        car["steps"][0]["status"] = json!("active");
        car["steps"][0]["metadata"]["hold"] = json!("independent review");
        car["steps"][0]["metadata"]["operator_stop"] = json!(true);
        car["steps"][0]["metadata"]["releaser"] = json!("emp-david");
        car["steps"][1]["status"] = json!("pending");
        car["steps"][1]["assignee_id"] = Value::Null;
        let target = car["steps"][1]["metadata"].as_object_mut().unwrap();
        target.remove("hold");
        target.remove("hold_sha");
        car
    }

    #[tokio::test]
    async fn a_review_transfer_keeps_the_brakes_and_the_original_review() {
        let car = car_awaiting_release_transfer();
        let run = separate_release_review();
        let transfer = prepare_review_transfer(&SeparateRelease, &car, &run)
            .await
            .expect("a passing review can hand off its brakes");
        let writes = transfer.writes_if_current(&car, &run).unwrap();
        assert_eq!(writes.review_metadata["agent_run"], REVIEWER);
        assert_eq!(writes.review_metadata["hold_sha"], H1);
        for key in ["hold", "operator_stop", "releaser"] {
            assert!(writes.review_metadata.get(key).is_none(), "{key}");
            assert_eq!(
                writes.release_metadata[key], car["steps"][0]["metadata"][key],
                "{key}"
            );
        }
        assert_eq!(writes.release_metadata["hold_sha"], H1);
        assert!(writes.release_metadata.get("release").is_none());
        assert!(writes.release_metadata.get("agent_run").is_none());

        let mut changed = car.clone();
        changed["steps"][0]["metadata"]["releaser"] = json!("emp-new-releaser");
        assert!(transfer.writes_if_current(&changed, &run).is_err());
        let mut changed = car.clone();
        changed["steps"][1]["assignee_id"] = json!("emp-new-releaser");
        assert!(transfer.writes_if_current(&changed, &run).is_err());
        let mut changed = car.clone();
        changed["metadata"]["regate_receipt"]["head"] = json!(H2);
        assert!(transfer.writes_if_current(&changed, &run).is_err());
        let mut changed = run.clone();
        changed["metadata"]["review"]["verdict"] = json!("changes");
        assert!(transfer.writes_if_current(&car, &changed).is_err());
    }

    #[tokio::test]
    async fn a_review_transfer_requires_the_current_independent_dispatched_verdict() {
        let car = car_awaiting_release_transfer();
        for (field, value) in [
            ("reviewed_sha", json!(H2)),
            ("verdict", json!("changes")),
            ("car", json!(REVIEWER)),
        ] {
            let mut run = separate_release_review();
            run["metadata"]["review"][field] = value;
            assert!(
                prepare_review_transfer(&SeparateRelease, &car, &run)
                    .await
                    .is_err()
            );
        }
        let mut run = separate_release_review();
        run["metadata"]["agent"] = json!("builder@login.example");
        assert!(
            prepare_review_transfer(&SeparateRelease, &car, &run)
                .await
                .is_err()
        );

        let run = separate_release_review();
        let mut moved = car.clone();
        moved["metadata"]["regate_receipt"]["head"] = json!(H2);
        assert!(
            prepare_review_transfer(&SeparateRelease, &moved, &run)
                .await
                .is_err()
        );
        let mut legacy = car;
        legacy["steps"].as_array_mut().unwrap().pop();
        assert!(
            prepare_review_transfer(&SeparateRelease, &legacy, &run)
                .await
                .is_err()
        );
    }

    /// `boss hold` on a car with its own Release step writes Review while
    /// it is open, and is refused after it, released or not (74515a2c).
    #[test]
    fn a_phased_car_is_held_on_its_review_and_nowhere_after() {
        let mut car = separate_release_car();
        let held = car["steps"][1]["metadata"].clone();
        let release = json!({"sha": H1, "verdict": RELEASE});
        // It says what the step reads now (review 2e203f89 F3).
        for (patch, says) in [
            (json!({}), "keeps its own hold"),
            (json!({"hold": null}), "nothing holds its release step"),
            (
                json!({"hold": null, "operator_stop": true}),
                "an operator's stop stands",
            ),
            (
                json!({"hold": null, "release": release}),
                "records a release",
            ),
        ] {
            car["steps"][1]["metadata"] = held.clone();
            for (key, value) in patch.as_object().unwrap() {
                car["steps"][1]["metadata"][key] = value.clone();
            }
            let why = holdable(&car).expect_err("its review is completed");
            assert!(why.contains("review is completed"), "{why}");
            assert!(why.contains(says), "{says}: {why}");
            assert_eq!(
                why.contains("its own hold"),
                says.contains("its own hold"),
                "{why}"
            );
            // The one brake that works after a release is named, and only
            // there (review f2a36c58 F4).
            assert_eq!(
                why.contains("boss hold <car> --car-stop --reason <why>"),
                says == "records a release",
                "{why}"
            );
        }
        car["steps"][0]["status"] = json!("ready");
        car["steps"][1]["status"] = json!("pending");
        assert_eq!(holdable(&car).unwrap()["id"], car["steps"][0]["id"]);
        car["steps"][0]["status"] = json!("completed");
        car["steps"].as_array_mut().unwrap().pop();
        let why = holdable(&car).expect_err("today's car past its review");
        assert!(!why.contains("release step"), "{why}");
    }

    /// TODAY'S CARS ANSWER AS BEFORE (74515a2c): with no Release step, no
    /// state of the review makes a release phase, boarding asks nothing
    /// new, and an open review's hold is the one a refresh carries. A
    /// phased car also keeps its open Review hold but cannot board yet.
    #[test]
    fn a_car_with_no_release_step_never_enters_a_release_phase() {
        for phased in [false, true] {
            let mut car = separate_release_car();
            car["metadata"]["branch"] = json!("feat/x");
            car["steps"][0]["metadata"] = json!({"hold": "r", "hold_sha": H1,
                "release": {"sha": H1, "review": REVIEWER, "verdict": RELEASE}});
            if !phased {
                car["steps"].as_array_mut().unwrap().pop();
            }
            for status in ["pending", "ready", "active", "completed", "skipped"] {
                if phased && status == "completed" {
                    continue;
                }
                car["steps"][0]["status"] = json!(status);
                assert!(release_phase(&car).is_none(), "{phased} {status}");
                assert_eq!(boards_on_its_release(&car, H2).is_ok(), !phased);
                let open = matches!(status, "ready" | "active");
                assert_eq!(crate::car::is_parked(&car), open, "{phased} {status}");
                let carried = crate::car::carried_hold(&car, H2).map(|hold| hold.step_id);
                let review = car["steps"][0]["id"].as_str().map(str::to_owned);
                let unfinished = !matches!(status, "completed" | "skipped");
                assert_eq!(carried, review.filter(|_| unfinished), "{phased} {status}");
            }
            assert_eq!(recorded_release(&car).is_some(), !phased);
        }
    }

    #[tokio::test]
    async fn separate_release_judges_and_writes_the_exact_held_step() {
        let car = separate_release_car();
        let mut request = ask(Some(H1));
        request.hold = JudgedHold::of(&car);
        let grant = judge(
            &SeparateRelease,
            &car,
            &separate_release_review(),
            &request,
            "emp-releaser",
            "t",
        )
        .await
        .expect("independent holder with a completed source review");
        assert_eq!(grant.step_id, RELEASE_STEP_ID);
        assert_eq!(grant.expect["hold"], "area policy");
        assert_eq!(grant.expect["hold_sha"], H1);
        assert_eq!(grant.patch[crate::car::RELEASE]["review"], REVIEWER);
    }

    #[tokio::test]
    async fn separate_release_rejudges_the_current_holder_and_review_binding() {
        let mut car = separate_release_car();
        let mut request = ask(Some(H1));
        request.hold = JudgedHold::of(&car);
        let run = separate_release_review();
        for (actor, reason) in [
            ("builder@login.example", "latest editor"),
            ("reviewer@login.example", "reviewer"),
        ] {
            car["steps"][1]["assignee_id"] = json!(actor);
            let error = judge(&SeparateRelease, &car, &run, &request, actor, "t")
                .await
                .expect_err(reason);
            assert!(error.contains(reason), "{error}");
        }

        car["steps"][1]["assignee_id"] = json!("emp-releaser");
        let error = judge(&SeparateRelease, &car, &run, &request, "emp-other", "t")
            .await
            .expect_err("an unassigned actor cannot release");
        assert!(error.contains("holder"), "{error}");

        car["steps"][0]["metadata"]["agent_run"] = json!("00000000-0000-4000-8000-000000000012");
        let error = judge(&SeparateRelease, &car, &run, &request, "emp-releaser", "t")
            .await
            .expect_err("another review took over the recorded source");
        assert!(error.contains("completed review"), "{error}");
    }

    #[tokio::test]
    async fn separate_release_keeps_legacy_hold_authority_and_requires_the_held_head() {
        let mut car = separate_release_car();
        car["steps"][0]["metadata"]["operator_stop"] = json!(true);
        let mut request = ask(Some(H1));
        request.hold = JudgedHold::of(&car);
        let run = separate_release_review();
        let error = judge(&SeparateRelease, &car, &run, &request, "emp-releaser", "t")
            .await
            .expect_err("review still owns its operator stop");
        assert!(error.contains("still owns"), "{error}");

        car["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("operator_stop");
        request.head = Some(H2.into());
        let error = judge(&SeparateRelease, &car, &run, &request, "emp-releaser", "t")
            .await
            .expect_err("request names a different head from the hold");
        assert!(error.contains("head its hold records"), "{error}");

        request.head = Some(H1.into());
        let error = judge(&Advisory, &car, &run, &request, "emp-releaser", "t")
            .await
            .expect_err("the pinned protocol has no separate release phase");
        assert!(error.contains("pinned release step"), "{error}");

        car["metadata"]["train"] = json!("00000000-0000-4000-8000-000000000013");
        let error = judge(&SeparateRelease, &car, &run, &request, "emp-releaser", "t")
            .await
            .expect_err("a car aboard a train cannot take a separate release");
        assert!(error.contains("open and unboarded"), "{error}");
    }

    #[async_trait::async_trait]
    impl ExecutorRecordReader for Advisory {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Ok(vec![])
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Ok((id == BUILDER).then(builder_run_packet))
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Ok(Some(
                json!({"kind": kind, "version": version, "status": "active",
                           "steps": [{"title": "review"}]}),
            ))
        }
        async fn executor_original(
            &self,
            _: uuid::Uuid,
            _: uuid::Uuid,
            _: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Ok(None)
        }
    }

    const FIRST_CHANGES: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd01";
    const SECOND_CHANGES: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd02";

    fn changes(id: &str, at: &str) -> Value {
        json!({"id": id, "kind": "agent-run", "metadata": {
            "agent": REVIEWER_AGENT, "packet": CAR, "step": "review", "review": {
                "car": CAR, "branch": "feat/x", "reviewed_sha": H1, "verdict": "changes",
                "at": at, "findings_protocol": "carry-blockers-v1", "findings_items": [{
                    "id": "F1", "severity": "blocking", "claim": "Fix the write", "reproduce": "Read the write path"
                }]
            }
        }})
    }

    fn answers(run: &str, status: &str, note: &str) -> Value {
        json!({"review_run": run, "id": "F1", "status": status, "note": note})
    }

    fn review_with_answers(prior: Value) -> Value {
        reviewer(json!({"car": CAR, "branch": "feat/x", "reviewed_sha": H1,
            "verdict": "release", "findings": "SAFE TO RELEASE WITHOUT DAVID: yes.",
            "at": "2026-12-01T02:00:00Z", "findings_prior": prior}))
    }

    #[tokio::test]
    async fn release_cannot_drop_the_blocker_omitted_by_a_second_changes_verdict() {
        let mut history = ReviewHistory {
            rows: vec![
                changes(SECOND_CHANGES, "2026-12-01T01:00:00Z"),
                changes(FIRST_CHANGES, "2026-12-01T00:00:00Z"),
            ],
        };
        let car = held_car();
        let review = review_with_answers(json!([answers(
            SECOND_CHANGES,
            "resolved",
            "Checked the write"
        )]));
        let outcome = decision(&history, &car, Ok(&review)).await;
        assert!(
            !outcome.releasable,
            "the first review's unresolved finding must survive"
        );
        let refusal = outcome.refusal.unwrap();
        assert!(
            refusal.contains(FIRST_CHANGES) && refusal.contains("F1"),
            "{refusal}"
        );

        // A previous independent CHANGES can resolve an earlier blocker.
        // Both reviews called their new finding F1, so the run is part of the key.
        history.rows[0]["metadata"][REVIEW_KEY]["findings_prior"] = json!([answers(
            FIRST_CHANGES,
            "resolved",
            "Verified the first repair"
        )]);
        for _ in 0..2 {
            let outcome = decision(&history, &car, Ok(&review)).await;
            assert!(outcome.releasable, "{outcome:?}");
            assert_eq!(
                outcome.safe_line.as_deref(),
                Some("SAFE TO RELEASE WITHOUT DAVID: yes.")
            );
        }
        history.rows[0]["metadata"]["agent"] = json!(BUILDER_AGENT);
        let why = decision(&history, &car, Ok(&review)).await.refusal.unwrap();
        assert!(
            why.contains(FIRST_CHANGES) && why.contains("unresolved"),
            "{why}"
        );

        let mut stale = car;
        stale["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        let why = decision(&history, &stale, Ok(&review))
            .await
            .refusal
            .unwrap();
        assert!(why.contains("review of another head"), "{why}");
    }

    #[tokio::test]
    async fn release_refuses_unknown_open_or_reasonless_answers() {
        let history = ReviewHistory {
            rows: vec![changes(FIRST_CHANGES, "2026-12-01T00:00:00Z")],
        };
        for (prior, expected) in [
            (answers(FIRST_CHANGES, "open", "Still broken"), "unresolved"),
            (answers(FIRST_CHANGES, "resolved", " \n"), "nonblank"),
            (
                answers(FIRST_CHANGES, "stale", "Unsupported status"),
                "unknown variant",
            ),
            (
                answers(SECOND_CHANGES, "resolved", "Unknown review"),
                "not an earlier blocking finding",
            ),
        ] {
            let id = prior["review_run"].clone();
            let verdict = review_with_answers(json!([prior]));
            let why = decision(&history, &held_car(), Ok(&verdict))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(expected) && why.contains(id.as_str().unwrap()) && why.contains("F1"),
                "{why}"
            );
        }
        // A TIE WITH A FILER'S TIME IS NO TIE (review bb8b447d F2). That
        // CHANGES has no immutable original, so its `at` is whatever its
        // filer wrote, and its blocker opens before any answer. Equal
        // server-recorded instants still prove no earlier finding: that rule
        // is held in review_findings' own tests.
        let mut tied = review_with_answers(json!([answers(FIRST_CHANGES, "resolved", "Checked")]));
        tied["metadata"][REVIEW_KEY]["at"] = json!("2026-12-01T00:00:00Z");
        let outcome = decision(&history, &held_car(), Ok(&tied)).await;
        assert!(outcome.releasable, "{outcome:?}");
    }

    /// A CHANGES as `boss review` wrote it between the structured findings
    /// (#2228, 2026-12-08) and the marker (#2265, 2026-12-10): its items
    /// are there and its `findings_protocol` is not.
    fn unmarked(mut run: Value) -> Value {
        run["metadata"][REVIEW_KEY]
            .as_object_mut()
            .unwrap()
            .remove(crate::review_findings::PROTOCOL_KEY);
        run
    }

    /// Reviews already recorded stay as they were (07bee75d Q5) when they
    /// hold no finding to answer: a prose CHANGES, and a run with no
    /// verdict. The structured one is the next test's.
    #[tokio::test]
    async fn prose_reviews_and_missing_records_create_no_obligations() {
        let mut prose = changes(SECOND_CHANGES, "2026-12-01T01:00:00Z");
        prose["metadata"][REVIEW_KEY] =
            json!({"car": CAR, "verdict": "changes", "findings": "Legacy claim"});
        let mut missing = changes(
            "a5a225e1-07e4-47ce-887e-bcae7ba7fd03",
            "2026-12-01T00:00:00Z",
        );
        missing["metadata"]
            .as_object_mut()
            .unwrap()
            .remove(REVIEW_KEY);
        let history = ReviewHistory {
            rows: vec![prose, missing],
        };
        let review = reviewer(json!({"car": CAR, "reviewed_sha": H1, "verdict": "release"}));
        let outcome = decision(&history, &held_car(), Ok(&review)).await;
        assert!(outcome.releasable, "{outcome:?}");
    }

    /// A STRUCTURED BLOCKER IS CARRIED WHETHER OR NOT ITS RECORD IS MARKED
    /// (backlog 66646900). Car 163d34d8: CHANGES 8c91885d recorded F1 at
    /// one head with no marker, the repair moved the car to another, and
    /// the door refused the answer its own brief had asked for ("not an
    /// earlier blocking finding of this car"). Car b664c4d9: a RELEASE
    /// that left such a finding out was admitted.
    #[tokio::test]
    async fn an_unmarked_structured_blocker_is_answered_at_the_repaired_head() {
        let history = ReviewHistory {
            rows: vec![unmarked(changes(FIRST_CHANGES, "2026-12-01T00:00:00Z"))],
        };
        let mut repaired = held_car();
        repaired["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        let at_h2 = |prior: Value| {
            let mut review = review_with_answers(prior);
            review["metadata"][REVIEW_KEY]["reviewed_sha"] = json!(H2);
            review
        };

        let answered = at_h2(json!([answers(
            FIRST_CHANGES,
            "resolved",
            "The repaired write validates"
        )]));
        let outcome = decision(&history, &repaired, Ok(&answered)).await;
        assert!(outcome.releasable, "{outcome:?}");

        let why = decision(&history, &repaired, Ok(&at_h2(json!([]))))
            .await
            .refusal
            .expect("a RELEASE may not leave the blocker out");
        assert!(
            why.contains(FIRST_CHANGES) && why.contains("F1") && why.contains("unresolved"),
            "{why}"
        );
    }

    /// An unmarked record whose items do not check stands as ONE
    /// answerable blocker, as a marked one does: it fails closed, and an
    /// independent reviewer can always meet it.
    #[tokio::test]
    async fn an_unmarked_record_whose_items_do_not_check_is_one_answerable_blocker() {
        for items in [
            json!([{"id": "F1", "severity": "blocking"}]),
            json!([]),
            json!("F1"),
            json!(null),
        ] {
            let mut run = unmarked(changes(FIRST_CHANGES, "2026-12-01T00:00:00Z"));
            run["metadata"][REVIEW_KEY][crate::review_findings::KEY] = items.clone();
            let history = ReviewHistory { rows: vec![run] };
            let why = decision(&history, &held_car(), Ok(&review_with_answers(json!([]))))
                .await
                .refusal
                .unwrap_or_else(|| panic!("{items} was passed over"));
            assert!(
                why.contains(FIRST_CHANGES) && why.contains("could not be read"),
                "{items}: {why}"
            );
            let answered =
                review_with_answers(json!([answers(FIRST_CHANGES, "resolved", "Read it")]));
            let outcome = decision(&history, &held_car(), Ok(&answered)).await;
            assert!(outcome.releasable, "{items}: {outcome:?}");
        }
    }

    /// NOTHING GETS EASIER TO RELEASE. An unmarked record opens its
    /// blockers and closes none: an answer in one was passed over with its
    /// record until now, so it may not start discharging a marked blocker.
    #[tokio::test]
    async fn an_unmarked_record_closes_no_blocker() {
        let mut second = unmarked(changes(SECOND_CHANGES, "2026-12-01T01:00:00Z"));
        second["metadata"][REVIEW_KEY]["findings_prior"] =
            json!([answers(FIRST_CHANGES, "resolved", "Verified the repair")]);
        let history = ReviewHistory {
            rows: vec![changes(FIRST_CHANGES, "2026-12-01T00:00:00Z"), second],
        };
        let review = review_with_answers(json!([answers(SECOND_CHANGES, "resolved", "Checked")]));
        let why = decision(&history, &held_car(), Ok(&review))
            .await
            .refusal
            .unwrap();
        assert!(
            why.contains(FIRST_CHANGES) && why.contains("unresolved"),
            "{why}"
        );
    }

    /// A RELEASE recorded before the marker answered in prose, which
    /// closes nothing. Asked on that RELEASE itself (recorded before this
    /// rule, not yet acted on) the door refuses by name; the car waits for
    /// one review that answers by run and id, which is always possible.
    #[tokio::test]
    async fn an_unmarked_release_leaves_the_blocker_for_the_next_review_to_answer() {
        let first = unmarked(changes(FIRST_CHANGES, "2026-12-01T00:00:00Z"));
        let prose = json!({"car": CAR, "branch": "feat/x", "reviewed_sha": H1,
            "verdict": "release", "findings": "F1 is fixed", "at": "2026-12-01T01:00:00Z"});
        let alone = ReviewHistory {
            rows: vec![first.clone()],
        };
        let why = decision(&alone, &held_car(), Ok(&reviewer(prose.clone())))
            .await
            .refusal
            .unwrap();
        assert!(
            why.contains(FIRST_CHANGES) && why.contains("unresolved"),
            "{why}"
        );

        let mut released = changes(SECOND_CHANGES, "2026-12-01T01:00:00Z");
        released["metadata"][REVIEW_KEY] = prose;
        let history = ReviewHistory {
            rows: vec![first, released],
        };
        let answered = review_with_answers(json!([answers(FIRST_CHANGES, "resolved", "Checked")]));
        let outcome = decision(&history, &held_car(), Ok(&answered)).await;
        assert!(outcome.releasable, "{outcome:?}");
    }

    /// A RENAMED CAR KEEPS ITS REVIEWS (review eb532274 F1). `boss rerail
    /// --finish` onto a new branch name rewrites `metadata.branch` and keeps
    /// the old name only in `rerail_origins`. A review recorded before the
    /// rename is still a review OF THIS CAR: the history binds it by the
    /// car's id, and its blocker is carried and answered like any other. It
    /// used to refuse every later judgment, because the history demanded
    /// the review's branch equal the car's current one.
    #[tokio::test]
    async fn a_car_rerailed_between_two_reviews_still_judges_its_blockers() {
        let history = ReviewHistory {
            rows: vec![changes(FIRST_CHANGES, "2026-12-01T00:00:00Z")],
        };
        let mut renamed = held_car();
        renamed["metadata"]["branch"] = json!("feat/x-renamed");
        renamed["metadata"]["rerail_origins"] = json!([{"branch": "feat/x", "head": H1}]);

        let unanswered = reviewer(json!({"car": CAR, "branch": "feat/x-renamed",
            "reviewed_sha": H1, "verdict": "release",
            "findings": "SAFE TO RELEASE WITHOUT DAVID: yes.", "at": "2026-12-01T02:00:00Z"}));
        let why = decision(&history, &renamed, Ok(&unanswered))
            .await
            .refusal
            .unwrap();
        assert!(
            why.contains(FIRST_CHANGES) && why.contains("F1") && why.contains("unresolved"),
            "the renamed car's blocker is carried, not a wedge: {why}"
        );

        let mut answered = review_with_answers(json!([answers(
            FIRST_CHANGES,
            "resolved",
            "Checked the write after the rename"
        )]));
        answered["metadata"][REVIEW_KEY]["branch"] = json!("feat/x-renamed");
        let outcome = decision(&history, &renamed, Ok(&answered)).await;
        assert!(outcome.releasable, "{outcome:?}");
    }

    /// A RECORD THE READER CANNOT READ IS ONE ANSWERABLE BLOCKER (review
    /// eb532274 F1). Anyone who may file an agent-run can file one whose
    /// review names a car and claims a findings protocol this reader does
    /// not know, or one that claims carry-blockers-v1 and names no head.
    /// Refusing the judgment on it wedged the car for good: no door takes a
    /// run out of a car's history. Skipping it would drop whatever it was
    /// meant to carry. So it counts as ONE blocking finding, F1 of that
    /// run, and an independent reviewer answers it like any other.
    #[tokio::test]
    async fn an_unreadable_structured_record_is_one_answerable_blocker() {
        const HAND_FILED: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd09";
        let hand_filed = |review: Value| {
            json!({"id": HAND_FILED, "kind": "agent-run",
                   "metadata": {"agent": REVIEWER_AGENT, REVIEW_KEY: review}})
        };
        for review in [
            json!({"car": CAR, "reviewed_sha": H1, "verdict": "changes",
                   "at": "2026-12-01T00:00:00Z", "findings_protocol": "carry-blockers-v9"}),
            json!({"car": CAR, "reviewed_sha": "", "verdict": "changes",
                   "at": "2026-12-01T00:00:00Z", "findings_protocol": "carry-blockers-v1"}),
            json!({"car": CAR, "reviewed_sha": H1, "verdict": "changes",
                   "findings_protocol": "carry-blockers-v1",
                   "findings_items": [{"id": "F1", "severity": "blocking"}]}),
        ] {
            let history = ReviewHistory {
                rows: vec![hand_filed(review.clone())],
            };
            let bare = reviewer(json!({"car": CAR, "reviewed_sha": H1, "verdict": "release",
                "at": "2026-12-01T02:00:00Z"}));
            let why = decision(&history, &held_car(), Ok(&bare))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(HAND_FILED)
                    && why.contains("F1")
                    && why.contains("unresolved")
                    && why.contains("could not be read"),
                "{review}: {why}"
            );
            let answered = review_with_answers(json!([answers(
                HAND_FILED,
                "resolved",
                "That run is no review of this car"
            )]));
            let outcome = decision(&history, &held_car(), Ok(&answered)).await;
            assert!(outcome.releasable, "{review}: {outcome:?}");
        }
    }

    /// A FILED DISPATCH EDGE PROVES NO DISPATCH (review ae3bd1e8 F1).
    /// `packet` and `step` are written by whoever files the run, and a run
    /// naming this car and its review step is a member of the car's
    /// history. When such a run's review claimed an executor binding and
    /// no immutable verdict stood behind it, the edge was read as a
    /// dispatch identity that required the original, and every judgment
    /// of the car refused, with or without a Building step. A missing
    /// original is not a mismatch: the record stands as one answerable
    /// blocker, read through [`read_historical_verdict`] itself.
    #[tokio::test]
    async fn a_filed_dispatch_edge_with_no_original_verdict_is_one_answerable_blocker() {
        const FILED: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd0a";
        const FILED_BUILDING: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd0b";
        let edge = json!({"id": FILED, "kind": "agent-run", "metadata": {
            "agent": REVIEWER_AGENT, "packet": CAR, "step": crate::car::REVIEW_SLUG,
            REVIEW_KEY: {"car": CAR, "executor_binding": {}}}});
        let mut with_building = edge.clone();
        with_building["steps"] = json!([{"id": FILED_BUILDING, "spec_slug": BUILDING_SLUG}]);
        for run in [edge, with_building] {
            assert!(review_history_member(&run["metadata"], CAR), "{run}");
            let read = read_historical_verdict(&Advisory, &run, FILED.parse().unwrap()).await;
            assert!(
                matches!(read, Ok(HistoricalVerdict::Unreadable(_))),
                "{run}: {read:?}"
            );
            let history = ReviewHistory {
                rows: vec![run.clone()],
            };
            let bare = reviewer(json!({"car": CAR, "reviewed_sha": H1, "verdict": "release",
                "at": "2026-12-01T02:00:00Z"}));
            let why = decision(&history, &held_car(), Ok(&bare))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(FILED)
                    && why.contains("F1")
                    && why.contains("unresolved")
                    && why.contains("could not be read"),
                "{run}: {why}"
            );
            let answered = review_with_answers(json!([answers(
                FILED,
                "resolved",
                "That filed run carries no verdict of this car"
            )]));
            let outcome = decision(&history, &held_car(), Ok(&answered)).await;
            assert!(outcome.releasable, "{run}: {outcome:?}");
        }
    }

    /// A RECORD WHOSE ANSWERS NO LONGER CHECK KEEPS ITS OWN BLOCKERS
    /// (review ae3bd1e8 F2, carried from 09a1d33f F2). CHANGES B answers
    /// A's F1 and adds F1 and F2 of its own; A is then re-recorded on the
    /// same run, later, so B's answer no longer meets an earlier finding.
    /// B's answers credit nothing, but its own blockers still stand. The
    /// failed record used to collapse into the one blocker (B, F1), so a
    /// RELEASE answering A F1 and B F1, and not B F2, was granted.
    #[tokio::test]
    async fn a_record_whose_answers_no_longer_check_keeps_its_own_blockers() {
        let mut second = changes(SECOND_CHANGES, "2026-12-01T01:00:00Z");
        second["metadata"][REVIEW_KEY]["findings_prior"] = json!([answers(
            FIRST_CHANGES,
            "resolved",
            "Verified the first repair"
        )]);
        second["metadata"][REVIEW_KEY]["findings_items"] = json!([
            {"id": "F1", "severity": "blocking", "claim": "Fix the read",
             "reproduce": "Read the read path"},
            {"id": "F2", "severity": "blocking", "claim": "Fix the write",
             "reproduce": "Read the write path"}]);
        let rerecorded = changes(FIRST_CHANGES, "2026-12-01T01:30:00Z");
        let history = ReviewHistory {
            rows: vec![second, rerecorded],
        };
        let answer = |run: &str, id: &str| json!({"review_run": run, "id": id, "status": "resolved", "note": "Checked it"});
        let partial = review_with_answers(json!([
            answer(FIRST_CHANGES, "F1"),
            answer(SECOND_CHANGES, "F1")
        ]));
        let why = decision(&history, &held_car(), Ok(&partial))
            .await
            .refusal
            .unwrap();
        assert!(
            why.contains(SECOND_CHANGES) && why.contains("F2") && why.contains("unresolved"),
            "B's own F2 must survive its failed answers: {why}"
        );
        let whole = review_with_answers(json!([
            answer(FIRST_CHANGES, "F1"),
            answer(SECOND_CHANGES, "F1"),
            answer(SECOND_CHANGES, "F2")
        ]));
        let outcome = decision(&history, &held_car(), Ok(&whole)).await;
        assert!(outcome.releasable, "{outcome:?}");
    }

    /// A review history whose runs carry immutable first records on their
    /// Building steps. Every other read is [`Advisory`]'s.
    struct WithOriginals {
        rows: Vec<Value>,
        records: Vec<crate::first_record::FirstRecord>,
    }

    #[async_trait::async_trait]
    impl ExecutorRecordReader for WithOriginals {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(self.rows.clone())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Advisory.release_actor_rows().await
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Advisory.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Ok(self
                .records
                .iter()
                .find(|record| {
                    record.job_id.inner().as_uuid() == &job
                        && record.step_id.inner().as_uuid() == &step
                        && record.key == key
                })
                .cloned())
        }
    }

    /// A first record as the store serves it, recorded at server time `at`.
    fn first_record(
        job: &str,
        step: &str,
        key: &str,
        value: Value,
        at: &str,
    ) -> crate::first_record::FirstRecord {
        let mut record = crate::first_record::FirstRecord::new(
            boss_core::job::JobId::from_uuid(job.parse().unwrap()),
            boss_core::job::StepId::from_uuid(step.parse().unwrap()),
            key,
            &value,
            &boss_core::publisher::EventStamp::new(
                "test",
                boss_core::actor::ActorId::automation("filer"),
            ),
            uuid::Uuid::from_u128(91),
        );
        record.recorded_at = at.parse().unwrap();
        record
    }

    #[tokio::test]
    async fn release_independence_reads_the_advisory_verdicts_run_actor() {
        let car = held_car();
        let row = reviewer(review_at(H1, RELEASE, ""));
        let reviewers = reviewers_at_held_head(&Advisory, &car, H1, std::slice::from_ref(&row))
            .await
            .unwrap();
        assert_eq!(
            reviewers,
            vec![crate::eligibility::Reviewer {
                run: REVIEWER.into(),
                actor: REVIEWER_AGENT.into(),
            }]
        );
        assert!(
            reviewers_at_held_head(&Advisory, &car, H2, &[row])
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A FILED ORIGINAL IS JUDGED, NEVER A REFUSAL OF THE WHOLE JUDGMENT
    /// (review bb8b447d F1). Anyone who can file an agent-run naming this
    /// car's review step can write the first `review.verdict` record on its
    /// own Building step: nothing reserves the key. With no executor
    /// receipt, or one whose time does not check, that original used to
    /// refuse every judgment of the car, answered or not. It is now judged
    /// as the record it is: here one that names no car, so it stands as
    /// ONE answerable blocker.
    #[tokio::test]
    async fn a_filed_original_with_no_conserving_receipt_is_one_answerable_blocker() {
        const FILED: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd0c";
        const FILED_BUILDING: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd0d";
        let run = json!({"id": FILED, "kind": "agent-run", "metadata": {
            "agent": REVIEWER_AGENT, "packet": CAR, "step": crate::car::REVIEW_SLUG},
            "steps": [{"id": FILED_BUILDING, "spec_slug": BUILDING_SLUG}]});
        assert!(review_history_member(&run["metadata"], CAR));
        let original = first_record(
            FILED,
            FILED_BUILDING,
            ORIGINAL_VERDICT_KEY,
            json!({"findings_protocol": "carry-blockers-v1"}),
            "2026-12-01T00:00:00Z",
        );
        let bad_time = first_record(
            FILED,
            FILED_BUILDING,
            crate::executor_attestation::EXECUTOR_BINDING_KEY,
            json!({"actor": "automation:filer"}),
            "2026-12-01T00:00:00Z",
        );
        for records in [vec![original.clone()], vec![original, bad_time]] {
            let receipts = records.len() - 1;
            let reader = WithOriginals {
                rows: vec![run.clone()],
                records,
            };
            let read = read_historical_verdict(&reader, &run, FILED.parse().unwrap()).await;
            assert!(read.is_ok(), "receipts={receipts}: {read:?}");
            let bare = reviewer(json!({"car": CAR, "reviewed_sha": H1, "verdict": "release",
                "at": "2026-12-01T02:00:00Z"}));
            let why = decision(&reader, &held_car(), Ok(&bare))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(FILED)
                    && why.contains("F1")
                    && why.contains("unresolved")
                    && why.contains("could not be read"),
                "receipts={receipts}: {why}"
            );
            let answered = review_with_answers(json!([answers(
                FILED,
                "resolved",
                "That filed run carries no verdict of this car"
            )]));
            let outcome = decision(&reader, &held_car(), Ok(&answered)).await;
            assert!(outcome.releasable, "receipts={receipts}: {outcome:?}");
        }
    }

    /// AN EDITED PROJECTION NEITHER WEDGES NOR DROPS THE ORIGINAL'S
    /// FINDINGS (review bb8b447d F1). A genuine CHANGES with F1 and F2 has
    /// its immutable original and receipt; its `metadata.review` is then
    /// PATCHed — F2 dropped, turned into a RELEASE, or made a non-record.
    /// Each used to refuse every judgment until someone restored the exact
    /// bytes. The original is what is judged, at its server-recorded time,
    /// so F2 still blocks by its id and an answer to both releases.
    #[tokio::test]
    async fn an_edited_projection_beside_its_original_keeps_the_originals_findings() {
        const GENUINE: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd10";
        const GENUINE_BUILDING: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd11";
        let mut genuine = changes(GENUINE, "2026-12-01T00:00:00Z");
        genuine["metadata"][REVIEW_KEY]["findings_items"] = json!([
            {"id": "F1", "severity": "blocking", "claim": "Fix the read",
             "reproduce": "Read the read path"},
            {"id": "F2", "severity": "blocking", "claim": "Fix the write",
             "reproduce": "Read the write path"}]);
        genuine["steps"] = json!([{"id": GENUINE_BUILDING, "spec_slug": BUILDING_SLUG}]);
        let records = vec![
            first_record(
                GENUINE,
                GENUINE_BUILDING,
                crate::executor_attestation::EXECUTOR_BINDING_KEY,
                json!({"actor": "automation:filer"}),
                "2026-12-01T00:00:00Z",
            ),
            first_record(
                GENUINE,
                GENUINE_BUILDING,
                ORIGINAL_VERDICT_KEY,
                genuine["metadata"][REVIEW_KEY].clone(),
                "2026-12-01T00:00:05Z",
            ),
        ];
        let mut dropped = genuine.clone();
        dropped["metadata"][REVIEW_KEY]["findings_items"]
            .as_array_mut()
            .unwrap()
            .pop();
        let mut released = genuine.clone();
        released["metadata"][REVIEW_KEY]["verdict"] = json!(RELEASE);
        released["metadata"][REVIEW_KEY]
            .as_object_mut()
            .unwrap()
            .remove(crate::review_findings::KEY);
        let mut scalar = genuine.clone();
        scalar["metadata"][REVIEW_KEY] = json!("edited");
        let answer = |id: &str| json!({"review_run": GENUINE, "id": id, "status": "resolved", "note": "Checked it"});
        for (case, run) in [
            ("dropped", dropped),
            ("released", released),
            ("scalar", scalar),
        ] {
            let reader = WithOriginals {
                rows: vec![run.clone()],
                records: records.clone(),
            };
            let read = read_historical_verdict(&reader, &run, GENUINE.parse().unwrap()).await;
            assert!(read.is_ok(), "{case}: {read:?}");
            let partial = review_with_answers(json!([answer("F1")]));
            let why = decision(&reader, &held_car(), Ok(&partial))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(GENUINE) && why.contains("F2") && why.contains("unresolved"),
                "{case}: the original's F2 must survive its edited projection: {why}"
            );
            let whole = review_with_answers(json!([answer("F1"), answer("F2")]));
            let outcome = decision(&reader, &held_car(), Ok(&whole)).await;
            assert!(outcome.releasable, "{case}: {outcome:?}");
        }
    }

    /// A FILER'S TIME NEVER ORDERS A BLOCKER AFTER AN ANSWER (review
    /// bb8b447d F2). A CHANGES with no immutable original took its time
    /// from its own `at`, which its filer writes. Dated 2099, its blocker
    /// opened after every candidate: unanswered it was unresolved, and
    /// answered it was "not an earlier blocking finding", for good. The
    /// same held for an unreadable record, which kept its parsed time.
    #[tokio::test]
    async fn a_future_dated_filed_changes_is_discharged_by_an_independent_answer() {
        const FILED: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd0e";
        const FUTURE: &str = "2099-01-01T00:00:00Z";
        let mut unknown = changes(FILED, FUTURE);
        unknown["metadata"][REVIEW_KEY][crate::review_findings::PROTOCOL_KEY] =
            json!("carry-blockers-v9");
        for run in [changes(FILED, FUTURE), unknown] {
            let history = ReviewHistory {
                rows: vec![run.clone()],
            };
            let bare = reviewer(json!({"car": CAR, "reviewed_sha": H1, "verdict": "release",
                "at": "2026-12-01T02:00:00Z"}));
            let why = decision(&history, &held_car(), Ok(&bare))
                .await
                .refusal
                .unwrap();
            assert!(
                why.contains(FILED) && why.contains("F1") && why.contains("unresolved"),
                "{run}: {why}"
            );
            let answered = review_with_answers(json!([answers(
                FILED,
                "resolved",
                "That filed run is not a review of this car"
            )]));
            let outcome = decision(&history, &held_car(), Ok(&answered)).await;
            assert!(outcome.releasable, "{run}: {outcome:?}");
        }
    }

    #[test]
    fn review_history_requires_a_complete_response_bound_to_this_car() {
        let good = json!({"car": CAR, "data": [], "total": 0});
        assert!(
            review_history_snapshot(CAR, Some(good.clone()))
                .unwrap()
                .is_empty()
        );
        assert!(review_history_snapshot(CAR, None).is_err());
        assert!(
            review_history_snapshot(CAR, Some(json!({"car": CAR, "data": [], "total": 1})))
                .is_err()
        );
        assert!(review_history_snapshot(REVIEWER, Some(good)).is_err());
    }

    #[test]
    fn historical_review_distinguishes_absence_from_an_unreadable_projection() {
        let undecoded = json!("unparsed");
        let recorded = json!({"findings": "Checked the documentation"});
        assert!(matches!(
            missing_historical_verdict(None, None),
            HistoricalVerdict::Missing
        ));
        assert!(matches!(
            missing_historical_verdict(Some(&undecoded), None),
            HistoricalVerdict::Unreadable(_)
        ));
        assert!(matches!(
            missing_historical_verdict(Some(&recorded), None),
            HistoricalVerdict::Recorded(value, None) if value == &recorded
        ));
    }

    /// Missing original evidence is an absence, never a whole-judgment
    /// refusal (review ae3bd1e8 F1): it names its reason as one blocker.
    #[test]
    fn historical_review_missing_its_original_evidence_is_unreadable() {
        let reason = "original evidence is missing";
        let recorded = json!({"car": CAR, "executor_binding": {}});
        for review in [None, Some(&recorded)] {
            assert!(matches!(
                missing_historical_verdict(review, Some(reason)),
                HistoricalVerdict::Unreadable(why) if why == reason
            ));
        }
    }

    struct ReviewHistory {
        rows: Vec<Value>,
    }

    #[async_trait::async_trait]
    impl ExecutorRecordReader for ReviewHistory {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(self.rows.clone())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Advisory.release_actor_rows().await
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Advisory.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Advisory.executor_original(job, step, key).await
        }
    }

    struct SourceFixture<'a, R> {
        reader: &'a R,
        record: crate::first_record::FirstRecord,
    }
    #[async_trait::async_trait]
    impl<R: ExecutorRecordReader> ExecutorRecordReader for SourceFixture<'_, R> {
        async fn review_runs(&self, car: &str) -> Result<Vec<Value>> {
            self.reader.review_runs(car).await
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            self.reader.release_actor_rows().await
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            self.reader.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            self.reader.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            if key == crate::release_window::SOURCE_KEY {
                return Ok(Some(self.record.clone()));
            }
            self.reader.executor_original(job, step, key).await
        }
    }
    fn attested_source(
        car: &Value,
        run: &Value,
        head: &str,
    ) -> (Value, crate::first_record::FirstRecord) {
        let mut run = run.clone();
        if !steps(&run).iter().any(|s| s["spec_slug"] == BUILDING_SLUG) {
            run["steps"] = json!([{"id":BUILDING,"spec_slug":BUILDING_SLUG}]);
        }
        let building = steps(&run)
            .into_iter()
            .find(|s| s["spec_slug"] == BUILDING_SLUG)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let record = crate::first_record::FirstRecord::new(
            boss_core::job::JobId::from_uuid(run["id"].as_str().unwrap().parse().unwrap()),
            boss_core::job::StepId::from_uuid(building),
            crate::release_window::SOURCE_KEY,
            &json!({"car":car["id"],"head":head,"main":H1,"base":H1,"path":crate::release_window::MANIFEST_PATH,"mode":"100644","base_mode":"100644","base_manifest":"kind: ConfigMap\nmetadata:\n  name: boss-machine-gate\ndata:\n  mode: report\n","manifest":"kind: ConfigMap\nmetadata:\n  name: boss-machine-gate\ndata:\n  mode: report\n","diff":""}),
            &boss_core::publisher::EventStamp::new(
                "test",
                boss_core::actor::ActorId::automation("review"),
            ),
            uuid::Uuid::from_u128(78),
        );
        if run
            .pointer("/metadata/review")
            .is_some_and(Value::is_object)
        {
            run["metadata"]["review"]["source_binding"] =
                json!({"digest":record.digest,"event_id":record.event_id});
        }
        (run, record)
    }
    async fn decision(
        reader: &impl ExecutorRecordReader,
        car: &Value,
        run: Result<&Value, String>,
    ) -> Decision {
        let Ok(run) = run else {
            return super::decision(reader, car, run, "t").await;
        };
        let (run, record) = attested_source(car, run, hold_sha(car).unwrap_or(H1));
        super::decision(&SourceFixture { reader, record }, car, Ok(&run), "t").await
    }

    /// [`super::judge`] asked by a caller that read `car` as it stands:
    /// the ask names the hold the car carries ([`JudgedHold::of`]), as
    /// every live asker's does. Every test of another rule asks this way;
    /// the tests of the hold rule itself call [`super::judge`] with the
    /// hold they mean.
    async fn judge(
        reader: &impl ExecutorRecordReader,
        car: &Value,
        run: &Value,
        ask: &ReleaseAsk,
        by: &str,
        at: &str,
    ) -> Result<Granted, String> {
        let ask = ReleaseAsk {
            hold: JudgedHold::of(car),
            ..ask.clone()
        };
        let (run, record) = attested_source(
            car,
            run,
            ask.head.as_deref().or_else(|| hold_sha(car)).unwrap_or(H1),
        );
        super::judge(&SourceFixture { reader, record }, car, &run, &ask, by, at).await
    }

    /// THE DOOR LIFTS ONLY THE HOLD ITS ASKER JUDGED (review 792b871a
    /// N1). A hold rewritten after the asker read the car — another
    /// reason at the same head (a person's `boss hold` keeps `hold_sha`),
    /// the same reason at another head, or no hold at all — is refused,
    /// naming both; the hold as read is granted, and the grant carries
    /// what it read so the write is judged against it too.
    #[tokio::test]
    async fn a_release_lifts_only_the_hold_its_asker_judged() {
        let run = reviewer(review_at(
            H1,
            RELEASE,
            "SAFE TO RELEASE WITHOUT DAVID: yes.",
        ));
        let car = held_car();
        let (run, record) = attested_source(&car, &run, H1);
        let reader = SourceFixture {
            reader: &Advisory,
            record,
        };
        let as_read = ReleaseAsk {
            review: REVIEWER.into(),
            hold: JudgedHold::of(&car),
            ..ReleaseAsk::default()
        };
        assert_eq!(
            as_read.hold,
            JudgedHold {
                reason: Some("area policy".into()),
                sha: Some(H1.into())
            }
        );
        let granted = super::judge(&reader, &car, &run, &as_read, "d", "t")
            .await
            .expect("the hold as read is granted");
        assert_eq!(
            granted.expect,
            json!({"hold": "area policy", "hold_sha": H1, crate::car::RELEASER: null,
                   crate::car::OPERATOR_STOP: null, crate::car_fold::FOLDED_INTO: null}),
            "the write is judged against the hold as read, on there being no operator stop \
             and on there being no fold"
        );
        let rewrite = |hold: Value, sha: Value| {
            let mut c = held_car();
            c["steps"][0]["metadata"]["hold"] = hold;
            c["steps"][0]["metadata"]["hold_sha"] = sha;
            c
        };
        for (now, says) in [
            (
                rewrite(json!("David reads it first"), json!(H1)),
                "\"David reads it first\"",
            ),
            (rewrite(json!("area policy"), json!(H2)), "at 22222222"),
            (rewrite(Value::Null, json!(H1)), "carries no hold now"),
        ] {
            let why = super::judge(&reader, &now, &run, &as_read, "d", "t")
                .await
                .expect_err("another hold is not lifted");
            assert!(why.contains(says), "{says}: {why}");
            assert!(why.contains("\"area policy\" at 11111111"), "{why}");
            assert!(why.contains("Nothing was written"), "{why}");
        }
        // The same hold, as every reader shows it, is the same hold.
        let spaced = rewrite(json!("  area policy "), json!(H1));
        super::judge(&reader, &spaced, &run, &as_read, "d", "t")
            .await
            .expect("same text, same head");
    }

    /// The hold is REQUIRED on the wire: a body that names only the
    /// review is not a release body (422 at the door), so no asker can
    /// lift whatever hold happens to be there.
    #[test]
    fn a_release_body_without_the_hold_it_judged_is_not_one() {
        let bare: Result<ReleaseAsk, _> = serde_json::from_value(json!({"review": REVIEWER}));
        assert!(
            bare.expect_err("refused").to_string().contains("hold"),
            "names the missing field"
        );
        let full: ReleaseAsk = serde_json::from_value(
            json!({"review": REVIEWER, "hold": {"reason": "x", "sha": null}}),
        )
        .expect("a body");
        assert_eq!(full.hold.reason.as_deref(), Some("x"));
    }

    fn ask(head: Option<&str>) -> ReleaseAsk {
        ReleaseAsk {
            review: REVIEWER.into(),
            head: head.map(str::to_string),
            ..ReleaseAsk::default()
        }
    }

    /// THE YARD'S ROAD (backlog ed8e5c85): a request that names no head
    /// is judged at the head the hold was placed at, `by` is the actor
    /// the door stamps, and the one merge body lifts the hold and writes
    /// the record together, as `boss release` always has.
    #[tokio::test]
    async fn a_release_with_no_head_is_judged_at_the_head_the_hold_was_placed_at() {
        let run = reviewer(review_at(
            H1,
            RELEASE,
            "SAFE TO RELEASE WITHOUT DAVID: yes.",
        ));
        let granted = judge(&Advisory, &held_car(), &run, &ask(None), "emp-david", "t")
            .await
            .expect("granted");
        assert_eq!(granted.step_id, STEP);
        assert_eq!(granted.head, H1);
        assert_eq!(granted.patch["hold"], Value::Null);
        let rec = &granted.patch[crate::car::RELEASE];
        assert_eq!(rec["sha"], json!(H1));
        assert_eq!(rec["review"], json!(REVIEWER));
        assert_eq!(rec["verdict"], json!(RELEASE));
        assert_eq!(rec["by"], json!("emp-david"));
        assert_eq!(rec["main_sha"], Value::Null, "the yard reads no main");
        assert_eq!(rec["agent_shell"], json!(false));
        assert!(rec.get("run").is_none());
        // The run's transcript observed a model other than the declared
        // one, and no launcher recorded one: the observation is a
        // cross-check and never the verdict, so the match is unknown
        // (backlog e6b05dd6).
        assert_eq!(rec[REVIEWER_MODEL_KEY]["matches"], Value::Null);
        assert_eq!(rec[REVIEWER_MODEL_KEY]["observed"], json!("opus-5-5"));
    }

    const RUN_ID: &str = "a1a1a1a1-0000-4000-8000-000000000000";
    const BUILDING: &str = "b1b1b1b1-0000-4000-8000-000000000000";

    /// Advisory, plus ONE first record: what a launcher wrote under
    /// [`LAUNCHED_MODEL_KEY`] on [`BUILDING`], signed by `actor`. Every
    /// other read answers as [`Advisory`] does.
    struct Launched {
        value: Value,
        actor: &'static str,
    }

    #[async_trait::async_trait]
    impl ExecutorRecordReader for Launched {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Advisory.release_actor_rows().await
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Advisory.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            if key != LAUNCHED_MODEL_KEY || step.to_string() != BUILDING {
                return Ok(None);
            }
            Ok(Some(crate::first_record::FirstRecord::new(
                boss_core::job::JobId::from_uuid(job),
                boss_core::job::StepId::from_uuid(step),
                key,
                &self.value,
                &boss_core::publisher::EventStamp::new(
                    "jobs.record",
                    boss_core::actor::ActorId::RegisteredAgent(self.actor.into()),
                ),
                uuid::Uuid::from_u128(7),
            )))
        }
    }

    /// A review run with a Building step that declares the launch record
    /// as one written before the claim (as agent-run's protocol does),
    /// declaring `declared` and with a report that observed `observed`.
    fn launched_run(declared: &str, observed: Option<&str>) -> Value {
        let mut run = json!({"id": RUN_ID, "kind": "agent-run",
            "metadata": {"model": declared},
            "steps": [{"id": BUILDING, "spec_slug": BUILDING_SLUG, "status": "completed",
                       "metadata": {"records_before_claim": [LAUNCHED_MODEL_KEY],
                                    "records_before_claim_closed_at": "2026-10-10T00:00:00Z"}}]});
        if let Some(o) = observed {
            run["metadata"][MODEL_OBSERVED_KEY] = json!({"observed": o});
        }
        run
    }

    /// ONLY THE LAUNCHER'S RECORD COUNTS (backlog e6b05dd6, D2 of design
    /// fb9ba887). Each shape a review run is in when it is released:
    #[tokio::test]
    async fn the_reviewer_model_counts_the_launchers_record_and_cross_checks_the_transcript() {
        let said = |reader: Launched, run: Value| async move {
            reviewer_model(&run, &launch_record(&reader, &run).await)
        };
        let codex = |model: &str| Launched {
            value: json!({"model": model, "harness": "codex-exec", "via": "argv --model"}),
            actor: "agent-claude",
        };

        // A launcher started the declared model and the transcript agrees.
        let m = said(
            codex("gpt-6.1-sol"),
            launched_run("gpt-6.1-sol", Some("gpt-6.1-sol")),
        )
        .await;
        assert_eq!(m["launched"], json!("gpt-6.1-sol"));
        assert_eq!(m["launched_by"], json!("agent-claude"));
        assert_eq!(m["matches"], json!(true));
        assert_eq!(m["cross_check"], json!(true));
        assert_eq!(
            m["says"],
            json!("declared gpt-6.1-sol, launched gpt-6.1-sol; observed gpt-6.1-sol")
        );

        // The launch differs from the declaration: `matches` is false
        // whatever the transcript says — the run's report cannot repair
        // what its launcher started.
        let m = said(
            codex("gpt-6.1-sol"),
            launched_run("opus-5-5", Some("opus-5-5")),
        )
        .await;
        assert_eq!(m["matches"], json!(false));
        assert_eq!(m["cross_check"], json!(false));
        assert_eq!(
            m["says"],
            json!(
                "declared opus-5-5, launched gpt-6.1-sol — they DIFFER; observed opus-5-5 — the \
                 transcript DIFFERS from the launch"
            )
        );

        // ...and the other way round: a transcript that disagrees with a
        // launch that matched is a cross-check failure, not a mismatch.
        let m = said(
            codex("opus-5-5"),
            launched_run("opus-5-5", Some("gpt-6.1-sol")),
        )
        .await;
        assert_eq!(m["matches"], json!(true));
        assert_eq!(m["cross_check"], json!(false));

        // Claude Code is handed `opus`, which it resolves itself: the
        // launch pinned no model, so the match is unknown — never true,
        // and never a DIFFER the record cannot stand behind.
        let claude = Launched {
            value: json!({"model": "opus", "via": "the Agent tool call",
                          "subagent_type": "effort-high"}),
            actor: "agent-claude",
        };
        let m = said(claude, launched_run("opus-5-5", Some("opus-5-5"))).await;
        assert_eq!(m["launched"], json!("opus"));
        assert_eq!(m["matches"], Value::Null);
        assert_eq!(m["cross_check"], Value::Null);
        assert_eq!(
            m["says"],
            json!(
                "declared opus-5-5, launch pinned no model (the harness was handed `opus`, which \
                 the rate card does not price, so it chose the model itself); observed opus-5-5"
            )
        );

        // A launcher that handed the harness no model at all (an Agent
        // call naming none inherits one): pinned nothing, decides nothing.
        let m = said(
            Launched {
                value: json!(null),
                actor: "agent-claude",
            },
            launched_run("opus-5-5", Some("gpt-6.1-sol")),
        )
        .await;
        assert_eq!(m["launched"], Value::Null);
        assert_eq!(m["matches"], Value::Null);
        assert!(
            m["says"].as_str().unwrap().contains("was handed none"),
            "{m}"
        );
        // No launcher recorded anything: the transcript alone decides
        // nothing.
        let no_record = reviewer_model(&launched_run("opus-5-5", None), &Ok(None));
        assert_eq!(no_record["matches"], Value::Null);
        assert!(
            no_record["says"]
                .as_str()
                .unwrap()
                .starts_with("declared opus-5-5, launched unknown (no launcher recorded"),
            "{no_record}"
        );
        assert!(
            no_record["says"]
                .as_str()
                .unwrap()
                .ends_with("observed unknown (the run has not reported)"),
            "{no_record}"
        );

        // A RECORD THE DOOR COULD NOT HAVE REFUSED IS NOT A LAUNCH (review
        // fd7f1030 F1). A Building step that does not declare the key as
        // written before the claim — a run admitted under an agent-run
        // version older than the declaration — let the run claim its step
        // and then write `launch.model` itself, signed as the same agent a
        // launcher signs as. The record is there and says the declared
        // model; it counts for nothing.
        let mut claimed = launched_run("opus-5-5", Some("opus-5-5"));
        claimed["steps"][0]["status"] = json!("active");
        claimed["steps"][0]["metadata"] = json!({});
        let m = said(codex("opus-5-5"), claimed).await;
        assert_eq!(m["launched"], Value::Null, "{m}");
        assert_eq!(m["matches"], Value::Null, "{m}");
        assert!(
            m["says"]
                .as_str()
                .unwrap()
                .starts_with("declared opus-5-5, launched unknown (")
                && m["says"].as_str().unwrap().contains("records_before_claim"),
            "{m}"
        );

        // A step that declares the key but that no claim ever closed (third
        // review 85c11887 N2): never claimed, or claimed by a jobs API
        // older than the mark — either way nothing refused a record written
        // after the run began. It counts for nothing either.
        let mut unclosed = launched_run("opus-5-5", Some("opus-5-5"));
        unclosed["steps"][0]["metadata"] =
            json!({crate::records_before_claim::KEY: [LAUNCHED_MODEL_KEY]});
        let m = said(codex("opus-5-5"), unclosed).await;
        assert_eq!(m["launched"], Value::Null, "{m}");
        assert_eq!(m["matches"], Value::Null, "{m}");
        assert!(
            m["says"]
                .as_str()
                .unwrap()
                .contains(crate::records_before_claim::CLAIMED_KEY),
            "{m}"
        );

        // A run with no Building step (a hand-filed one) is unknown with
        // its reason, never an error.
        let bare = reviewer(review_at(H1, RELEASE, ""));
        let read = launch_record(&Advisory, &bare).await;
        assert!(read.is_err(), "{read:?}");
        let m = reviewer_model(&bare, &read);
        assert_eq!(m["matches"], Value::Null);
        assert!(
            m["says"].as_str().unwrap().contains("no building step"),
            "{m}"
        );
    }

    /// It refuses where `boss release` refuses, each in words a reader
    /// can act on: another head, a changes verdict, the builder's shell,
    /// a typed short id, a closed review, and a car with no head at all.
    #[tokio::test]
    async fn the_door_refuses_where_the_cli_refused() {
        let car = held_car();
        let refused = |r: Result<Granted, String>, want: &str| {
            let why = r.expect_err(want);
            assert!(why.contains(want), "{want} in {why}");
        };
        let at_h2 = reviewer(review_at(H2, RELEASE, ""));
        refused(
            judge(&Advisory, &car, &at_h2, &ask(None), "d", "t").await,
            "a review of another head",
        );
        let changes = reviewer(review_at(H1, "changes", ""));
        refused(
            judge(&Advisory, &car, &changes, &ask(None), "d", "t").await,
            "not \"release\"",
        );
        let ok = reviewer(review_at(H1, RELEASE, ""));
        let mut builder = ask(None);
        builder.run = Some(BUILDER.into());
        refused(
            judge(&Advisory, &car, &ok, &builder, "d", "t").await,
            "the run that built car",
        );
        let mut typed = ask(None);
        typed.review = "5eed5eed".into();
        refused(
            judge(&Advisory, &car, &ok, &typed, "d", "t").await,
            "not a full run id",
        );
        let mut closed = held_car();
        closed["steps"][0]["status"] = json!("completed");
        refused(
            judge(&Advisory, &closed, &ok, &ask(None), "d", "t").await,
            "review is completed",
        );
        let mut unbound = held_car();
        unbound["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("hold_sha");
        refused(
            judge(&Advisory, &unbound, &ok, &ask(None), "d", "t").await,
            "records no head",
        );
        // The CLI's forge head wins over the hold's when it names one.
        let granted = judge(&Advisory, &unbound, &ok, &ask(Some(H1)), "d", "t")
            .await
            .expect("the forge head the CLI read");
        assert_eq!(granted.head, H1);
    }

    /// A car reviewed RELEASE at `H1` and then replayed by `boss gate
    /// --rebase` to `H2`, held there, with the patch-id lists the replay
    /// recorded at each head.
    fn rebased_car(read: &[String], now: &[String]) -> Value {
        let mut car = held_car();
        car["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        let patch =
            crate::review_carry::replay_patch(&car, H1, H2, read, now, "boss gate --rebase", "t")
                .expect("a well-formed replay");
        car["metadata"][crate::review_carry::REPLAYED] =
            patch[crate::review_carry::REPLAYED].clone();
        car
    }

    /// The door asked about `car` on the review that read `H1`, whose
    /// immutable source names `H1` too.
    async fn judged_on_the_review_of_h1(car: &Value) -> Result<Granted, String> {
        let ask = ReleaseAsk {
            hold: JudgedHold::of(car),
            ..ask(None)
        };
        let run = reviewer(review_at(H1, RELEASE, ""));
        let (run, record) = attested_source(car, &run, H1);
        let reader = SourceFixture {
            reader: &Advisory,
            record,
        };
        super::judge(&reader, car, &run, &ask, "d", "t").await
    }

    fn pids(ns: &[u8]) -> Vec<String> {
        ns.iter().map(|n| format!("{n:040x}")).collect()
    }

    #[tokio::test]
    async fn release_independence_preserves_the_reviewer_on_an_equivalent_replay() {
        const PEER_RUN: &str = "a5a225e1-07e4-47ce-887e-bcae7ba7fd12";
        let car = rebased_car(&pids(&[1, 2]), &pids(&[1, 2]));
        let held = hold_sha(&car).unwrap();
        let run = reviewer(review_at(H1, RELEASE, ""));
        let expected = crate::eligibility::Reviewer {
            run: REVIEWER.into(),
            actor: REVIEWER_AGENT.into(),
        };
        let reviewers = reviewers_at_held_head(&Advisory, &car, held, std::slice::from_ref(&run))
            .await
            .unwrap();
        assert_eq!(reviewers, vec![expected.clone()]);

        let mut peer = reviewer(review_at(H2, RELEASE, ""));
        peer["id"] = json!(PEER_RUN);
        peer["metadata"]["agent"] = json!("agent-peer");
        let reviewers = reviewers_at_held_head(&Advisory, &car, held, &[run.clone(), peer])
            .await
            .unwrap();
        assert_eq!(reviewers[0], expected);
        assert_eq!(reviewers[1].actor, "agent-peer");

        let changed = rebased_car(&pids(&[1, 2]), &pids(&[1, 3]));
        assert!(
            reviewers_at_held_head(&Advisory, &changed, held, &[run])
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A REVIEW SURVIVES THE GATE'S OWN CLEAN REBASE (backlog aedf1a8d):
    /// car acfe5331, reviewed RELEASE at 71a42f4e and gate-rebased to
    /// cf581ca2, was refused and waited for a second review of the same
    /// commits. The same ordered patch-ids at both heads carry the review;
    /// the release is recorded at the head the car stands on, naming the
    /// head the review read and the list that carried it.
    #[tokio::test]
    async fn a_clean_gate_rebase_carries_the_review() {
        let ids = pids(&[1, 2]);
        let car = rebased_car(&ids, &ids);
        let granted = judged_on_the_review_of_h1(&car)
            .await
            .expect("one ordered patch-id list at both heads");
        assert_eq!(granted.head, H2);
        let rec = &granted.patch[crate::car::RELEASE];
        assert_eq!(rec["sha"], json!(H2), "released at the car's head");
        assert_eq!(rec["reviewed_sha"], json!(H1), "the head the review read");
        assert_eq!(rec["carried"]["from"], json!(H1));
        assert_eq!(rec["carried"]["to"], json!(H2));
        assert_eq!(rec["carried"]["patch_ids"], json!(ids));
    }

    /// Anything but the same ordered list keeps today's refusal, naming
    /// both heads: a replay that resolved a conflict, an added commit, a
    /// dropped commit, a reordered pair, and a car with no replay record.
    #[tokio::test]
    async fn any_other_replay_keeps_the_refusal_naming_both_heads() {
        let read = pids(&[1, 2]);
        let mut cases: Vec<(&str, Value)> = [
            ("a conflict-resolved replay", pids(&[1, 9])),
            ("an added commit", pids(&[1, 2, 3])),
            ("a dropped commit", pids(&[1])),
            ("a reordered pair", pids(&[2, 1])),
        ]
        .into_iter()
        .map(|(case, now)| (case, rebased_car(&read, &now)))
        .collect();
        let mut unrecorded = held_car();
        unrecorded["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        cases.push(("no replay record", unrecorded));
        for (case, car) in cases {
            let why = judged_on_the_review_of_h1(&car).await.expect_err(case);
            assert!(
                why.contains(&format!("reviewed {}", short(H1)))
                    && why.contains(&format!("the car's head is {}", short(H2)))
                    && why.contains("a review of another head is no review of this one"),
                "{case}: {why}"
            );
        }
    }

    /// The yard's row is the door's own answer, plus what a person reads
    /// before pressing it: the verdict, both heads, the SAFE line and the
    /// models.
    #[tokio::test]
    async fn the_rows_decision_is_the_doors_answer() {
        let findings = "## Findings\n### VERDICT: release\n**SAFE TO RELEASE WITHOUT DAVID: yes.** \
                        It narrows the gap.\n";
        let run = reviewer(review_at(H1, RELEASE, findings));
        let d = decision(&Advisory, &held_car(), Ok(&run)).await;
        assert!(d.releasable, "{d:?}");
        assert_eq!(d.refusal, None);
        assert_eq!(d.review.as_deref(), Some(REVIEWER));
        assert_eq!(d.verdict.as_deref(), Some(RELEASE));
        assert_eq!(d.head_matches, Some(true));
        assert_eq!(
            d.safe_line.as_deref(),
            Some("SAFE TO RELEASE WITHOUT DAVID: yes. It narrows the gap.")
        );
        assert_eq!(d.reviewer_model["observed"], json!("opus-5-5"));

        let stale = reviewer(review_at(H2, RELEASE, ""));
        let d = decision(&Advisory, &held_car(), Ok(&stale)).await;
        assert!(!d.releasable);
        assert_eq!(d.head_matches, Some(false));
        assert!(d.refusal.unwrap().contains("another head"));

        let mut undispatched = held_car();
        undispatched["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("agent_run");
        let d = decision(&Advisory, &undispatched, Err("unread".into())).await;
        assert!(!d.releasable);
        assert!(
            d.refusal
                .unwrap()
                .contains("no reviewer has been dispatched")
        );
    }

    /// A HOLD PLACED AFTER A RELEASE IS NOT THE REVIEW'S TO LIFT (review
    /// 4822764d B1). A released car's review step keeps its `release`,
    /// `hold_sha` and `agent_run`; the conductor's red-train hold and a
    /// hand `boss hold` write `hold` alone. Before this, the row read such
    /// a car releasable and Release-all lifted the red-train hold "on
    /// review R", a review that never judged that red. The door now
    /// refuses a release at a head the step already records a release
    /// at, from the row, from Release-all and from the CLI alike, and
    /// names the bare release as the road.
    #[tokio::test]
    async fn a_hold_placed_after_a_release_at_this_head_is_not_the_reviews_to_lift() {
        let run = reviewer(review_at(
            H1,
            RELEASE,
            "SAFE TO RELEASE WITHOUT DAVID: yes.",
        ));
        let earlier = release_record(H1, REVIEWER, "emp-david", "t0", "");
        let held_after = |hold: &str| {
            let mut car = held_car();
            car["steps"][0]["metadata"]["hold"] = json!(hold);
            car["steps"][0]["metadata"][crate::car::RELEASE] = earlier.clone();
            car
        };
        for hold in [
            "held by the conductor: train deadbeef was judged red; rebuild it on current main, \
             re-gate, then boss release it",
            "held for the restart",
        ] {
            let car = held_after(hold);
            for head in [None, Some(H1)] {
                let why = judge(&Advisory, &car, &run, &ask(head), "emp-david", "t")
                    .await
                    .expect_err("a hold placed after the release at this head");
                assert!(why.contains("already records a release at"), "{why}");
                assert!(
                    why.contains("boss release feat/x`"),
                    "names the bare road: {why}"
                );
            }
            let d = decision(&Advisory, &car, Ok(&run)).await;
            assert!(!d.releasable, "the row offers no Release: {d:?}");
            assert!(
                d.refusal.unwrap().contains("not this review's to lift"),
                "the row says why"
            );
        }

        // KEPT: a first release is unaffected (the car carries no release).
        assert!(
            judge(&Advisory, &held_car(), &run, &ask(None), "d", "t")
                .await
                .is_ok()
        );
        // KEPT: a re-review at a new head. The conductor re-held the car at
        // H2 (its new hold_sha) because the release names H1; a review of
        // H2 releases it.
        let mut moved = held_after("conductor re-judge at 222222222222: released at H1");
        moved["steps"][0]["metadata"][crate::car::HOLD_SHA] = json!(H2);
        let at_h2 = reviewer(review_at(H2, RELEASE, ""));
        let granted = judge(&Advisory, &moved, &at_h2, &ask(None), "d", "t")
            .await
            .expect("a review of the new head");
        assert_eq!(granted.head, H2);
        assert!(decision(&Advisory, &moved, Ok(&at_h2)).await.releasable);

        // REFUSED, AND SAYS SO PLAINLY (re-review 6c1788dc N2): the same
        // review asked again at the head it already released names no
        // hold, because none remains.
        let mut done = held_car();
        done["steps"][0]["metadata"]["hold"] = Value::Null;
        done["steps"][0]["metadata"][crate::car::RELEASE] = earlier.clone();
        let why = judge(&Advisory, &done, &run, &ask(Some(H1)), "d", "t")
            .await
            .expect_err("the same review, again, at the same head");
        assert!(
            why.contains("already released at 11111111 on review 5eed5eed; nothing to do"),
            "{why}"
        );
        assert!(
            !why.contains("hold"),
            "names no hold that is not there: {why}"
        );
    }

    /// The merge door's own rule, for a body written onto `md`: a key
    /// sent as null is deleted, any other key is set.
    fn merged(md: &Value, body: &Value) -> Value {
        let mut out = md.as_object().cloned().unwrap_or_default();
        for (k, v) in body.as_object().into_iter().flatten() {
            if v.is_null() {
                out.remove(k);
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Object(out)
    }

    /// THE ROOT UNDER B1 (backlog 6c463c66). A hold written after a
    /// release is judged at no head, because the writer now deletes the
    /// `hold_sha` that release lifted ([`crate::car::hold_body`]). The
    /// head-less request (the yard's row and Release-all) is refused and
    /// told the bare road, as the CLI is at the forge head. The case
    /// that was LIVE on main: a release CARRIED over the dock's replay to
    /// H2 keeps the old `hold_sha` H1, and the yard judged a red-train
    /// hold over it at H1. That missed the B1 rule (no release at H1)
    /// and was granted on its old review, which vouches at H1.
    #[tokio::test]
    async fn a_hold_written_after_a_release_is_judged_at_no_head_and_names_the_bare_road() {
        let run = reviewer(review_at(
            H1,
            RELEASE,
            "SAFE TO RELEASE WITHOUT DAVID: yes.",
        ));
        let red = "held by the conductor: train deadbeef was judged red; rebuild it on current \
                   main, re-gate, then boss release it";
        let mut carried = release_record(H2, REVIEWER, "emp-david", "t0", "m");
        carried["reviewed_sha"] = json!(H1);
        for (release, cli_head) in [
            (release_record(H1, REVIEWER, "emp-david", "t0", ""), H1),
            (carried, H2),
        ] {
            // Released and boarded: no hold, the release, the old head.
            let mut car = held_car();
            let md = &mut car["steps"][0]["metadata"];
            md["hold"] = Value::Null;
            md[crate::car::RELEASE] = release;
            let before = md.clone();
            *md = merged(&before, &crate::car::hold_body(&before, red));
            assert!(md.get(crate::car::HOLD_SHA).is_none(), "{md}");

            let why = judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
                .await
                .expect_err("a hold placed after a release is not the review's to lift");
            assert!(why.contains("placed after its release"), "{why}");
            assert!(
                why.contains("boss release feat/x`"),
                "names the bare road: {why}"
            );
            let d = decision(&Advisory, &car, Ok(&run)).await;
            assert!(!d.releasable, "the row offers no Release: {d:?}");
            assert_eq!(d.head, None, "the row shows no head the hold was judged at");
            // The CLI, at the forge head, meets the B1 rule as before.
            let why = judge(&Advisory, &car, &run, &ask(Some(cli_head)), "d", "t")
                .await
                .expect_err("the same review at the forge head");
            assert!(why.contains("not this review's to lift"), "{why}");
        }
    }

    /// A STEP ALREADY WRITTEN THE OLD WAY. Cars at the dock today may carry
    /// a release carried to H2, the old `hold_sha` H1, and a red-train
    /// hold written as `hold` alone. The same review asked again at the
    /// head it READ is the release it already gave, carried, so it is
    /// refused like one at the head the release names.
    #[tokio::test]
    async fn the_same_review_at_the_head_a_carried_release_read_is_refused() {
        let run = reviewer(review_at(H1, RELEASE, ""));
        let mut car = held_car();
        let md = &mut car["steps"][0]["metadata"];
        let mut carried = release_record(H2, REVIEWER, "emp-david", "t0", "m");
        carried["reviewed_sha"] = json!(H1);
        md[crate::car::RELEASE] = carried;
        md["hold"] = json!("held by the conductor: train deadbeef was judged red");
        let why = judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
            .await
            .expect_err("the carried release's own review, at the head it read");
        assert!(why.contains("not this review's to lift"), "{why}");
        assert!(!decision(&Advisory, &car, Ok(&run)).await.releasable);
    }

    /// THE CONDUCTOR'S OWN ROAD (re-review 6c1788dc B2). When its boarding
    /// check fails at the head the release names, the conductor holds the
    /// car at that same head, keeps the old `release`, and asks for "boss
    /// review, then boss release --review". A FRESH review, dispatched
    /// after that hold, is a new judgement made with the hold in view, so
    /// the door grants it; the bare release would only send the car back
    /// into the check that just failed. Only the SAME review asked again
    /// at that head stays refused (B1).
    #[tokio::test]
    async fn a_fresh_review_after_a_failed_boarding_check_at_the_release_head_releases() {
        const R2: &str = "7e707e70-0000-4000-8000-000000000000";
        let fresh = |sha: &str| {
            let mut r = reviewer(review_at(
                sha,
                RELEASE,
                "SAFE TO RELEASE WITHOUT DAVID: yes.",
            ));
            r["id"] = json!(R2);
            r
        };
        let as_r2 = |head: Option<&str>| ReleaseAsk {
            review: R2.into(),
            head: head.map(str::to_string),
            ..ReleaseAsk::default()
        };

        // Dock::Check: the release's review no longer vouches at H1.
        let mut car = held_car();
        let md = &mut car["steps"][0]["metadata"];
        md[crate::car::RELEASE] = release_record(H1, REVIEWER, "emp-david", "t0", "m");
        md["hold"] = json!(
            "conductor re-judge at 111111111111: its release names review run 5eed5eed, \
             which does not vouch for this head; boss review, then boss release --review"
        );
        md["agent_run"] = json!(R2);
        let r2 = fresh(H1);
        for head in [None, Some(H1)] {
            let granted = judge(&Advisory, &car, &r2, &as_r2(head), "emp-david", "t")
                .await
                .expect("a fresh review of the release's head");
            assert_eq!(granted.record["review"], json!(R2));
            assert_eq!(granted.head, H1);
        }
        assert!(decision(&Advisory, &car, Ok(&r2)).await.releasable);

        // A carried release (H1 replayed to H2) whose same-change proof
        // later fails: held at H2, the head the carried release names.
        let mut car = held_car();
        let md = &mut car["steps"][0]["metadata"];
        let mut carried = release_record(H2, REVIEWER, "emp-david", "t0", "m");
        carried["reviewed_sha"] = json!(H1);
        md[crate::car::RELEASE] = carried;
        md["hold"] = json!(
            "conductor re-judge at 222222222222: waits for a review of this head; boss review, \
             then boss release --review"
        );
        md[crate::car::HOLD_SHA] = json!(H2);
        md["agent_run"] = json!(R2);
        let r2 = fresh(H2);
        for head in [None, Some(H2)] {
            judge(&Advisory, &car, &r2, &as_r2(head), "emp-david", "t")
                .await
                .expect("a fresh review of the carried head");
        }
        assert!(decision(&Advisory, &car, Ok(&r2)).await.releasable);

        // KEPT: the old review, asked again over that hold, is refused.
        let old = reviewer(review_at(H2, RELEASE, ""));
        let mut by_r = car.clone();
        by_r["steps"][0]["metadata"]["agent_run"] = json!(REVIEWER);
        let why = judge(&Advisory, &by_r, &old, &ask(None), "emp-david", "t")
            .await
            .expect_err("the review that already released at H2");
        assert!(why.contains("not this review's to lift"), "{why}");
        // ...and so is that review typed in upper case: the same run.
        let mut upper = ask(None);
        upper.review = REVIEWER.to_ascii_uppercase();
        let why = judge(&Advisory, &by_r, &old, &upper, "emp-david", "t")
            .await
            .expect_err("the same review, upper case");
        assert!(why.contains("not this review's to lift"), "{why}");
    }

    #[test]
    fn an_advisory_result_cannot_supply_or_retarget_a_verified_receipt_reference() {
        let car = json!({"id": CAR, "metadata": {"branch": "feat/x", "agent_run": BUILDER}});
        let eligibility = ExecutorReviewEligibility {
            car: CAR.into(),
            head: H1.into(),
            verified: None,
            original_verdict: None,
            original_receipt: None,
            builder: BuilderActor::default(),
        };
        let mut reviewer = reviewer(review_at(H1, RELEASE, ""));
        assert!(vouches_with_executor(&reviewer, &car, H1, &eligibility).is_ok());
        assert!(vouches_with_executor(&reviewer, &car, H2, &eligibility).is_err());
        reviewer["metadata"][REVIEW_KEY]["executor_binding"] =
            json!({"digest":"self-declared","event_id":REVIEWER});
        assert!(vouches_with_executor(&reviewer, &car, H1, &eligibility).is_err());
        let mut another_car = car.clone();
        another_car["id"] = json!("another-car");
        assert!(vouches_with_executor(&reviewer, &another_car, H1, &eligibility).is_err());
    }

    /// The actor a dispatcher rule's release is stamped with: the
    /// recorded spelling of its wire id `rule:<name>` (the door stamps
    /// `User::ambient_actor`, the same actor the merge event records).
    const RULE_ACTOR: &str = "automation:rule:release-a-held-car-on-its-reviewer-verdict";

    #[tokio::test]
    async fn operator_stop_blocks_automation_but_allows_the_reserved_yard_release() {
        let mut car = held_car();
        car["steps"][0]["metadata"]["operator_stop"] = json!(true);
        let run = reviewer(review_at(H1, RELEASE, ""));
        for actor in [
            RULE_ACTOR,
            "rule:release-a-held-car-on-its-reviewer-verdict",
            "automation:train-conductor",
        ] {
            let why = judge(&Advisory, &car, &run, &ask(None), actor, "t")
                .await
                .expect_err("STOP needs an explicit release");
            assert!(why.contains("operator_stop"), "{why}");
        }
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        let granted = judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
            .await
            .expect("yard request uses inherited hold_sha");
        assert_eq!(granted.head, H1);
        assert_eq!(granted.patch.get("operator_stop"), Some(&Value::Null));
        assert_eq!(granted.expect.get("operator_stop"), Some(&json!(true)));
    }

    /// The agents registry lists one agent, agent-codex; every other read
    /// is [`Advisory`]'s.
    struct CodexRegistered;

    #[async_trait::async_trait]
    impl ExecutorRecordReader for CodexRegistered {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            Ok(vec![json!({"id": "agent-codex", "aliases": []})])
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Advisory.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Advisory.executor_original(job, step, key).await
        }
    }

    /// AN AGENT'S RESERVATION DOES NOT STOP THE VERDICT RULE (backlog
    /// 3fa58e94, David 2026-12-05). b13b8de9 and bab5a69c were reserved for
    /// agent-codex and stood RELEASE at their heads for weeks. The verdict
    /// rule now releases over an agent's reservation; a person's
    /// reservation still binds it, and no other automaton is admitted.
    #[tokio::test]
    async fn the_verdict_rule_releases_over_an_agents_reservation_not_a_persons() {
        assert_eq!(RULE_ACTOR, RELEASE_VERDICT_RULE_ACTOR);
        let run = reviewer(review_at(H1, RELEASE, ""));
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-codex");
        let granted = judge(&CodexRegistered, &car, &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect("the verdict rule releases a car reserved for an agent");
        assert_eq!(granted.head, H1);
        assert_eq!(granted.record["by"], RULE_ACTOR);

        // Another automaton is still refused by the agent's reservation.
        let why = judge(
            &CodexRegistered,
            &car,
            &run,
            &ask(None),
            "automation:train-conductor",
            "t",
        )
        .await
        .expect_err("only the verdict rule is admitted over the reservation");
        assert!(why.contains("reserved for agent-codex"), "{why}");

        // A reservation the agents registry does not list (a person) binds the rule.
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        let why = judge(&CodexRegistered, &car, &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect_err("a person's reservation binds the rule");
        assert!(why.contains("reserved for emp-david"), "{why}");

        // A CHANGES verdict is still no release, reserved or not.
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-codex");
        let changes = reviewer(review_at(H1, "changes", ""));
        assert!(
            judge(
                &CodexRegistered,
                &car,
                &changes,
                &ask(None),
                RULE_ACTOR,
                "t"
            )
            .await
            .is_err()
        );
    }

    /// A STOP WHOSE REVIEW HEAD A REFRESH MOVED IS RELEASED ONLY BY A
    /// REVIEW OF THAT HEAD (backlog 8bd1bcf5, decided 2026-11-11 on review
    /// 2ced79f6 B1). The refresh doors carry `hold_sha` from H1 to H2 under
    /// an operator STOP (`car::hold_follows_head`). The rule may not lift
    /// the STOP at all; a person's head-less release is judged at H2, so
    /// the RELEASE given to H1 before the repair releases nothing, and a
    /// RELEASE of H2 does — writing a record the dock boards only at H2.
    #[tokio::test]
    async fn a_stop_refreshed_to_a_new_head_is_released_only_by_its_review() {
        let mut car = held_car();
        let md = &mut car["steps"][0]["metadata"];
        md["hold"] = json!("operator STOP");
        md[crate::car::OPERATOR_STOP] = json!(true);
        md["hold_sha"] = json!(H2);
        let before_repair = reviewer(review_at(H1, RELEASE, ""));
        let why = judge(
            &Advisory,
            &car,
            &before_repair,
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect_err("a review of the old head releases nothing at the new one");
        assert!(why.contains(&H1[..8]) || why.contains(&H2[..8]), "{why}");
        let of_repair = reviewer(review_at(H2, RELEASE, ""));
        let why = judge(&Advisory, &car, &of_repair, &ask(None), RULE_ACTOR, "t")
            .await
            .expect_err("the rule never lifts a STOP");
        assert!(why.contains("operator_stop"), "{why}");
        let granted = judge(&Advisory, &car, &of_repair, &ask(None), "emp-david", "t")
            .await
            .expect("a person releases on the review of the head the car stands at");
        assert_eq!(granted.head, H2);
        assert_eq!(granted.record["sha"], H2);
        assert_eq!(granted.patch.get("operator_stop"), Some(&Value::Null));
    }

    /// A CAR MARKED FOR A PERSON'S OWN RELEASE WAITS FOR A PERSON (design
    /// 393bdef6 Q1, backlog 0cfc57e6). `boss hold --releaser emp-david`
    /// writes `releaser` on the review step; the release rule asks the
    /// door like anyone else and the JUDGE refuses it, so the refusal is
    /// the door's and no handler carries a second copy of the check. A
    /// named actor still releases without an alias-registry dependency.
    #[tokio::test]
    async fn a_car_marked_for_a_persons_own_release_is_refused_to_a_rule() {
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        let run = reviewer(review_at(H1, RELEASE, ""));
        let why = judge(&Advisory, &car, &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect_err("a rule does not release a car reserved for a person");
        assert!(why.contains("emp-david"), "{why}");
        assert!(why.contains(crate::car::RELEASER), "{why}");
        // The legacy wire spelling is the same automation.
        let legacy = RULE_ACTOR.trim_start_matches("automation:");
        judge(&Advisory, &car, &run, &ask(None), legacy, "t")
            .await
            .expect_err("rule:<name> is the same rule");
        judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
            .await
            .expect("the exact named actor needs no registry");
        for other in ["agent-codex", "emp-another", ""] {
            judge(&Advisory, &car, &run, &ask(None), other, "t")
                .await
                .expect_err("every other actor is refused");
        }
    }

    /// A MARK THAT NAMES NO ONE FAILS CLOSED (review 3af8f7e2 N1). The
    /// mark was read only as a string, so a `releaser` PRESENT in any
    /// other shape — a list, an object, a bool, null, a blank string —
    /// reserved nothing and the rule was GRANTED. `boss hold` writes a
    /// string; any other shape is a hand-written merge whose intent the
    /// judge cannot read, so every actor is refused. Absent is the only
    /// unmarked car.
    #[tokio::test]
    async fn a_releaser_mark_in_any_other_shape_refuses_every_automation() {
        let run = reviewer(review_at(H1, RELEASE, ""));
        for mark in [
            json!(["emp-david"]),
            json!({"id": "emp-david"}),
            json!(true),
            json!(false),
            json!(null),
            json!(""),
            json!("  "),
            json!(7),
        ] {
            let mut car = held_car();
            car["steps"][0]["metadata"][crate::car::RELEASER] = mark.clone();
            for caller in [
                RULE_ACTOR,
                "rule:x",
                "automation:train-conductor",
                "emp-david",
                "agent-codex",
                "",
            ] {
                let why = judge(&Advisory, &car, &run, &ask(None), caller, "t")
                    .await
                    .expect_err("a mark naming no one refuses an automation");
                assert!(why.contains(crate::car::RELEASER), "{mark}: {why}");
            }
        }
    }

    struct ReleaseActors(Option<Vec<Value>>);

    #[tokio::test]
    async fn a_release_freezes_the_reservation_it_judged_in_the_write_precondition() {
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        let run = reviewer(review_at(H1, RELEASE, ""));
        let granted = judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
            .await
            .expect("the named actor");
        assert_eq!(
            granted.expect[crate::car::RELEASER],
            "emp-david",
            "a reservation changed between judge and merge must refuse"
        );
        car["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove(crate::car::RELEASER);
        let unreserved = judge(&Advisory, &car, &run, &ask(None), "agent-codex", "t")
            .await
            .expect("no reservation needs no registry");
        assert_eq!(
            unreserved.expect.get(crate::car::RELEASER),
            Some(&Value::Null),
            "a newly placed reservation must also refuse the old write"
        );
    }

    #[async_trait::async_trait]
    impl ExecutorRecordReader for ReleaseActors {
        async fn review_runs(&self, _: &str) -> Result<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn release_actor_rows(&self) -> Result<Vec<Value>> {
            self.0
                .clone()
                .ok_or_else(|| anyhow!("registry unavailable"))
        }
        async fn job_packet(&self, id: &str) -> Result<Option<Value>> {
            Advisory.job_packet(id).await
        }
        async fn protocol_version(&self, kind: &str, version: i64) -> Result<Option<Value>> {
            Advisory.protocol_version(kind, version).await
        }
        async fn executor_original(
            &self,
            job: uuid::Uuid,
            step: uuid::Uuid,
            key: &str,
        ) -> Result<Option<crate::first_record::FirstRecord>> {
            Advisory.executor_original(job, step, key).await
        }
    }

    #[tokio::test]
    async fn release_alias_authority_comes_only_from_one_native_registry_snapshot() {
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-owner");
        let run = reviewer(review_at(H1, RELEASE, ""));
        let owner =
            json!({"id":"agent-owner","aliases":["owner@login.example","another-owner-alias"]});
        let reader = ReleaseActors(Some(vec![owner.clone()]));
        for by in ["agent-owner", "owner@login.example", "another-owner-alias"] {
            judge(&reader, &car, &run, &ask(None), by, "t")
                .await
                .expect("named or registered alias");
        }
        for by in ["owner", "agent-owner@login.example", "agent-codex", ""] {
            judge(&reader, &car, &run, &ask(None), by, "t")
                .await
                .expect_err("no inferred aliases");
        }
        // The verdict rule is no alias, but since backlog 3fa58e94 (David
        // 2026-12-05) it releases over an AGENT's reservation:
        // the_verdict_rule_releases_over_an_agents_reservation_not_a_persons.
        judge(&reader, &car, &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect("the verdict rule releases over an agent's reservation");
        for reader in [
            ReleaseActors(None),
            ReleaseActors(Some(vec![])),
            ReleaseActors(Some(vec![
                owner.clone(),
                json!({"id":"agent-other","aliases":["owner@login.example"]}),
            ])),
        ] {
            judge(&reader, &car, &run, &ask(None), "owner@login.example", "t")
                .await
                .expect_err("unavailable, missing or ambiguous alias refuses");
            let exact = judge(&reader, &car, &run, &ask(None), "agent-owner", "t").await;
            if reader.0.is_some() {
                exact.expect("exact identity is independent of aliases");
            } else {
                // The RELEASER needs no registry, but telling the car's
                // builder from its reviewer does (backlog 8e97a4ec), and
                // an unread registry tells nothing: refused, not guessed.
                let why = exact.expect_err("no registry, no builder check");
                assert!(why.contains("builder actor could not be read"), "{why}");
            }
        }
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("owner@login.example");
        judge(&reader, &car, &run, &ask(None), "agent-owner", "t")
            .await
            .expect_err("an alias reservation does not delegate back to its agent row");
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-owner");
        let (run, record) = attested_source(&car, &run, H1);
        let reader = SourceFixture {
            reader: &reader,
            record,
        };
        assert!(
            decision_for(&reader, &car, Ok(&run), "another-owner-alias", "t")
                .await
                .releasable
        );
        assert!(
            !decision_for(&reader, &car, Ok(&run), "agent-codex", "t")
                .await
                .releasable
        );
    }

    /// THE ORDINARY WRITE BOUNDARY STAYS STRICT (review f1a05d87 on
    /// 3fa58e94). The step merge and evidence doors ask
    /// [`may_release_as`] and judge no review, so the verdict rule gets
    /// no authority there over an agent's reservation; only a door that
    /// judges the verdict asks [`may_release_on_judged_verdict`].
    #[tokio::test]
    async fn the_ordinary_write_check_binds_the_verdict_rule_to_an_agents_reservation() {
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-codex");
        let why = may_release_as(&CodexRegistered, &car, RULE_ACTOR)
            .await
            .expect_err("an ordinary review-step write judges no verdict");
        assert!(why.contains("reserved for agent-codex"), "{why}");
        may_release_on_judged_verdict(&CodexRegistered, &car, RULE_ACTOR)
            .await
            .expect("a door that judges the verdict admits the rule over an agent");
        // The judged door is no wider for anyone else, nor over a person.
        let why = may_release_on_judged_verdict(&CodexRegistered, &car, "automation:other")
            .await
            .expect_err("only the verdict rule");
        assert!(why.contains("reserved for agent-codex"), "{why}");
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("emp-david");
        let why = may_release_on_judged_verdict(&CodexRegistered, &car, RULE_ACTOR)
            .await
            .expect_err("a person's reservation binds the rule everywhere");
        assert!(why.contains("reserved for emp-david"), "{why}");
        // The owner itself passes both.
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-codex");
        may_release_as(&CodexRegistered, &car, "agent-codex")
            .await
            .expect("the reserved agent releases its own car");
    }

    /// THE RULE'S AUTHORITY OVER AN AGENT'S RESERVATION IS BOUND TO THE RUN
    /// THE REVIEW STEP NAMES (review 68bc1cb7 B1 on 3fa58e94). The
    /// dispatcher compares the verdict's run to the step's `agent_run` on
    /// its own read; the door reads the car again, and a review claim that
    /// moved in between left the vouch and the write fence blind to it, so
    /// the record could say the rule lifted the agent's reservation on a
    /// verdict the step no longer names. The judge now refuses a run the
    /// step does not name, and the write carries that raw edge.
    #[tokio::test]
    async fn the_rule_over_an_agents_reservation_is_bound_to_the_run_the_step_names() {
        const OTHER_RUN: &str = "0be70be7-0000-4000-8000-000000000000";
        let run = reviewer(review_at(H1, RELEASE, ""));
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car::RELEASER] = json!("agent-codex");
        let granted = judge(&CodexRegistered, &car, &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect("granted on the run the step names");
        let fence = granted.expect.as_object().expect("an expectation map");
        assert_eq!(fence.get("agent_run"), Some(&json!(REVIEWER)), "{fence:?}");

        // The claim moved before the door read: the run is not the step's.
        for named in [json!(OTHER_RUN), Value::Null] {
            let mut moved = car.clone();
            moved["steps"][0]["metadata"]["agent_run"] = named.clone();
            let why = judge(&CodexRegistered, &moved, &run, &ask(None), RULE_ACTOR, "t")
                .await
                .expect_err("a run the step no longer names grants nothing");
            assert!(why.contains("reserved for agent-codex"), "{named}: {why}");
            assert!(why.contains("names run"), "{named}: {why}");
        }

        // The claim moves after judgement: the row no longer reads as judged.
        let row = car["steps"][0]["metadata"].clone();
        assert!(crate::step_metadata_write::metadata_still_reads(
            &row, fence
        ));
        let mut moved = row.clone();
        moved["agent_run"] = json!(OTHER_RUN);
        assert!(!crate::step_metadata_write::metadata_still_reads(
            &moved, fence
        ));

        // Ordinary authority is judged as before: the reserved agent itself
        // and the rule on an unreserved car carry no new fence.
        let own = judge(&CodexRegistered, &car, &run, &ask(None), "agent-codex", "t")
            .await
            .expect("the reserved agent releases its own car");
        assert!(own.expect.get("agent_run").is_none(), "{:?}", own.expect);
        let unreserved = judge(&Advisory, &held_car(), &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect("the rule releases an unreserved car");
        assert!(
            unreserved.expect.get("agent_run").is_none(),
            "{:?}",
            unreserved.expect
        );
    }

    /// The refusals the release rule must leave untouched are the
    /// judge's own, asked as the rule: a verdict for a head the hold no
    /// longer names, a CHANGES verdict, and a run with no verdict.
    #[tokio::test]
    async fn the_rule_is_refused_what_any_caller_is_refused() {
        for (run, says) in [
            (
                reviewer(review_at(H2, RELEASE, "")),
                "a review of another head",
            ),
            (reviewer(review_at(H1, "changes", "")), "not \"release\""),
            (
                json!({"id": REVIEWER, "kind": "agent-run", "metadata": {}}),
                "records no review verdict",
            ),
        ] {
            let why = judge(&Advisory, &held_car(), &run, &ask(None), RULE_ACTOR, "t")
                .await
                .expect_err("refused");
            assert!(why.contains(says), "{says}: {why}");
        }
    }

    /// A FOLDED CAR IS RELEASED BY NO ONE (backlog 6e6ab9ac, design
    /// 2f75d67d Q1, David 2026-11-13). The 10-16 slip was a person's
    /// release on a review that vouched, so the refusal binds a person
    /// with a vouching review too — at the door, and in the yard row the
    /// Release control is drawn from, even before a reviewer is
    /// dispatched. The bare door (`may_release_as`, which the step merge
    /// door asks when a write clears the hold) refuses it the same way.
    #[tokio::test]
    async fn a_folded_car_is_released_by_no_one_and_its_row_says_why() {
        let carrier = "a4d3f84e-0000-4000-8000-000000000000";
        let mut car = held_car();
        car["steps"][0]["metadata"][crate::car_fold::FOLDED_INTO] = json!(carrier);
        let run = reviewer(review_at(H1, RELEASE, ""));
        for by in ["emp-david", RULE_ACTOR] {
            let why = judge(&Advisory, &car, &run, &ask(None), by, "t")
                .await
                .expect_err("a folded car is not released");
            assert!(why.contains("folded into car a4d3f84e"), "{by}: {why}");
        }
        let why = may_release_as(&Advisory, &car, "emp-david")
            .await
            .expect_err("the bare door refuses it too");
        assert!(why.contains("--undo"), "{why}");

        let d = decision(&Advisory, &car, Ok(&run)).await;
        assert!(!d.releasable, "{d:?}");
        assert!(d.refusal.unwrap().contains("folded into car a4d3f84e"));
        let mut undispatched = car.clone();
        undispatched["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("agent_run");
        let d = decision(&Advisory, &undispatched, Err("unread".into())).await;
        assert!(
            d.refusal.unwrap().contains("folded into car a4d3f84e"),
            "the row names the fold, not a missing reviewer"
        );

        // Undone, the same car releases as before — and the release it
        // grants is judged on there being no fold, so a fold that lands
        // between this judgement and its write refuses the write
        // (review e1dfd7f8 P1).
        car["steps"][0]["metadata"][crate::car_fold::FOLDED_INTO] = Value::Null;
        let granted = judge(&Advisory, &car, &run, &ask(None), "emp-david", "t")
            .await
            .expect("an undone fold releases as any held car");
        assert_eq!(
            granted.expect.get(crate::car_fold::FOLDED_INTO),
            Some(&Value::Null),
            "{:?}",
            granted.expect
        );
    }

    /// THE ONE HAPPY PATH: an unmarked held car whose dispatched
    /// reviewer recorded RELEASE at the head the hold names is released
    /// to the rule, and the record credits the rule, never a person.
    #[tokio::test]
    async fn an_unmarked_car_is_released_to_the_rule_and_credited_to_it() {
        let run = reviewer(review_at(H1, RELEASE, ""));
        let granted = judge(&Advisory, &held_car(), &run, &ask(None), RULE_ACTOR, "t")
            .await
            .expect("granted");
        assert_eq!(granted.head, H1);
        assert_eq!(granted.patch["hold"], Value::Null);
        assert_eq!(granted.patch[crate::car::RELEASE]["by"], json!(RULE_ACTOR));
        assert_eq!(
            granted.patch[crate::car::RELEASE]["review"],
            json!(REVIEWER)
        );
    }

    /// The login the builder signed the car with (`built_by`), which the
    /// registry ties to [`BUILDER_AGENT`], the id its runs carry.
    const BUILDER_LOGIN: &str = "builder@login.example";

    fn registry() -> Vec<Value> {
        vec![
            json!({"id": BUILDER_AGENT, "aliases": [BUILDER_LOGIN]}),
            json!({"id": REVIEWER_AGENT, "aliases": ["reviewer@login.example"]}),
        ]
    }

    #[tokio::test]
    async fn review_identity_diagnostic_uses_the_actual_actor_reader_and_marks_unknowns() {
        let car = built_by(BUILDER_LOGIN);
        let reader = ReleaseActors(Some(registry()));
        let builder = read_builder_actor(&reader, &car).await.unwrap();
        for (actor, expected) in [
            (BUILDER_AGENT, "refused"),
            (BUILDER_LOGIN, "refused"),
            (REVIEWER_AGENT, "passes-actor-check-only"),
        ] {
            let run = run_as(json!({"agent": actor}));
            let evidence = review_identity_diagnostic(&car, Some(&run), Ok(&builder));
            assert_eq!(evidence["actor_check"], expected);
            assert_eq!(builder.independent(&run).is_ok(), expected != "refused");
            // The latest editor: the agent of the car's last green's run
            // (backlog 72756166), the seat `built_by` signed as.
            assert_eq!(evidence["builder_asserted_actor"], BUILDER_AGENT);
            assert_eq!(evidence["builder_registered_ids"], json!([BUILDER_AGENT]));
            assert_eq!(evidence["authenticated_principal"], "unknown");
            assert_eq!(
                evidence["native_binding"],
                "unavailable: not read by this diagnostic"
            );
        }
        let absent = review_identity_diagnostic(&car, None, Ok(&builder));
        assert_eq!(
            absent["actor_check"],
            "not-judged: no reviewer run supplied"
        );
        let unknown = review_identity_diagnostic(&car, None, Err("registry unavailable"));
        assert_eq!(unknown["actor_check"], "unknown");
        assert_eq!(unknown["builder_registered_ids"], Value::Null);
        assert_eq!(unknown["reason"], "registry unavailable");
    }

    #[tokio::test]
    async fn review_identity_diagnostic_is_bounded_and_never_turns_actor_separation_into_release() {
        let car = built_by(BUILDER_LOGIN);
        let mut rows = registry();
        rows.push(json!({"id":"ambiguous-builder", "aliases":[BUILDER_LOGIN]}));
        let builder = read_builder_actor(&ReleaseActors(Some(rows)), &car)
            .await
            .unwrap();
        let mut run = run_as(json!({"agent":REVIEWER_AGENT, "credential":"never copy this"}));
        run["metadata"]["review"] = review_at(H1, RELEASE, "");
        let evidence = review_identity_diagnostic(&car, Some(&run), Ok(&builder));
        assert_eq!(
            evidence["builder_registered_ids"],
            json!([BUILDER_AGENT, "ambiguous-builder"])
        );
        assert_eq!(evidence["actor_check"], "passes-actor-check-only");
        assert_eq!(
            evidence["complete_review_eligibility"],
            "not judged by this diagnostic"
        );
        assert!(
            vouches_inner(&run, &car, H2, &builder)
                .unwrap_err()
                .contains("head")
        );
        assert!(!evidence.to_string().contains("never copy this"));
        let long = "x".repeat(100_000);
        let evidence = review_identity_diagnostic(&car, Some(&run), Err(&long));
        assert!(evidence.to_string().len() < 4096);
        assert_eq!(evidence["reason"], "unavailable: exceeds diagnostic bound");
        let missing = json!({"metadata":{"agent_run":BUILDER}});
        let error = read_builder_actor(&ReleaseActors(None), &missing)
            .await
            .unwrap_err();
        let evidence = review_identity_diagnostic(&missing, Some(&run), Err(&error.to_string()));
        assert_eq!(evidence["actor_check"], "unknown");
    }

    #[tokio::test]
    async fn review_identity_diagnostic_names_manual_filers() {
        let car = built_by(BUILDER_LOGIN);
        let builder = read_builder_actor(&ReleaseActors(Some(registry())), &car)
            .await
            .unwrap();
        for (filer, expected) in [
            (BUILDER_LOGIN, "refused"),
            ("reviewer@login.example", "passes-actor-check-only"),
        ] {
            let run = run_as(json!({"agent":REVIEWER_AGENT,"opened_by":filer}));
            let evidence = review_identity_diagnostic(&car, Some(&run), Ok(&builder));
            assert_eq!(evidence["actor_check"], expected);
            assert_eq!(builder.independent(&run).is_ok(), expected != "refused");
            assert_eq!(evidence["reviewer_recorded_filer"], filer);
        }
    }

    #[tokio::test]
    async fn review_identity_diagnostic_marks_an_unread_registry_unavailable() {
        let manual_car = json!({"kind":"ship-a-change", "metadata":{}});
        let builder = read_builder_actor(&ReleaseActors(None), &manual_car)
            .await
            .unwrap();
        let evidence = review_identity_diagnostic(&manual_car, None, Ok(&builder));
        assert_eq!(evidence["builder_registered_ids"], Value::Null);
        let car = built_by(BUILDER_LOGIN);
        let builder = read_builder_actor(&ReleaseActors(Some(vec![])), &car)
            .await
            .unwrap();
        let evidence = review_identity_diagnostic(&car, None, Ok(&builder));
        assert_eq!(evidence["builder_registered_ids"], json!([]));
    }

    #[tokio::test]
    async fn review_identity_diagnostic_does_not_claim_an_unread_registry_snapshot() {
        let manual_car = json!({"kind":"ship-a-change", "metadata":{}});
        let builder = read_builder_actor(&ReleaseActors(None), &manual_car)
            .await
            .unwrap();
        let evidence = review_identity_diagnostic(&manual_car, None, Ok(&builder));
        assert!(
            !evidence["basis"]
                .as_str()
                .unwrap()
                .contains("one registry snapshot")
        );
        let car = built_by(BUILDER_LOGIN);
        let unavailable =
            review_identity_diagnostic(&car, None, Err("read stopped before registry"));
        assert!(
            !unavailable["basis"]
                .as_str()
                .unwrap()
                .contains("one registry snapshot")
        );
    }

    fn built_by(by: &str) -> Value {
        let mut car = held_car();
        car["metadata"][crate::car::BUILT_BY] = json!(by);
        car
    }

    /// A RELEASE review run whose identity keys are exactly `md`.
    fn run_as(md: Value) -> Value {
        let mut run = reviewer(review_at(H1, RELEASE, ""));
        let keys = run["metadata"].as_object_mut().expect("metadata");
        keys.remove("agent");
        for (k, v) in md.as_object().expect("an object") {
            keys.insert(k.clone(), v.clone());
        }
        run
    }

    /// A BUILDER'S REVIEW IS NO REVIEW, FROM ANY RUN OF ITS OWN (backlog
    /// 8e97a4ec, review 5775e4cd). Every check here compared RUNS, so a
    /// builder that filed a second run by hand, recorded RELEASE in it
    /// and asked the door, released its own car: that run never met the
    /// review claim door, the one place the builder ACTOR was refused
    /// (2b927025). The door now refuses a review run whose agent is the
    /// builder in any spelling the registry ties to it, and a hand-filed
    /// run its builder filed, whatever agent it names; another actor's
    /// review, and a dispatched one whose dispatcher was the builder,
    /// still release.
    #[tokio::test]
    async fn a_hand_filed_review_run_of_the_builders_own_agent_does_not_release_its_car() {
        let reader = ReleaseActors(Some(registry()));
        let car = built_by(BUILDER_LOGIN);
        for agent in [BUILDER_AGENT, BUILDER_LOGIN, "Builder@Login.Example"] {
            let why = judge(
                &reader,
                &car,
                &run_as(json!({"agent": agent})),
                &ask(None),
                "emp-david",
                "t",
            )
            .await
            .expect_err(agent);
            assert!(
                why.contains("8e97a4ec") && why.contains(BUILDER_AGENT),
                "{agent}: {why}"
            );
        }
        // Filed by the builder by hand, naming another agent: still its own.
        let why = judge(
            &reader,
            &car,
            &run_as(json!({"agent": REVIEWER_AGENT, "opened_by": BUILDER_AGENT})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect_err("the builder's own filing");
        assert!(why.contains(BUILDER_AGENT), "{why}");
        // A run that names no one cannot be told from the builder.
        let why = judge(
            &reader,
            &car,
            &run_as(json!({})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect_err("no agent, no filer");
        assert!(why.contains("names no agent and no filer"), "{why}");
        // The pure form refuses the builder's recorded spelling too.
        assert!(vouches(&run_as(json!({"agent": BUILDER_LOGIN})), &car, H1).is_err());

        // Another actor's review releases it.
        judge(
            &reader,
            &car,
            &run_as(json!({"agent": REVIEWER_AGENT, "opened_by": "emp-david"})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect("another actor's review releases the car");
        // Dispatched to another agent by the builder's session: the
        // dispatcher files the run, the agent reviews (and the claim door
        // already refused the builder that step).
        judge(
            &reader,
            &car,
            &run_as(json!({"agent": REVIEWER_AGENT, "opened_by": BUILDER_AGENT,
                           "packet": CAR, "step": crate::car::REVIEW_SLUG})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect("a dispatched review is its agent's");
    }

    /// NO `built_by`, THE BUILDER RUN'S AGENT (backlog 8e97a4ec; the
    /// auto-park cars of 30bf3109 record none). The conductor's re-judge
    /// and the door both read it, through `vouches_with_executor`; a
    /// builder run the system of record does not serve refuses, since
    /// the answer an absent builder gives is "independent".
    #[tokio::test]
    async fn a_car_with_no_built_by_is_judged_by_its_builder_runs_agent() {
        let reader = ReleaseActors(Some(registry()));
        let car = held_car();
        assert_eq!(
            builder_actor(&car, Some(&builder_run_packet())),
            Some(BUILDER_AGENT)
        );
        assert_eq!(builder_actor(&car, None), None);
        let mut another = builder_run_packet();
        another["id"] = json!(REVIEWER);
        assert_eq!(
            builder_actor(&car, Some(&another)),
            None,
            "only the run the car names is its builder"
        );
        for (agent, independent) in [
            (BUILDER_AGENT, false),
            (BUILDER_LOGIN, false),
            (REVIEWER_AGENT, true),
        ] {
            let (run, record) = attested_source(&car, &run_as(json!({"agent": agent})), H1);
            let source = SourceFixture {
                reader: &reader,
                record,
            };
            let executor = read_executor_eligibility(&source, &run, &car, H1)
                .await
                .expect("eligibility read");
            let vouched = vouches_with_executor(&run, &car, H1, &executor);
            assert_eq!(vouched.is_ok(), independent, "{agent}: {vouched:?}");
        }
        let mut lost = held_car();
        lost["metadata"]["agent_run"] = json!(RUN_ID);
        let why = judge(
            &reader,
            &lost,
            &reviewer(review_at(H1, RELEASE, "")),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect_err("an unread builder run");
        assert!(why.contains("not in the system of record"), "{why}");
    }

    /// THE LATEST EDITOR, AT EVERY DOOR (backlog 72756166, decision
    /// 197882a9). Measured 2026-12-09 on car 465dff41: built by claude@,
    /// repaired by agent-claude-b, so its last green's run is B's. The
    /// claim door admitted claude@ to its review (it reads the latest
    /// editor), and `boss review --verdict release` then refused claude@
    /// as the car's `built_by`: a whole review run spent for a verdict it
    /// might not record. Here seat B ([`REVIEWER_AGENT`], signed
    /// `reviewer@login.example`) built the car and seat A
    /// ([`BUILDER_AGENT`]) ran its last green: A is refused and B admitted
    /// at the claim, the verdict (`boss review`'s predicate,
    /// [`read_builder_actor`] then [`BuilderActor::independent`]) and the
    /// release door alike.
    #[tokio::test]
    async fn a_repaired_car_is_reviewed_by_its_earlier_editor_at_claim_verdict_and_release() {
        let reader = ReleaseActors(Some(registry()));
        let car = built_by("reviewer@login.example");
        let seat_a = [BUILDER_AGENT, BUILDER_LOGIN];
        let seat_b = [REVIEWER_AGENT, "reviewer@login.example"];

        // The claim door's predicate, over the run it reads.
        let mut job = boss_core::job::Job::new(
            crate::regions::CAR_KIND,
            boss_core::job::Subject::new("custom", "bosspipeline"),
            "A car",
            "emp-david",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(),
        );
        job.metadata = car["metadata"].clone();
        let mut step = boss_core::job::Step::new(job.id, "task", "review", 1);
        step.metadata = json!({crate::agent_spec::PROFILE_KEY: "reviewer"});
        let run = crate::eligibility::RunFact::Read(Some(BUILDER_AGENT));
        let claim = |seat: [&str; 2]| {
            crate::eligibility::review_refusal(&job, &step, run, |id| seat.contains(&id))
        };
        assert!(claim(seat_a).is_some(), "the latest editor is refused");
        assert_eq!(claim(seat_b), None, "the earlier editor is offered");

        // The verdict door.
        let builder = read_builder_actor(&reader, &car).await.expect("read");
        for agent in seat_a {
            let why = builder
                .independent(&run_as(json!({"agent": agent})))
                .expect_err(agent);
            assert!(why.contains("197882a9"), "{agent}: {why}");
        }
        for agent in seat_b {
            builder
                .independent(&run_as(json!({"agent": agent})))
                .unwrap_or_else(|why| panic!("{agent}: {why}"));
        }

        // The release door.
        let why = judge(
            &reader,
            &car,
            &run_as(json!({"agent": BUILDER_AGENT})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect_err("the latest editor's review");
        assert!(why.contains("197882a9"), "{why}");
        judge(
            &reader,
            &car,
            &run_as(json!({"agent": REVIEWER_AGENT})),
            &ask(None),
            "emp-david",
            "t",
        )
        .await
        .expect("the earlier editor's review releases the car");

        // A run the record does not serve leaves `built_by` the latest
        // editor, as the claim door reads it (RunFact::Read(None)).
        let mut unserved = car.clone();
        unserved["metadata"]["agent_run"] = json!(RUN_ID);
        let builder = read_builder_actor(&reader, &unserved).await.expect("read");
        assert!(
            builder
                .independent(&run_as(json!({"agent": REVIEWER_AGENT})))
                .is_err()
        );
        builder
            .independent(&run_as(json!({"agent": BUILDER_AGENT})))
            .expect("not the latest editor");
    }
}
