//! `jobs.changes_return_the_build` — a reviewer's CHANGES verdict on a
//! car returns its item's `build` step to its STATION at once, as its
//! repair, named to nobody (backlog c2b21676, part 2 of eb86a174 "the
//! factory routes stranded work itself"; named to nobody since efe5454e).
//!
//! WHY. A CHANGES verdict woke only `jobs.release_on_review`, whose door
//! refuses it and records the refusal on the car's review step. The
//! item's build stayed ACTIVE on the actor that had dispatched it, naming
//! a builder run that had already landed on its green, so the repair the
//! door admits (`boss dispatch <item>` reads a current CHANGES as the
//! car's REPAIR and briefs its findings verbatim) waited for a conductor
//! to read the car. Measured 2026-11-15 20:04Z: review run cc5a878a
//! asked for changes on car 1d5379b5, and item 76f89301's build stood
//! active on agent-claude, its run e5191d86 closed.
//!
//! AT ITS STATION, NAMED TO NOBODY (backlog efe5454e, David 2026-12-17:
//! "We aren't supposed to be queuing jobs at actors except when they are
//! actually the only possible actor that can complete the job"). From
//! be65f8ef (2026-12-12) to efe5454e this return NOMINATED the build to
//! the car's builder seat, to cut the wait from CHANGES to repair start.
//! A repair is work any eligible builder can do, so the name reserved it
//! to one seat whether or not that seat was working: on 2026-12-17 the
//! four repairs 79a3f319, d13c6642, 4d416279 and 70c640ba went to
//! agent-claude, whose seat had been switched off since 17:57Z, while
//! agent-claude-b was free; a hand returned them at 00:40Z and the hourly
//! sweep named them to the same seat again at 01:00Z. Now the build is
//! released and noted and nothing else: it waits READY and nobody's at
//! its station, where the station queue ranks a returned repair ahead of
//! fresh work of its rank (`station_queue::order_owed_first`) and any
//! eligible seat's `boss dispatch --next` takes it. Who may take it is
//! judged by the claim and repair doors when a seat takes the step.
//! The return itself does not read the agents registry.
//!
//! THE REPAIR DOOR'S FACTS, read before anything is written
//! ([`owed_item`]): the car is open and its review has not been released,
//! the verdict is from that step's reviewer of record (the run it names,
//! else the run its claim was freed from) and not the car's builder run, it read the
//! head a review binding stands at when one exists, and the car answers an item as
//! `backlog_item` or `partial_item`, the links the repair door follows.
//! Head selection and the released-review guard are shared with
//! that door. An unbound candidate records `requires_forge_head_check`:
//! this handler has observed no forge head and grants no repair authority.
//! At claim the door judges it at the head the car's green vouches for,
//! else at the forge read twice, and refuses a stale candidate.
//!
//! THE WRITES ([`plan`]). An ACTIVE build whose run edge names no open
//! run is RELEASED (`jobs_reclaim_abandoned_step::release_put`), judged
//! against the edge as read so a repair dispatched in between is left
//! as it stands; then the [`NOTE_KEY`] note lands through the step merge
//! door. A READY build is noted. The release goes FIRST and the note
//! LAST, so a note on the step says the release landed: an ACTIVE step
//! already carrying this review's note was taken AFTER the return, and is
//! never released again; a release whose note failed to land is finished
//! by a redelivery, which finds the step ready and writes the note. A
//! READY build already carrying this verdict's note is done: it waits
//! where any eligible builder pulls it, and nothing is written again.
//! Neither write names anyone or touches a `nomination_requested` record
//! a hand left: the release puts the holder back to nobody, and the
//! note, which records whom the release freed and when, is the claim-
//! ended record (`step_release::CLAIM_ENDED_RECORDS`) that makes an
//! earlier nomination read as used.
//!
//! WHAT IT LEAVES, logged and unwritten: a car not owed the repair
//! (each fact names itself), an item or build not open, and a build
//! whose run edge names an OPEN run — a repair already running, or the
//! builder's own run not yet reported (the reviewer run's later writes,
//! its report and its landing, fire the rule again).

use super::common::{
    Judged, dispatcher_reader_header, sim_origin_value, write_json, write_json_expecting,
};
use super::jobs_reclaim_abandoned_step::release_put;
use super::jobs_release_on_review::refuses_for_good;
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::car_release;
use serde_json::{Map, Value as Json, json};
use std::sync::Arc;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.changes_return_the_build";

/// Where the return's evidence lands on the item's build step — not the
/// reclaim's `reclaimed`, the hand verb's `released`, the urgent watch's
/// `released_unrun` or the stranded-review return's
/// `returned_to_station`, so a reader can tell which door moved it.
/// One definition, in boss-jobs, because the station queue reads it to
/// rank a returned repair ahead of fresh work (backlog 205ce78a).
pub const NOTE_KEY: &str = boss_jobs::station_queue::RETURNED_FOR_CHANGES;

/// The item's step a car is built on (`backlog-item.toml`'s `build`).
const ITEM_BUILD_SLUG: &str = "build";

/// The run edge `boss dispatch` writes on the step it dispatches.
pub(crate) const EDGE_KEY: &str = "agent_run";

pub(crate) fn text<'a>(v: &'a Json, pointer: &str) -> &'a str {
    v.pointer(pointer)
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

pub(crate) fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

pub(crate) use boss_jobs::changes_alarm_retirement::{Changes, changes_of};

/// PURE: the item whose build is owed the repair of `car` on `changes`,
/// by the facts the repair door stands on (module doc); `Err` names the
/// fact that failed.
pub(crate) fn owed_item(car: &Json, changes: &Changes) -> Result<String, String> {
    let id = short(text(car, "/id"));
    let status = text(car, "/status");
    if status != "open" {
        return Err(format!("car {id} is {status:?}, not open"));
    }
    // The door's first fact (`changes_review` in the CLI's dispatch asks
    // it): the review step is still open, so the car stands at the dock.
    // A CHANGES landing after boarding was routed here and then refused
    // at the door (review d109ceeb N1).
    car_release::holdable(car)?;
    if boss_jobs::car::released_review(car).is_some() {
        return Err(format!(
            "car {id}'s review was released, so no review repair is owed"
        ));
    }
    // THE REVIEWER OF RECORD, NOT ONLY THE STEP'S CURRENT RUN (backlog
    // ab1b663a). A CHANGES stands on the run the review step names now or,
    // once that claim is freed, on `released.from_run`
    // (`car_release::verdict_stands`, backlog 091ed832), and the repair
    // door reads the same run (`review_of_this_car` in the CLI). Asked of
    // the current run alone, car 360f2842 stood twelve hours at review
    // 8f590dfb's CHANGES after its claim was freed, alarmed "not returned
    // … dispatched to (none)", and waited for nobody. A step freed from
    // another run, or from none, still returns nothing.
    let run = changes.run.as_str();
    let of_record = car_release::reviewer_of_record(car);
    if !of_record.is_some_and(|r| r.eq_ignore_ascii_case(run)) {
        return Err(format!(
            "run {} is not the reviewer of record of car {id}'s review step ({})",
            short(run),
            of_record.map_or("none", short)
        ));
    }
    if car_release::builder_run(car) == Some(run) {
        return Err(format!("run {} built car {id}", short(run)));
    }
    if let boss_jobs::car::RepairHead::Held(held_at) = boss_jobs::car::repair_head(car)
        && held_at != changes.head
    {
        return Err(format!(
            "the verdict read {}, and car {id}'s hold stands at {} — the repair is in and owes a \
             review",
            short(&changes.head),
            short(held_at)
        ));
    }
    // The closing edge, else the piece's (backlog 390f9e55): a car built
    // for part of an item is owed its repair as much as the last car is.
    let item = [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
        .into_iter()
        .map(|key| text(car, &format!("/metadata/{key}")))
        .find(|item| !item.is_empty())
        .unwrap_or_default();
    if item.is_empty() {
        return Err(format!(
            "car {id} names no `{}` or `{}`, the links the repair door follows",
            boss_jobs::car::BACKLOG_ITEM,
            boss_jobs::car::PARTIAL_ITEM
        ));
    }
    Ok(item.to_string())
}

/// What the rule does with the item's build step.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan<'a> {
    /// Not this rule's to move, with why.
    Leave(String),
    /// Already at its station: the note.
    Note(&'a Json),
    /// Held: release it, unless its run edge names an open run.
    Release {
        step: &'a Json,
        edge: Option<&'a str>,
    },
}

impl<'a> Plan<'a> {
    /// A build already READY can carry a standing assignment. The note
    /// records the holder we read; the return writes no assignment.
    pub(crate) fn ready_holder(&self) -> Option<&'a str> {
        match self {
            Self::Note(step) => Some(text(step, "/assignee_id")).filter(|h| !h.is_empty()),
            _ => None,
        }
    }
}

/// PURE: does `step` already carry this verdict's note?
pub(crate) fn noted(step: &Json, changes: &Changes) -> bool {
    let note = format!("/metadata/{NOTE_KEY}");
    step.pointer(&note)
        .is_some_and(|n| text(n, "/review") == changes.run && text(n, "/head") == changes.head)
}

/// PURE: the item's `build` step, the one a car is built on.
pub(crate) fn build_step(item: &Json) -> Option<&Json> {
    item.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .find(|s| text(s, "/spec_slug") == ITEM_BUILD_SLUG)
}

/// PURE: the plan for `item`'s build on `changes` (module doc): the
/// shared plan, done once the step carries this verdict's note. A build
/// this verdict returned that still stands READY and nobody's is left as
/// it is: it waits where any eligible builder pulls it (efe5454e; until
/// then it was owed a nomination to the builder's seat).
pub(crate) fn plan<'a>(item: &'a Json, changes: &Changes) -> Plan<'a> {
    plan_by(item, |step| noted(step, changes))
}

/// PURE: the plan for `item`'s build, where `done` says whether the step
/// already carries THIS return's note — the one fact that differs between
/// the returns that share it (a CHANGES verdict here, a dock red in
/// `jobs_dock_red_returns_the_build`, backlog 8f3d731a).
pub(crate) fn plan_by<'a>(item: &'a Json, done: impl Fn(&Json) -> bool) -> Plan<'a> {
    let id = short(text(item, "/id"));
    let status = text(item, "/status");
    if status != "open" {
        return Plan::Leave(format!("item {id} is {status:?}, not open"));
    }
    let Some(step) = build_step(item) else {
        return Plan::Leave(format!("item {id} has no `{ITEM_BUILD_SLUG}` step"));
    };
    let done = done(step);
    match text(step, "/status") {
        "ready" if done => Plan::Leave("already returned for this verdict".into()),
        "ready" => Plan::Note(step),
        // The note follows the release, so a held step carrying it was
        // taken after the return: that holder's, never released again.
        "active" if done => Plan::Leave(
            "returned for this verdict, and claimed again since: the holder's to answer".into(),
        ),
        "active" => Plan::Release {
            step,
            edge: Some(text(step, &format!("/metadata/{EDGE_KEY}"))).filter(|e| !e.is_empty()),
        },
        other => Plan::Leave(format!("item {id}'s build is {other:?}, not open")),
    }
}

/// PURE: the merge that records the return on the item's build step.
/// The review's findings stay on the review run, the one place they are
/// written; the repair brief prints them. It names no seat: the build
/// waits at its station for any eligible builder (efe5454e).
pub(crate) fn note_body(
    car: &Json,
    item: &str,
    changes: &Changes,
    released: Option<&str>,
    ready_holder: Option<&str>,
    at: Option<&str>,
    rule: &str,
) -> Json {
    let builder_run = car_release::builder_run(car);
    let built_by = Some(text(car, "/metadata/built_by")).filter(|b| !b.is_empty());
    let routing = match ready_holder {
        Some(holder) => format!(
            "the build was already ready and {holder} retains the existing assignment"
        ),
        None => "the build is back at its station as its repair, named to nobody, for any eligible builder to take".to_string(),
    };
    json!({ NOTE_KEY: {
        "review": changes.run,
        "car": text(car, "/id"),
        "branch": text(car, "/metadata/branch"),
        "head": changes.head,
        "requires_forge_head_check": matches!(boss_jobs::car::repair_head(car), boss_jobs::car::RepairHead::NeedsForge),
        "builder_run": builder_run,
        "built_by": built_by,
        "released": released,
        "at": at,
        "rule": rule,
        "why": format!(
            "review run {} asked for changes on car {} at {}. For this repair, {routing}. \
             `boss dispatch {item}` rechecks the review binding, \
             else the head the car's green vouches for, else the current forge head, before \
             admitting its REPAIR on its own branch; \
             the brief carries the review's findings verbatim (built by {})",
            short(&changes.run),
            short(text(car, "/id")),
            short(&changes.head),
            built_by.or(builder_run).unwrap_or("an unrecorded builder"),
        ),
    }})
}

pub struct JobsChangesReturnTheBuild {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsChangesReturnTheBuild {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: crate::handlers::common::api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }
}

/// `GET {jobs}/api/jobs/{id}` as the dispatcher's reader: the row, or
/// `None` for a 404 (the packet is gone). A refusal for good is
/// permanent; anything else not 2xx is retried.
pub(crate) async fn read_job(
    client: &boss_core::machine_token::Client,
    base: &str,
    id: &str,
) -> Result<Option<Json>, HandlerError> {
    let url = format!("{base}/api/jobs/{id}");
    let resp = client
        .get(&url)
        .header("x-boss-user", dispatcher_reader_header())
        .header("x-sim-origin", sim_origin_value())
        .send()
        .await
        .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let said = format!(
            "GET {url} returned {status}: {}",
            resp.text().await.unwrap_or_default()
        );
        return Err(if refuses_for_good(status) {
            HandlerError::Permanent(said)
        } else {
            HandlerError::Downstream(said)
        });
    }
    let body = resp
        .json()
        .await
        .map_err(|e| HandlerError::Downstream(format!("GET {url} is not JSON: {e}")))?;
    // A 200 that is not a job is a bad answer, never "the job" (backlog
    // 602640e1); only the 404 above means absent.
    super::common::row_or_refuse(body, &format!("GET {url}"))
        .map(Some)
        .map_err(HandlerError::Downstream)
}

/// What a return did with the item's build.
#[derive(Debug, PartialEq)]
pub(crate) enum Returned {
    /// Nothing written, with why.
    Left(String),
    /// The note landed; `released` names the holder a release took the
    /// step from, `None` when it was already at its station.
    Noted { released: Option<String> },
}

/// Carry out `plan` on `item_id`'s build — the release (judged on the run
/// edge as read), then the note `note(released)` builds — for every
/// return that sends an item's build back (module doc, THE WRITES). An
/// open run on the edge, or a step that moved between the read and the
/// release, leaves it. Nobody is named: the build waits at its station
/// (efe5454e).
pub(crate) async fn return_build(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
    item_id: &str,
    plan: Plan<'_>,
    note: impl FnOnce(Option<&str>) -> Json,
) -> Result<Returned, HandlerError> {
    let (step, released) = match plan {
        Plan::Leave(why) => return Ok(Returned::Left(why)),
        Plan::Note(step) => (step, None),
        Plan::Release { step, edge } => {
            // An unreadable or vanished run is read as open: the step is
            // left rather than taken on a guess.
            if let Some(run) = edge
                && read_job(client, base, run)
                    .await?
                    .is_none_or(|r| text(&r, "/status") != "closed")
            {
                return Ok(Returned::Left(format!("its run {} is open", short(run))));
            }
            // Judged on the edge as read: a repair dispatched since
            // writes its own run there, and is left as it stands.
            let mut expect = Map::new();
            expect.insert(EDGE_KEY.into(), edge.map_or(Json::Null, |e| json!(e)));
            let url = format!("{base}/api/jobs/{item_id}/steps/{}", text(step, "/id"));
            let put = write_json_expecting(
                client,
                reqwest::Method::PUT,
                &url,
                &release_put(),
                &expect,
                rule,
            )
            .await?;
            if put == Judged::Moved {
                return Ok(Returned::Left(
                    "it moved between the read and the release".into(),
                ));
            }
            (
                step,
                Some(text(step, "/assignee_id")).filter(|h| !h.is_empty()),
            )
        }
    };
    let url = format!(
        "{base}/api/jobs/{item_id}/steps/{}/metadata",
        text(step, "/id")
    );
    // The note lands whatever the step holds now: the release above
    // already moved it, and a ready step's note judges nothing.
    write_json(client, reqwest::Method::PATCH, &url, &note(released), rule).await?;
    Ok(Returned::Noted {
        released: released.map(str::to_string),
    })
}

#[async_trait]
impl Handler for JobsChangesReturnTheBuild {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        _args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let Some(changes) = changes_of(&ctx.event_payload) else {
            return Ok(());
        };
        let Some(car) = read_job(&self.client, self.base(), &changes.car).await? else {
            return Ok(());
        };
        let item_id = match owed_item(&car, &changes) {
            Ok(item) => item,
            Err(why) => {
                tracing::info!(rule, review = %changes.run, car = %changes.car,
                    "jobs.changes_return_the_build: no repair to route: {why}");
                return Ok(());
            }
        };
        let Some(item) = read_job(&self.client, self.base(), &item_id).await? else {
            return Ok(());
        };
        let plan = plan(&item, &changes);
        if let Plan::Leave(why) = &plan {
            tracing::info!(rule, review = %changes.run, item = %item_id,
                "jobs.changes_return_the_build: left the build: {why}");
            return Ok(());
        }
        let at = ctx.firing_instant().ok().map(|t| t.to_rfc3339());
        let ready_holder = plan.ready_holder();
        let note = |released: Option<&str>| {
            note_body(
                &car,
                &item_id,
                &changes,
                released,
                ready_holder,
                at.as_deref(),
                rule,
            )
        };
        match return_build(&self.client, self.base(), rule, &item_id, plan, note).await? {
            Returned::Left(why) => {
                tracing::info!(rule, review = %changes.run, item = %item_id,
                    "jobs.changes_return_the_build: left the build: {why}");
            }
            Returned::Noted { released } => {
                tracing::info!(rule, review = %changes.run, car = %changes.car, item = %item_id,
                    released = released.as_deref().unwrap_or("nobody"),
                    ready_holder = ready_holder.unwrap_or("nobody"),
                    "jobs.changes_return_the_build: recorded the item's CHANGES repair");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use std::sync::Mutex;

    const RULE: &str = "a-changes-verdict-returns-the-build-to-its-station";
    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const ITEM: &str = "17e30000-0000-4000-8000-000000000000";
    const BUILDER: &str = "b0b0b0b0-0000-4000-8000-000000000000";
    const REPAIR: &str = "4e9a1400-0000-4000-8000-000000000000";
    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";
    const OTHER: &str = "0ther000-0000-4000-8000-000000000000";
    const REVIEW_STEP: &str = "00000000-0000-4000-8000-000000000003";
    const BUILD_STEP: &str = "00000000-0000-4000-8000-000000000b1d";
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";

    fn held_car() -> Json {
        json!({"id": CAR, "kind": "ship-a-change", "status": "open",
               "metadata": {"branch": "feat/x", "agent_run": BUILDER,
                            "built_by": "claude@algedonic.dev", "backlog_item": ITEM},
               "steps": [{"id": REVIEW_STEP, "spec_slug": "review",
                          "title": boss_jobs::car::REVIEW, "status": "active",
                          "metadata": {"hold": "trust-boundary car", "hold_sha": H1,
                                       "agent_run": REVIEWER}}]})
    }

    fn verdict(id: &str, v: &str, sha: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": "open",
               "metadata": {"packet": CAR, "step": "review",
                   "review": {"car": CAR, "branch": "feat/x", "reviewed_sha": sha,
                              "verdict": v, "findings": "B1: the guard reads the wrong key",
                              "at": "2026-11-15T20:04:34Z"}}})
    }

    fn changes() -> Changes {
        changes_of(&verdict(REVIEWER, "changes", H1)).unwrap()
    }

    fn item(status: &str, holder: Option<&str>, edge: Option<&str>) -> Json {
        let mut md = json!({"agent_profile": "builder", "completion_contract":
                            "item-awaits-its-car-v1"});
        if let Some(e) = edge {
            md[EDGE_KEY] = json!(e);
        }
        json!({"id": ITEM, "kind": "backlog-item", "status": "open",
               "steps": [{"id": "00000000-0000-4000-8000-00000000071a", "spec_slug": "triage",
                          "status": "completed", "metadata": {}},
                         {"id": BUILD_STEP, "spec_slug": "build", "status": status,
                          "assignee_id": holder, "metadata": md}]})
    }

    #[test]
    fn only_a_changes_verdict_naming_a_car_and_a_head_is_read() {
        assert_eq!(
            changes(),
            Changes {
                run: REVIEWER.into(),
                car: CAR.into(),
                head: H1.into()
            }
        );
        assert!(changes_of(&verdict(REVIEWER, "release", H1)).is_none());
        assert!(changes_of(&verdict(REVIEWER, "changes", "")).is_none());
        let mut car = verdict(REVIEWER, "changes", H1);
        car["kind"] = json!("ship-a-change");
        assert!(changes_of(&car).is_none(), "only an agent-run's verdict");
    }

    /// The repair door's facts: each one that fails is named, and the
    /// item is answered only when all hold.
    #[test]
    fn the_item_is_owed_only_on_the_repair_doors_facts() {
        assert_eq!(owed_item(&held_car(), &changes()), Ok(ITEM.to_string()));

        let mut closed = held_car();
        closed["status"] = json!("closed");
        let mut unheld = held_car();
        unheld["steps"][0]["metadata"]["hold"] = Json::Null;
        assert_eq!(owed_item(&unheld, &changes()), Ok(ITEM.to_string()));
        unheld["steps"][0]["metadata"]["release"] = json!({});
        let mut moved = held_car();
        moved["steps"][0]["metadata"]["hold_sha"] = json!(H2);
        // A PARTIAL CAR IS OWED ITS ITEM'S REPAIR TOO (backlog 390f9e55):
        // car 5a1cbc09 answers 47601829 as `partial_item`, and its CHANGES
        // (run 75a760c9) returned nothing while this read followed
        // `backlog_item` alone. The repair door now reads both edges.
        let mut partial = held_car();
        partial["metadata"]["backlog_item"] = Json::Null;
        partial["metadata"]["partial_item"] = json!(ITEM);
        assert_eq!(owed_item(&partial, &changes()), Ok(ITEM.to_string()));
        let mut no_item = held_car();
        no_item["metadata"]["backlog_item"] = Json::Null;
        no_item["metadata"]["no_item_reason"] = json!("a chore");
        // A CHANGES landing after the car boarded: its review step is no
        // longer open, so the door (`car_release::holdable`) refuses the
        // repair, and routing it here only sent a builder to that refusal
        // (review d109ceeb N1).
        let mut boarded = held_car();
        boarded["steps"][0]["status"] = json!("completed");
        for (car, says) in [
            (boarded, "review is completed"),
            (closed, "not open"),
            (unheld, "was released"),
            (moved, "the repair is in"),
            (no_item, "names no `backlog_item` or `partial_item`"),
        ] {
            let why = owed_item(&car, &changes()).unwrap_err();
            assert!(why.contains(says), "{says}: {why}");
        }
        let other = changes_of(&verdict(OTHER, "changes", H1)).unwrap();
        assert!(
            owed_item(&held_car(), &other)
                .unwrap_err()
                .contains("not the reviewer")
        );
        let mut by_builder = held_car();
        by_builder["steps"][0]["metadata"]["agent_run"] = json!(BUILDER);
        let builder = changes_of(&verdict(BUILDER, "changes", H1)).unwrap();
        assert!(
            owed_item(&by_builder, &builder)
                .unwrap_err()
                .contains("built car")
        );
    }

    /// `held_car` after `boss step release` freed its reviewer's claim:
    /// the step is back at `ready`, nobody's, its `agent_run` nulled, and
    /// the run it was freed from kept as `released.from_run`.
    fn freed_car(from_run: Option<&str>) -> Json {
        let mut car = held_car();
        let step = &mut car["steps"][0];
        step["status"] = json!("ready");
        step["metadata"]["agent_run"] = Json::Null;
        step["metadata"][boss_jobs::step_release::KEY] = json!({
            "at": "2026-12-10T15:57:23Z", "by": "claude@algedonic.dev",
            "from": "agent-claude-b", boss_jobs::step_release::FROM_RUN: from_run,
            "why": "back to the queue"});
        car
    }

    /// THE CASE (car 360f2842, backlog ab1b663a, 2026-12-10): review run
    /// 8f590dfb asked for changes at the held head 5067cf00, and twelve
    /// hours later its claim on the review step was freed, which nulls
    /// `agent_run` and keeps the run as `released.from_run`. The CHANGES
    /// still stands on the car (`car_release::verdict_stands`, backlog
    /// 091ed832) and the repair door still admits its repair, but this
    /// read asked only for the run the step names NOW, so the hourly watch
    /// alarmed "not returned: run 8f590dfb is not the reviewer car
    /// 360f2842's review step was dispatched to (none)" and the car waited
    /// for nobody.
    #[test]
    fn a_changes_reviewer_freed_from_the_review_step_is_still_owed_the_return() {
        assert_eq!(
            owed_item(&freed_car(Some(REVIEWER)), &changes()),
            Ok(ITEM.to_string())
        );
        // A stale verdict, at a head the hold no longer records, owes a
        // re-review, not a return — freed or not.
        let older = changes_of(&verdict(REVIEWER, "changes", H2)).unwrap();
        let why = owed_item(&freed_car(Some(REVIEWER)), &older).unwrap_err();
        assert!(why.contains("the repair is in"), "{why}");
        // Freed from ANOTHER run, or from no recorded run: this verdict
        // does not stand on the step, and nothing is returned.
        for from in [Some(OTHER), None] {
            let why = owed_item(&freed_car(from), &changes()).unwrap_err();
            assert!(why.contains("not the reviewer"), "{from:?}: {why}");
        }
    }

    #[test]
    fn an_unbound_changes_review_returns_a_candidate_to_the_station() {
        let mut car = held_car();
        car["steps"][0]["metadata"]["hold"] = Json::Null;
        car["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("hold_sha");
        assert_eq!(owed_item(&car, &changes()), Ok(ITEM.to_string()));
        let note = note_body(&car, ITEM, &changes(), None, None, None, "test");
        assert_eq!(note[NOTE_KEY]["requires_forge_head_check"], true);
        let bound = note_body(&held_car(), ITEM, &changes(), None, None, None, "test");
        assert_eq!(bound[NOTE_KEY]["requires_forge_head_check"], false);
    }

    #[test]
    fn a_held_build_is_released_and_a_waiting_one_is_noted() {
        let held = item("active", Some("agent-claude"), Some(BUILDER));
        assert!(matches!(
            plan(&held, &changes()),
            Plan::Release {
                edge: Some(BUILDER),
                ..
            }
        ));
        let waiting = item("ready", None, Some(BUILDER));
        assert!(matches!(plan(&waiting, &changes()), Plan::Note(_)));
        for status in ["pending", "completed", "skipped"] {
            assert!(
                matches!(plan(&item(status, None, None), &changes()), Plan::Leave(_)),
                "{status}"
            );
        }
        let mut closed = item("active", Some("agent-claude"), Some(BUILDER));
        closed["status"] = json!("closed");
        assert!(matches!(plan(&closed, &changes()), Plan::Leave(_)));
    }

    /// The note follows the release: a held step carrying this verdict's
    /// note was claimed after the return, and a ready one is done —
    /// nobody's or not, it is never named to anyone (efe5454e).
    #[test]
    fn a_build_already_returned_for_this_verdict_is_left() {
        let note =
            note_body(&held_car(), ITEM, &changes(), None, None, None, RULE)[NOTE_KEY].clone();
        for status in ["ready", "active"] {
            let mut step = item(status, Some("agent-claude"), Some(REPAIR));
            step["steps"][1]["metadata"][NOTE_KEY] = note.clone();
            assert!(
                matches!(plan(&step, &changes()), Plan::Leave(_)),
                "{status}"
            );
        }
        // Returned and still nobody's: it waits at its station.
        let mut unheld = item("ready", None, Some(BUILDER));
        unheld["steps"][1]["metadata"][NOTE_KEY] = note.clone();
        assert!(matches!(plan(&unheld, &changes()), Plan::Leave(_)));
        // A new verdict at a new head is a new return.
        let newer = changes_of(&verdict(REVIEWER, "changes", H2)).unwrap();
        let mut step = item("ready", None, Some(BUILDER));
        step["steps"][1]["metadata"][NOTE_KEY] = note;
        assert!(matches!(plan(&step, &newer), Plan::Note(_)));
    }

    #[test]
    fn the_note_names_the_review_the_car_and_its_builder() {
        let body = note_body(
            &held_car(),
            ITEM,
            &changes(),
            Some("agent-claude"),
            None,
            Some("2026-11-15T20:05:00+00:00"),
            RULE,
        );
        let note = &body[NOTE_KEY];
        assert_eq!(note["review"], json!(REVIEWER));
        assert_eq!(note["car"], json!(CAR));
        assert_eq!(note["branch"], json!("feat/x"));
        assert_eq!(note["head"], json!(H1));
        assert_eq!(note["builder_run"], json!(BUILDER));
        assert_eq!(note["built_by"], json!("claude@algedonic.dev"));
        assert_eq!(note["released"], json!("agent-claude"));
        assert_eq!(note["rule"], json!(RULE));
        let why = note["why"].as_str().unwrap();
        assert!(why.contains(&format!("boss dispatch {ITEM}")), "{why}");
        assert!(why.contains("REPAIR"), "{why}");
        assert!(why.contains("back at its station"), "{why}");
        assert!(why.contains("named to nobody"), "{why}");
        for gone in ["nominated", "unnominated"] {
            assert_eq!(note.get(gone), None, "no seat is recorded: {note}");
        }
        assert!(
            body.as_object().unwrap().len() == 1,
            "one key, the note, and no nomination record: {body}"
        );
    }

    /// The jobs API's answers this handler reads and writes. Every
    /// request is logged as `METHOD /path` with its body and its
    /// expectation header.
    struct Api {
        base: String,
        log: Arc<Mutex<Vec<(String, Json, Option<String>)>>>,
    }

    impl Api {
        fn requests(&self) -> Vec<String> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.0.clone())
                .collect()
        }
        fn sent(&self, req: &str) -> Vec<(Json, Option<String>)> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.0 == req)
                .map(|r| (r.1.clone(), r.2.clone()))
                .collect()
        }
    }

    /// `runs` are the agent-runs the API serves by id; `put` is the step
    /// PUT's answer (204 unless a test says the step raced).
    /// Any other request — the agents registry, a nomination door — is
    /// logged and answered as if it landed, so a test sees it was asked.
    async fn api(car: Json, item: Json, runs: Vec<Json>, put: StatusCode) -> Api {
        let log: Arc<Mutex<Vec<(String, Json, Option<String>)>>> = Arc::default();
        let l = log.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let (log, car, item, runs) = (l.clone(), car.clone(), item.clone(), runs.clone());
                async move {
                    let path = uri.path().to_string();
                    let expect = headers
                        .get(boss_jobs::step_metadata_write::EXPECT_HEADER)
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_string);
                    let parsed: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
                    log.lock()
                        .unwrap()
                        .push((format!("{method} {path}"), parsed, expect));
                    if method == Method::GET && path.starts_with("/api/jobs/") {
                        let id = path.trim_start_matches("/api/jobs/");
                        let row = [&car, &item]
                            .into_iter()
                            .chain(runs.iter())
                            .find(|r| r["id"] == json!(id));
                        return match row {
                            // A row served as a refusal: `_answer` is
                            // the status the read gets instead.
                            Some(r) if r["_answer"].is_u64() => {
                                StatusCode::from_u16(r["_answer"].as_u64().unwrap() as u16)
                                    .unwrap()
                                    .into_response()
                            }
                            Some(r) => axum::Json(r.clone()).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        };
                    }
                    if method == Method::PUT {
                        if put == StatusCode::CONFLICT {
                            return (
                                put,
                                axum::Json(json!({"code": "step_changed",
                                                  "error": "the step changed"})),
                            )
                                .into_response();
                        }
                        return put.into_response();
                    }
                    axum::Json(json!({})).into_response()
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Api {
            base: format!("http://{addr}"),
            log,
        }
    }

    async fn fire(api: &Api, payload: Json) -> Result<(), HandlerError> {
        let ctx = InvocationContext {
            rule_name: RULE.into(),
            triggering_event_id: "evt-review-1".into(),
            triggering_topic: "jobs.job.updated".into(),
            event_payload: payload,
            event_timestamp: Some("2026-11-15T20:04:35Z".parse().unwrap()),
        };
        Arc::new(JobsChangesReturnTheBuild {
            client: crate::handlers::common::api_client(),
            jobs_base: api.base.clone(),
        })
        .invoke(&[], &ctx)
        .await
    }

    fn run(id: &str, status: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": status})
    }

    const PUT_BUILD: &str = "PUT /api/jobs/17e30000-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d";
    const PATCH_BUILD: &str = "PATCH /api/jobs/17e30000-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d/metadata";

    /// Did the return ask anything of a nomination door or the agents
    /// registry? Since efe5454e it must never: a repair is named to nobody.
    fn named_anyone(api: &Api) -> bool {
        api.requests()
            .iter()
            .any(|r| r.ends_with("/nominate-if-unassigned") || r.ends_with("/api/agents"))
    }

    /// THE CASE (car 1d5379b5, item 76f89301, 2026-11-15): the build is
    /// held by the actor that dispatched it, on a builder run that has
    /// closed. It is released, judged on the run edge it was read with,
    /// then noted — and named to nobody: no nomination door is asked and
    /// the agents registry is not read (efe5454e; be65f8ef had named the
    /// car's builder seat here).
    #[tokio::test]
    async fn a_changes_verdict_returns_a_held_build_to_its_station() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        let put = reqs.iter().position(|r| r == PUT_BUILD).expect("released");
        let patch = reqs.iter().position(|r| r == PATCH_BUILD).expect("noted");
        assert!(put < patch, "the release, then the note: {reqs:?}");
        assert!(!named_anyone(&api), "{reqs:?}");
        let (body, expect) = api.sent(PUT_BUILD).remove(0);
        assert_eq!(body, release_put(), "the release is the reclaim's own PUT");
        assert!(
            expect.as_deref().is_some_and(|e| e.contains(BUILDER)),
            "judged on the run edge as read: {expect:?}"
        );
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["review"], json!(REVIEWER));
        assert_eq!(note[NOTE_KEY]["released"], json!("agent-claude"));
        assert_eq!(note[NOTE_KEY]["at"], json!("2026-11-15T20:04:35+00:00"));
    }

    /// A build this verdict already returned, still READY and nobody's,
    /// already waits where any eligible builder pulls it: nothing is
    /// written on it at all (efe5454e; be65f8ef nominated it alone here).
    #[tokio::test]
    async fn a_returned_build_still_nobodys_is_left_at_its_station() {
        let mut waiting = item("ready", None, Some(BUILDER));
        waiting["steps"][1]["metadata"][NOTE_KEY] = note_body_for_test();
        let api = api(
            held_car(),
            waiting,
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("left");
        assert!(
            api.requests().iter().all(|r| r.starts_with("GET ")) && !named_anyone(&api),
            "{:?}",
            api.requests()
        );
    }

    /// …and one already named to anybody, or claimed, is left whole.
    #[tokio::test]
    async fn a_returned_build_someone_holds_is_left() {
        for status in ["ready", "active"] {
            let mut held = item(status, Some("agent-claude"), Some(REPAIR));
            held["steps"][1]["metadata"][NOTE_KEY] = note_body_for_test();
            let api = api(
                held_car(),
                held,
                vec![run(REPAIR, "open")],
                StatusCode::NO_CONTENT,
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("left");
            assert!(
                api.requests().iter().all(|r| r.starts_with("GET ")),
                "{status}: {:?}",
                api.requests()
            );
        }
    }

    /// This verdict's note as the return writes it.
    fn note_body_for_test() -> Json {
        json!({"review": REVIEWER, "car": CAR, "head": H1})
    }

    /// …and the same for a car answering its item as ONE PIECE of it
    /// (backlog 390f9e55; car 5a1cbc09, item 47601829): its CHANGES
    /// returns the item's build exactly as a closing car's does.
    #[tokio::test]
    async fn a_changes_verdict_on_a_partial_car_returns_its_items_build() {
        let mut car = held_car();
        car["metadata"]["backlog_item"] = Json::Null;
        car["metadata"]["partial_item"] = json!(ITEM);
        let api = api(
            car,
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        assert!(reqs.iter().any(|r| r == PUT_BUILD), "released: {reqs:?}");
        assert!(reqs.iter().any(|r| r == PATCH_BUILD), "noted: {reqs:?}");
    }

    /// …and for a car whose reviewer's claim was freed after its CHANGES
    /// (car 360f2842, backlog ab1b663a): a later write of that run fires
    /// the rule, and the build goes back to its station.
    #[tokio::test]
    async fn a_changes_verdict_whose_claim_was_freed_returns_the_build() {
        let api = api(
            freed_car(Some(REVIEWER)),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let reqs = api.requests();
        assert!(reqs.iter().any(|r| r == PUT_BUILD), "released: {reqs:?}");
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["review"], json!(REVIEWER));
        assert_eq!(note[NOTE_KEY]["head"], json!(H1));
    }

    /// A build already at its station is not released again: it is
    /// noted, with no PUT of its status, and named to nobody.
    #[tokio::test]
    async fn a_waiting_build_is_noted_and_named_to_nobody() {
        let api = api(
            held_car(),
            item("ready", None, Some(BUILDER)),
            vec![],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        assert!(api.sent(PUT_BUILD).is_empty(), "{:?}", api.requests());
        assert!(!named_anyone(&api), "{:?}", api.requests());
        let (note, _) = api.sent(PATCH_BUILD).remove(0);
        assert_eq!(note[NOTE_KEY]["released"], Json::Null);
        assert_eq!(note[NOTE_KEY]["review"], json!(REVIEWER));
    }

    /// A run open on the build — a repair already dispatched, or the
    /// builder's own run not yet reported — leaves it untouched.
    #[tokio::test]
    async fn a_build_with_an_open_run_is_left() {
        for (edge, status) in [(REPAIR, "open"), (BUILDER, "open")] {
            let api = api(
                held_car(),
                item("active", Some("agent-claude"), Some(edge)),
                vec![run(edge, status)],
                StatusCode::NO_CONTENT,
            )
            .await;
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("left");
            assert!(
                api.requests().iter().all(|r| r.starts_with("GET ")),
                "{edge}: {:?}",
                api.requests()
            );
        }
    }

    /// A repair dispatched between the read and the release moves the
    /// edge, and the judged PUT is refused: nothing else is written.
    #[tokio::test]
    async fn a_build_that_moved_before_the_release_is_left() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::CONFLICT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("left");
        assert_eq!(api.sent(PUT_BUILD).len(), 1);
        assert!(api.sent(PATCH_BUILD).is_empty(), "{:?}", api.requests());
    }

    /// A RELEASE reads nothing at all; a CHANGES the repair door would
    /// refuse reads the car and writes nothing.
    #[tokio::test]
    async fn no_repair_owed_writes_nothing() {
        let api = api(
            held_car(),
            item("active", Some("agent-claude"), Some(BUILDER)),
            vec![run(BUILDER, "closed")],
            StatusCode::NO_CONTENT,
        )
        .await;
        fire(&api, verdict(REVIEWER, "release", H1))
            .await
            .expect("a no-op");
        assert!(api.requests().is_empty(), "{:?}", api.requests());
        fire(&api, verdict(REVIEWER, "changes", H2))
            .await
            .expect("a no-op");
        assert_eq!(api.requests(), vec![format!("GET /api/jobs/{CAR}")]);
    }

    // ---- THROUGH THE REAL DOOR (review 72d0c9c8 F1, F3, F5) ----
    //
    // These serve `boss_jobs::http::router` over `InMemoryJobs` — the
    // release, the merge door's expectation and the claim door as the
    // jobs API runs them — so what a step holds after a return is the
    // record's own answer, not a stub's.

    /// A hand's nomination as `boss step nominate` records it.
    fn hands_record(who: &str, at: &str) -> Json {
        json!({"assignee_id": who, "by": "claude@algedonic.dev",
               "why": "first build", "at": at})
    }

    /// The jobs API over `InMemoryJobs`, holding the held car, its
    /// item and the closed builder run (agent-codex); the item's build is
    /// `status`, held by `holder`, carrying `metadata`.
    async fn real_door(
        status: boss_core::job::StepStatus,
        holder: Option<&str>,
        metadata: Json,
    ) -> (Api, Arc<boss_jobs::InMemoryJobs>) {
        real_door_built_by("agent-codex", status, holder, metadata).await
    }

    /// …with the closed builder run signed by `builder`.
    async fn real_door_built_by(
        builder: &str,
        status: boss_core::job::StepStatus,
        holder: Option<&str>,
        metadata: Json,
    ) -> (Api, Arc<boss_jobs::InMemoryJobs>) {
        use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
        use boss_jobs::JobsRepository as _;
        use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
        let uid = |s: &str| uuid::Uuid::parse_str(s).unwrap();
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let mk = |id: &str, kind: &str, status: JobStatus, md: Json| {
            let mut j = Job::new(
                kind,
                Subject::new("custom", "feat/x"),
                "real door",
                "emp-owner",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            );
            j.id = JobId::from_uuid(uid(id));
            j.status = status;
            j.metadata = md;
            j
        };
        let car = mk(
            CAR,
            "ship-a-change",
            JobStatus::Open,
            held_car()["metadata"].clone(),
        );
        let it = mk(ITEM, "backlog-item", JobStatus::Open, json!({}));
        let b = mk(
            BUILDER,
            "agent-run",
            JobStatus::Closed,
            json!({"agent": builder}),
        );
        let mut reviewer_metadata = verdict(REVIEWER, "changes", H1)["metadata"].clone();
        reviewer_metadata["agent"] = json!("agent-claude-b");
        let r = mk(REVIEWER, "agent-run", JobStatus::Closed, reviewer_metadata);
        for j in [&car, &it, &b, &r] {
            jobs.create_job(j).await.unwrap();
        }
        let mut review = Step::new(car.id, "task", boss_jobs::car::REVIEW, 1);
        review.id = StepId::from_uuid(uid(REVIEW_STEP));
        review.spec_slug = Some("review".into());
        review.status = StepStatus::Active;
        review.assignee_id = Some("agent-claude-b".into());
        review.metadata = held_car()["steps"][0]["metadata"].clone();
        jobs.add_step(&review).await.unwrap();
        let mut build = Step::new(it.id, "task", "Build the change", 1);
        build.id = StepId::from_uuid(uid(BUILD_STEP));
        build.spec_slug = Some("build".into());
        build.status = status;
        build.assignee_id = holder.map(str::to_string);
        build.metadata = metadata;
        jobs.add_step(&build).await.unwrap();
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
        let real = boss_jobs::http::router(boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus,
            boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let app = Router::new().fallback_service(real);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            Api {
                base,
                log: Arc::default(),
            },
            jobs,
        )
    }

    /// The build as the record now holds it.
    async fn build_now(jobs: &boss_jobs::InMemoryJobs) -> boss_core::job::Step {
        use boss_jobs::JobsRepository as _;
        let id = boss_core::job::StepId::from_uuid(uuid::Uuid::parse_str(BUILD_STEP).unwrap());
        jobs.get_step(&id).await.unwrap().unwrap()
    }

    /// The real claim door's answer to `who` taking the item's build.
    async fn claim_as(api: &Api, who: &str) -> reqwest::StatusCode {
        crate::handlers::common::api_client()
            .post(format!(
                "{}/api/jobs/{ITEM}/steps/{BUILD_STEP}/claim",
                api.base
            ))
            .header(
                "x-boss-user",
                json!({"id": who, "role": "platform-admin",
                       "access_tier": "operator", "territory_account_ids": [],
                       "direct_report_ids": []})
                .to_string(),
            )
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_return_notes_the_existing_holder_of_a_ready_build() {
        use boss_core::job::StepStatus;
        let (api, jobs) = real_door(
            StepStatus::Ready,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1)).await.unwrap();
        let build = build_now(&jobs).await;
        assert_eq!(build.status, StepStatus::Ready);
        assert_eq!(build.assignee_id.as_deref(), Some("agent-codex"));
        let why = build.metadata[NOTE_KEY]["why"].as_str().unwrap();
        assert!(
            why.contains("agent-codex retains the existing assignment"),
            "{why}"
        );
    }

    /// THE LIVE CASE (backlog efe5454e, David 2026-12-17 and his order of
    /// 2026-12-18 03:15Z): the four CHANGES repairs 79a3f319, d13c6642,
    /// 4d416279 and 70c640ba were built by agent-claude, whose seat was
    /// switched off at 17:57Z. Both returns named the repair to that seat
    /// ("the repair goes back to the seat that built it, at once"), and
    /// the hourly one named them again at 01:00Z after a hand had
    /// returned them, so nothing started them while agent-claude-b was
    /// free. A repair is work any eligible builder can do: it is released
    /// and noted, and waits READY at its station NAMED TO NOBODY, on
    /// every firing — no nomination is asked for and the agents registry
    /// is not read to choose one — and an eligible seat that did not
    /// build it takes it through the claim door.
    #[tokio::test]
    async fn a_repair_whose_builders_seat_is_off_waits_at_its_station_named_to_nobody() {
        use boss_core::job::StepStatus;
        let (api, jobs) = real_door_built_by(
            "agent-claude",
            StepStatus::Active,
            Some("agent-claude"),
            json!({EDGE_KEY: BUILDER}),
        )
        .await;
        for firing in 0..2 {
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let s = build_now(&jobs).await;
            assert_eq!(s.status, StepStatus::Ready, "firing {firing}");
            assert_eq!(s.assignee_id, None, "firing {firing}: {}", s.metadata);
            assert_eq!(
                s.metadata.get("nomination_requested"),
                None,
                "firing {firing}: no nomination record: {}",
                s.metadata
            );
            assert_eq!(s.metadata[NOTE_KEY]["review"], json!(REVIEWER));
            assert_eq!(s.metadata[NOTE_KEY]["released"], json!("agent-claude"));
            let why = s.metadata[NOTE_KEY]["why"].as_str().unwrap();
            assert!(why.contains("named to nobody"), "{why}");
        }
        assert_eq!(
            claim_as(&api, "agent-claude-b").await,
            reqwest::StatusCode::FORBIDDEN,
            "the reviewer cannot claim the repair they requested"
        );
        let waiting = build_now(&jobs).await;
        assert_eq!(waiting.status, StepStatus::Ready);
        assert_eq!(waiting.assignee_id, None);
        assert!(claim_as(&api, "agent-repairer").await.is_success());
        assert_eq!(
            build_now(&jobs).await.assignee_id.as_deref(),
            Some("agent-repairer")
        );
    }

    /// Round 2: round 1 returns the build to its station; agent-codex
    /// claims it through the real claim door; its repair moves the hold
    /// to H2 and the same reviewer asks for changes again. The second
    /// round releases that claim and returns the build to its station
    /// again, named to nobody, on every firing.
    #[tokio::test]
    async fn a_second_changes_round_returns_the_build_to_its_station_again() {
        use boss_core::job::StepStatus;
        use boss_jobs::JobsRepository as _;
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("round 1");
        let s = build_now(&jobs).await;
        assert_eq!(s.assignee_id, None, "round 1: {}", s.metadata);
        let claimed = claim_as(&api, "agent-codex").await;
        assert!(claimed.is_success(), "claimed: {claimed}");
        assert_eq!(build_now(&jobs).await.status, StepStatus::Active);
        let review_id =
            boss_core::job::StepId::from_uuid(uuid::Uuid::parse_str(REVIEW_STEP).unwrap());
        let mut r = jobs.get_step(&review_id).await.unwrap().unwrap();
        r.metadata["hold_sha"] = json!(H2);
        jobs.update_step(&r).await.unwrap();
        for firing in 0..2 {
            fire(&api, verdict(REVIEWER, "changes", H2))
                .await
                .expect("round 2");
            let s = build_now(&jobs).await;
            assert_eq!(s.status, StepStatus::Ready, "round 2, firing {firing}");
            assert_eq!(
                s.assignee_id, None,
                "round 2, firing {firing}: {}",
                s.metadata
            );
            assert_eq!(s.metadata[NOTE_KEY]["head"], json!(H2));
            assert_eq!(s.metadata[NOTE_KEY]["released"], json!("agent-codex"));
            assert_eq!(s.metadata.get("nomination_requested"), None);
        }
    }

    /// A hand nominated the build once (agent-codex, 11-03), and its run
    /// took it and closed. The return (fired 11-15) releases it to nobody
    /// and leaves the hand's record where it was; the note, naming whom
    /// it freed and when, is a claim-ended record dated after it, so the
    /// jobs API's own reading (`step_release::standing_nomination`) reads
    /// that nomination as used and it reserves the step to nobody.
    #[tokio::test]
    async fn a_hands_spent_nomination_is_left_used_and_names_nobody() {
        use boss_core::job::StepStatus;
        let record = hands_record("agent-codex", "2026-11-03T14:33:22Z");
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER, "nomination_requested": record.clone()}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("returned");
        let s = build_now(&jobs).await;
        assert_eq!(s.status, StepStatus::Ready);
        assert_eq!(s.assignee_id, None, "{}", s.metadata);
        assert_eq!(s.metadata["nomination_requested"], record);
        assert_eq!(
            boss_jobs::step_release::standing_nomination(&s.metadata, "nomination_requested"),
            None,
            "{}",
            s.metadata
        );
    }

    /// A build READY and nobody's whose record still STANDS (dated, no
    /// later release — `step_release::standing_nomination`, the API's own
    /// reading) is a hand's fresh intent. It is never erased or
    /// overruled: nothing but the note is written.
    #[tokio::test]
    async fn a_hands_standing_nomination_on_a_waiting_build_is_never_erased() {
        use boss_core::job::StepStatus;
        let record = hands_record("agent-claude", "2026-12-13T09:00:00Z");
        let (api, jobs) = real_door(
            StepStatus::Ready,
            None,
            json!({EDGE_KEY: BUILDER, "nomination_requested": record.clone()}),
        )
        .await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        let s = build_now(&jobs).await;
        assert_eq!(s.metadata["nomination_requested"], record);
        assert_eq!(s.assignee_id, None);
        assert_eq!(s.metadata[NOTE_KEY]["review"], json!(REVIEWER));
    }

    /// Review a470cb30 F3 (2026-12-14): main's closed-run sweep (3fba6b32,
    /// item 70192032) sets a build under a backlog_item car back to READY
    /// and nobody's once its landed run has been closed fifteen minutes,
    /// so a CHANGES verdict usually finds the build waiting, not held.
    /// Its record of a hand's earlier nomination (agent-claude, 12-03)
    /// was spent by the claim that followed it, and the sweep's
    /// `released_on_run_close` says that claim ended. Through the real
    /// router, with the real sweep ahead of the verdict, the return notes
    /// the waiting build and names nobody, on every firing; the spent
    /// record stays where it was and reserves the step to nobody
    /// (efe5454e; until then this return took it off and nominated the
    /// builder seat).
    #[tokio::test]
    async fn a_build_the_closed_run_sweep_set_waiting_stays_at_its_station() {
        use crate::handlers::jobs_reclaim_abandoned_step::JobsReclaimAbandonedStep;
        use boss_core::job::{JobId, StepStatus};
        use boss_jobs::JobsRepository as _;
        let (api, jobs) = real_door(
            StepStatus::Active,
            Some("agent-codex"),
            json!({EDGE_KEY: BUILDER, "agent_model": "gpt-5.3-codex",
                   "nomination_requested": hands_record("agent-claude", "2026-12-03T14:52:06Z")}),
        )
        .await;
        let run_id = JobId::from_uuid(uuid::Uuid::parse_str(BUILDER).unwrap());
        let mut run = jobs.get_job(&run_id).await.unwrap().unwrap();
        run.metadata = json!({"agent": "agent-codex", "outcome": "landed",
                              "closed_at": "2026-12-13T20:00:00Z"});
        jobs.update_job(&run).await.unwrap();
        let s = |v: &str| ArgValue::String(v.into());
        // `a-closed-runs-leftover-claims-are-released-every-fifteen-minutes`'s
        // own arguments, on a tick.
        let sweep_args = vec![
            ("ended".to_string(), s("closed")),
            ("run_kind".to_string(), s("agent-run")),
            ("link".to_string(), s("agent_run")),
            ("evidence_key".to_string(), s("released_on_run_close")),
            ("carry_run".to_string(), s("report")),
            ("after_hours".to_string(), s("0.25")),
        ];
        let tick = InvocationContext {
            rule_name: "a-closed-runs-leftover-claims-are-released-every-fifteen-minutes".into(),
            triggering_event_id: "tick-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: json!({"_day": "2026-12-14", "_at": "2026-12-14T09:00:00Z"}),
            event_timestamp: None,
        };
        JobsReclaimAbandonedStep::with_client(
            crate::handlers::common::api_client(),
            api.base.clone(),
        )
        .invoke(&sweep_args, &tick)
        .await
        .expect("the sweep runs");
        let swept = build_now(&jobs).await;
        assert_eq!(swept.status, StepStatus::Ready, "{}", swept.metadata);
        assert_eq!(swept.assignee_id, None, "the sweep frees it to nobody");
        assert!(
            swept.metadata.get("released_on_run_close").is_some(),
            "{}",
            swept.metadata
        );
        for firing in 0..2 {
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let b = build_now(&jobs).await;
            assert_eq!(b.status, StepStatus::Ready, "firing {firing}");
            assert_eq!(b.assignee_id, None, "firing {firing}: {}", b.metadata);
            assert_eq!(b.metadata[NOTE_KEY]["review"], json!(REVIEWER));
            assert_eq!(
                boss_jobs::step_release::standing_nomination(&b.metadata, "nomination_requested"),
                None,
                "firing {firing}: {}",
                b.metadata
            );
        }
    }

    /// The car's dock re-gate red, returned at `at` through its own
    /// handler over the same router: the writer of the `returned_for_red`
    /// note that may record no claim at all.
    async fn dock_red_returns(api: &Api, jobs: &boss_jobs::InMemoryJobs, at: &str) {
        use crate::handlers::jobs_dock_red_returns_the_build as dock;
        use boss_core::job::JobId;
        use boss_jobs::{JobsRepository as _, dock_red};
        let red = dock_red::RegateRed {
            gate_run: "33f1a846-0000-4000-8000-000000000000".into(),
            head: H1.into(),
            main: H2.into(),
            verdict: "failed".into(),
            checks: vec!["test".into()],
            garaged: true,
            returned: true,
        };
        let car_id = JobId::from_uuid(uuid::Uuid::parse_str(CAR).unwrap());
        let mut car = jobs.get_job(&car_id).await.unwrap().unwrap();
        car.metadata[dock_red::BASE_REGATE] = json!({"main": H2, "head": H1,
            "gate_run": red.gate_run.clone(), "reds": 1, dock_red::RED: red.to_value()});
        jobs.update_job(&car).await.unwrap();
        let ctx = InvocationContext {
            rule_name: "a-dock-red-returns-the-build-to-its-station".into(),
            triggering_event_id: "evt-dock-red-1".into(),
            triggering_topic: "jobs.job.updated".into(),
            event_payload: json!({"id": CAR, "kind": "ship-a-change", "status": "open",
                                  "metadata": car.metadata.clone()}),
            event_timestamp: Some(at.parse().unwrap()),
        };
        dock::JobsDockRedReturnsTheBuild::new(api.base.clone())
            .invoke(&[], &ctx)
            .await
            .expect("the dock red returns");
        let note = build_now(jobs).await.metadata[dock::NOTE_KEY].clone();
        assert_eq!(note["gate_run"]["id"], json!(red.gate_run), "{note}");
    }

    /// Review 48c8d06b (backlog 36ff8331): a hand's fresh nomination on a
    /// build READY and nobody's, then the dock's red on the car. That
    /// return found the build at its station already, released no claim
    /// and wrote its note alone, so nothing spent the nomination: a later
    /// CHANGES leaves it on the step, still standing, and names nobody.
    #[tokio::test]
    async fn a_dock_red_on_a_waiting_build_does_not_spend_a_fresh_nomination() {
        use boss_core::job::StepStatus;
        let record = hands_record("agent-claude", "2026-12-13T09:00:00Z");
        let (api, jobs) = real_door(
            StepStatus::Ready,
            None,
            json!({EDGE_KEY: BUILDER, "nomination_requested": record.clone()}),
        )
        .await;
        dock_red_returns(&api, &jobs, "2026-12-13T10:00:00Z").await;
        fire(&api, verdict(REVIEWER, "changes", H1))
            .await
            .expect("noted");
        let s = build_now(&jobs).await;
        assert_eq!(s.metadata["nomination_requested"], record, "{}", s.metadata);
        assert_eq!(s.assignee_id, None, "{}", s.metadata);
        assert_eq!(
            boss_jobs::step_release::standing_nomination(&s.metadata, "nomination_requested"),
            Some("agent-claude")
        );
    }

    /// The other side (review a470cb30 F3): a claim that DID end spends
    /// the nomination before it, whether the dock's red released it
    /// itself, or found the build waiting after a red gate had — the two
    /// returns share the `returned_for_red` key, so the dock's note
    /// replaces the record that named the ended run. A CHANGES after it
    /// names nobody either way.
    #[tokio::test]
    async fn a_claim_that_ended_is_still_spent_under_a_dock_reds_note() {
        use boss_core::job::StepStatus;
        let nomination = hands_record("agent-claude", "2026-12-03T14:52:06Z");
        for (case, status, holder, red_gate) in [
            (
                "the dock red released it",
                StepStatus::Active,
                Some("agent-claude"),
                Json::Null,
            ),
            (
                "a red gate released it first",
                StepStatus::Ready,
                None,
                json!({"from_run": BUILDER, "at": "2026-12-12T08:00:00Z"}),
            ),
        ] {
            let mut md = json!({EDGE_KEY: BUILDER, "nomination_requested": nomination.clone()});
            if !red_gate.is_null() {
                md["returned_for_red"] = red_gate;
            }
            let (api, jobs) = real_door(status, holder, md).await;
            dock_red_returns(&api, &jobs, "2026-12-13T10:00:00Z").await;
            assert_eq!(build_now(&jobs).await.status, StepStatus::Ready, "{case}");
            fire(&api, verdict(REVIEWER, "changes", H1))
                .await
                .expect("returned");
            let s = build_now(&jobs).await;
            assert_eq!(s.assignee_id, None, "{case}: {}", s.metadata);
            assert_eq!(
                boss_jobs::step_release::standing_nomination(&s.metadata, "nomination_requested"),
                None,
                "{case}: {}",
                s.metadata
            );
        }
    }

    /// The record `boss step nominate` leaves, and the jobs API's own
    /// reading of whether it still stands: the CHANGES note is one of the
    /// records that can spend it (`step_release::CLAIM_ENDED_RECORDS`).
    const NOMINATION_KEY: &str = boss_jobs::human_only::NOMINATION_KEY;

    fn standing(metadata: &Json) -> Option<&str> {
        boss_jobs::step_release::standing_nomination(metadata, NOMINATION_KEY)
    }

    /// PURE, the date order of F3's fix: a nomination dated before a
    /// record of a claim that ended no longer stands, whichever of the
    /// reclaim handler's records it is; one dated after stands (a hand's
    /// nomination made since the release), and so does an undated one or
    /// one beside an undated release, as the jobs API reads them.
    #[test]
    fn a_nomination_stands_only_when_no_claim_ended_after_it() {
        let req = |at: Option<&str>| match at {
            Some(at) => json!({"assignee_id": "agent-claude", "at": at}),
            None => json!({"assignee_id": "agent-claude"}),
        };
        for key in boss_jobs::step_release::CLAIM_ENDED_RECORDS {
            let ended = json!({"from_run": BUILDER, "at": "2026-12-14T09:00:00+00:00"});
            let spent = json!({NOMINATION_KEY: req(Some("2026-12-03T14:52:06Z")),
                               key: ended.clone()});
            assert_eq!(standing(&spent), None, "{key}");
            let fresh = json!({NOMINATION_KEY: req(Some("2026-12-14T09:30:00Z")),
                               key: ended.clone()});
            assert_eq!(standing(&fresh), Some("agent-claude"), "{key}");
            let undated = json!({NOMINATION_KEY: req(None), key: ended});
            assert_eq!(standing(&undated), Some("agent-claude"), "{key}");
            let undated_release = json!({NOMINATION_KEY: req(Some("2026-12-03T14:52:06Z")),
                                         key: {"from_run": "r"}});
            assert_eq!(standing(&undated_release), Some("agent-claude"), "{key}");
        }
    }

    /// Only a record that names the claim it released spends a nomination
    /// (backlog 36ff8331): the dock's red writes `released: null` on a
    /// build that was already waiting. A dated instant it carried over
    /// from the record it replaced still does, judged at that instant.
    #[test]
    fn a_record_that_released_no_claim_spends_nothing() {
        let on = |record: Json| {
            json!({NOMINATION_KEY: {"assignee_id": "agent-claude",
                                    "at": "2026-12-13T09:00:00Z"},
                   "returned_for_red": record})
        };
        let at = "2026-12-13T10:00:00+00:00";
        for (record, stands) in [
            (json!({"at": at}), true),
            (json!({"at": at, "released": null}), true),
            (json!({"at": at, "released": " ", "from_run": null}), true),
            (json!({"at": at, "released": "agent-claude"}), false),
            (json!({"at": at, "from_run": BUILDER}), false),
            (
                json!({"at": at, "released": null, "claim_ended_at": at}),
                false,
            ),
            (
                json!({"at": at, "claim_ended_at": "2026-12-13T08:00:00+00:00"}),
                true,
            ),
        ] {
            assert_eq!(standing(&on(record.clone())).is_some(), stands, "{record}");
        }
    }

    /// THE LIST IS HELD TO THE RULES (CLAUDE.md §9a; backlog 36ff8331).
    /// The reclaim handler writes its release under each rule's
    /// `evidence_key`, and a key this list lacks reads a spent nomination
    /// as standing (review a470cb30 F3). Both ways: a listed key neither a
    /// reclaim rule nor a handler writes any more is dead. The handlers'
    /// own keys are their constants, held to their doors by boss-testing's
    /// `every_door_that_hands_a_step_back_says_so_where_the_reader_looks`.
    #[test]
    fn every_record_a_reclaim_rule_writes_can_spend_a_nomination() {
        use crate::handlers::jobs_reclaim_abandoned_step::{
            CLOSED_EVIDENCE_KEY, DEFAULT_EVIDENCE_KEY, JobsReclaimAbandonedStep,
        };
        use boss_jobs::step_release::CLAIM_ENDED_RECORDS;
        let dir = boss_testing::dispatcher_rules_dir();
        let raw = boss_dispatcher::rules::registry::parse_raw_path(&dir)
            .unwrap_or_else(|e| panic!("parse {}: {e}", dir.display()));
        let reclaim = JobsReclaimAbandonedStep::new("").name();
        let mut written = std::collections::BTreeSet::new();
        for rule in &raw.rules {
            for step in rule.do_steps.iter().filter(|s| s.handler == reclaim) {
                // An arg is an expression source, so a literal is quoted.
                let arg = |k: &str| step.args.get(k).map(|v| v.trim_matches('"').to_string());
                let key = arg("evidence_key").unwrap_or_else(|| {
                    match arg("ended") {
                        Some(_) => CLOSED_EVIDENCE_KEY,
                        None => DEFAULT_EVIDENCE_KEY,
                    }
                    .to_string()
                });
                assert!(
                    CLAIM_ENDED_RECORDS.contains(&key.as_str()),
                    "rule {} records a claim's end under `{key}`, which CLAIM_ENDED_RECORDS \
                     lacks: a nomination that claim spent would read as standing",
                    rule.name
                );
                written.insert(key);
            }
        }
        written.extend(
            [
                crate::handlers::jobs_urgent_item_watch::RELEASE_KEY,
                crate::handlers::jobs_release_executor_refused::NOTE_KEY,
                NOTE_KEY,
            ]
            .map(str::to_string),
        );
        for key in CLAIM_ENDED_RECORDS {
            assert!(written.contains(key), "nothing writes `{key}`");
        }
    }
}
