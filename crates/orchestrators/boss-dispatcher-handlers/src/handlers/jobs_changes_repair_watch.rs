//! `jobs.changes_repair_watch` — every hour, each HELD car whose review
//! stands at a CHANGES verdict is judged again: its item's build is
//! returned to its station by the same judgement the verdict's own rule
//! makes. A CHANGES still owed a repair at the held head past the rule's
//! bound files one alarm (backlogs 205ce78a and 8493ca22).
//!
//! THE CASE. Measured 2026-11-21 16:14-16:30Z (triage run 85bad576, every
//! car read whole): of 15 held cars standing at CHANGES, 11 were stranded.
//! Seven had been returned to their station by
//! `a-changes-verdict-returns-the-build-to-its-station` and never pulled —
//! ready, nobody's, standard, behind 1365 open items for 2.1 to 3.5 days.
//! Four stood ACTIVE on a closed run: the rule fires only on the review
//! run's own writes, and it leaves a build whose run edge names an open
//! run (the builder's run still unreported at verdict time, by design).
//! When that run closed later, or a repair run ended refused, no write to
//! the review run followed, so nothing judged the build again. The oldest,
//! d59e29b5, was eight days old; each held a built, gated car off the
//! train, and nothing alarmed.
//!
//! THE RETURN IS THE VERDICT RULE'S, re-run on age instead of on a write:
//! `changes_of` reads the verdict off the car's reviewer of record,
//! `owed_item` asks the repair door's facts of the car, and
//! `return_build` releases a build whose run edge names no open run,
//! nominates it to the car's builder seat and leaves the
//! `returned_for_changes` note — the same functions, so the two rules
//! cannot judge one car two ways, and there is ONE return, to the
//! builder (be65f8ef, design 077a05c6 §4 #1): the sweep is its backstop
//! for the facts no write announces, never a second route. A noted build
//! still ready and nobody's — returned before the seat, or its
//! nomination refused — is nominated here, when its car is one this
//! sweep reads: OPEN and HELD at a CHANGES. A build returned for a car
//! since closed is not a repair (the repair door admits none), and is
//! left at its station; on 2026-12-13 07:18Z that was 34 of the 44
//! returned builds standing ready and nobody's (review 72d0c9c8 F2). One widening, in
//! [`sweep_plan`]: a build carrying THIS verdict's note and active again
//! is a repair someone took after the return. The event rule leaves it as
//! the holder's; the sweep releases it when its run edge names a run that
//! has CLOSED (b007e3e3: repair run 7cb3a88a closed refused, the build
//! still active on agent-codex). A noted build with no run edge is a
//! hand's claim, and is left.
//!
//! THE ALARM reads the head recorded on the hold, as the yard does.
//! A parked repair or refresh advances that binding when it moves the
//! held car. An aged CHANGES at the recorded head is still owed a repair.
//! A different recorded head owes a re-review. Missing or abbreviated
//! evidence leaves the obligation unjudged. An open alarm deduplicates
//! by car, and the alarm records the review, item and build state.
//!
//! A DUPLICATE CLOSE SETTLES THE ALARM while nothing it judged has moved
//! (backlog 1f4fe3a0). The class's triage closes the alarm as a
//! duplicate of the car's own item, whose ready build is the repair
//! door, and closing re-armed the watch: car 82cea0a5's alarm was closed
//! so at ~02:40Z on 2026-12-08 and re-filed at 03:00:01Z with car, head,
//! review and build all unchanged, and 21 of 22 same-car re-filings over
//! the three weeks before carried their predecessor's head and review.
//! So with no open alarm, the car's NEWEST closed alarm holds the next
//! one when it was closed `duplicate` at this held head and this review
//! run and the packet it names still reads open ([`settling_original`]).
//! A new head, a new review or the original closing files again, and so
//! does every doubt: a closed listing, an original or a recorded head or
//! review that cannot be read files, as it did before.
//!
//! IT TELLS THE OWNER, as `jobs.unheld_review_watch` does: an alarm
//! assigned to nobody pages nobody (backlog 35dabc3d), so a filing is
//! followed by a `direct` message to the platform owner, re-sent under
//! the same collapsing id while the alarm is open.

use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::car_release;
use boss_jobs::channels::InputChannel;
use chrono::{DateTime, Utc};
use serde_json::{Value as Json, json};

use super::alarm_item::{self, Occurrence, Raised};
use super::common::{
    api_client, jobs_where, jobs_where_slim, open_jobs_of_kind, owner_for_filing, tell_owner,
    with_lane,
};
use super::jobs_changes_return_the_build::{
    Changes, EDGE_KEY, Plan, Returned, build_step, changes_of, nominee_of, note_body, noted,
    owed_item, plan, read_job, read_roster, return_build, short, text,
};
use super::jobs_release_on_review::held_review;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.changes_repair_watch";

pub use boss_jobs::changes_alarm_retirement::{CAR_KEY, SCOPE, verdict_at};

/// The key the schedule runner writes the firing instant under, on
/// every sub-day tick.
const TICK_AT: &str = "_at";

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// The packet kind whose open board holds the cars.
    pub kind: String,
    /// How long CHANGES at the held head may stand before its car is alarmed.
    pub alarm_hours: i64,
}

/// Parse the rule's args; each refuses by name.
pub fn declaration(args: &[(String, Value)]) -> Result<Declaration, String> {
    let kind = match arg(args, "kind") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(other) => {
            return Err(format!(
                "`kind` must be a non-empty string, got a {} ({other:?})",
                other.kind()
            ));
        }
        None => return Err("`kind` is not declared on the rule".into()),
    };
    let alarm_hours = match arg(args, "alarm_hours") {
        Some(Value::Int(n)) if *n > 0 => *n,
        Some(other) => {
            return Err(format!(
                "`alarm_hours` must be a positive whole number, got a {} ({other:?})",
                other.kind()
            ));
        }
        None => return Err("`alarm_hours` is not declared on the rule".into()),
    };
    Ok(Declaration { kind, alarm_hours })
}

/// PURE: each open car on the board whose review step is HELD, with the
/// run its review stands on (`car_release::reviewer_of_record`, the run
/// the repair door reads). A held car with no reviewer has no verdict.
pub fn held_cars(packets: &[Json]) -> Vec<(&Json, &str)> {
    packets
        .iter()
        .filter(|car| text(car, "/status") == "open" && held_review(car).is_some())
        .filter_map(|car| car_release::reviewer_of_record(car).map(|run| (car, run)))
        .collect()
}

/// PURE: the verdict rule's plan for the build ([`plan`]), widened by one
/// case (module doc): a build this verdict already returned and someone
/// took again is released when its run edge names a run — the release
/// then judges that run, and leaves it unless it has closed.
pub(crate) fn sweep_plan<'a>(item: &'a Json, changes: &Changes) -> Plan<'a> {
    match plan(item, changes) {
        Plan::Leave(why) => match build_step(item) {
            Some(step)
                if text(item, "/status") == "open"
                    && text(step, "/status") == "active"
                    && noted(step, changes) =>
            {
                let edge = text(step, &format!("/metadata/{EDGE_KEY}"));
                if edge.is_empty() {
                    Plan::Leave(format!("{why}, on no run edge: a hand's claim"))
                } else {
                    Plan::Release {
                        step,
                        edge: Some(edge),
                    }
                }
            }
            _ => Plan::Leave(why),
        },
        other => other,
    }
}

/// PURE: the build as the sweep read it, for the alarm's reader.
pub fn build_state(item: &Json) -> String {
    match build_step(item) {
        None => format!("item {} has no build step", short(text(item, "/id"))),
        Some(step) => {
            let holder = Some(text(step, "/assignee_id")).filter(|h| !h.is_empty());
            let edge = text(step, &format!("/metadata/{EDGE_KEY}"));
            format!(
                "build {}, held by {}, run edge {}",
                text(step, "/status"),
                holder.unwrap_or("nobody"),
                if edge.is_empty() { "none" } else { short(edge) }
            )
        }
    }
}

/// One car past its bound with no repair gate-run.
#[derive(Debug, Clone, PartialEq)]
pub struct Unrepaired {
    pub car: String,
    pub car_title: String,
    pub branch: String,
    pub review_run: String,
    pub item: String,
    pub head: String,
    pub verdict_at: DateTime<Utc>,
    pub waited_hours: f64,
    pub bound_hours: i64,
    /// What the sweep found, or did, with the item's build.
    pub build: String,
}

/// PURE: the hours from `since` to `now`, to a tenth.
pub fn waited_hours(since: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    ((now - since).num_seconds() as f64 / 360.0).round() / 10.0
}

/// PURE: the packet that settles `u`'s next alarm, read off the car's
/// closed alarms (module doc, backlog 1f4fe3a0): the NEWEST closed alarm
/// on the car, when it was closed as a duplicate
/// ([`alarm_item::duplicate_of`]) at `u`'s head and review run. Whether
/// that packet is still open is the caller's read.
///
/// Fail-closed: an alarm with no readable `opened_at` leaves the newest
/// unknown, and a blank head or review on either side matches nothing,
/// so each answers `None` and the car is alarmed.
pub fn settling_original<'a>(closed: &'a [Json], u: &Unrepaired) -> Option<&'a str> {
    let mut newest: Option<(DateTime<Utc>, &Json)> = None;
    for alarm in closed.iter().filter(|a| {
        text(a, "/status") == "closed"
            && text(a, "/metadata/scope") == SCOPE
            && text(a, &format!("/metadata/{CAR_KEY}")) == u.car
    }) {
        let at = DateTime::parse_from_rfc3339(text(alarm, "/opened_at"))
            .ok()?
            .with_timezone(&Utc);
        if newest.is_none_or(|(seen, _)| at > seen) {
            newest = Some((at, alarm));
        }
    }
    let (_, alarm) = newest?;
    let same = |key: &str, now: &str| !now.is_empty() && text(alarm, key) == now;
    (same("/metadata/reviewed_sha", &u.head) && same("/metadata/review_run", &u.review_run))
        .then(|| alarm_item::duplicate_of(alarm))
        .flatten()
}

/// The alarm one unrepaired car files.
pub fn alarm_body(u: &Unrepaired, owner: &str, now: DateTime<Utc>, rule: &str) -> Json {
    let detail = format!(
        "Raised by {HANDLER} (rule {rule}, backlog 205ce78a) at {now}: held car {car} ({title}) \
         has stood {h}h at a CHANGES verdict from review run {run}, recorded {at} at head {head}, \
         against a bound of {b}h. The hold on {branch} still records that head. \
         Its item {item}: {build}. A returned build is nominated to the seat that built the car, \
         whose pull takes it where it stands; `boss dispatch {item}` admits it as this car's \
         REPAIR and briefs the findings. While \
         this alarm stays open the car is not alarmed again. Closed as a duplicate of a packet, \
         it stays settled while that packet is open and the held head and this review are \
         unchanged; any other close re-arms the watch.",
        now = now.to_rfc3339(),
        car = u.car,
        title = u.car_title,
        h = u.waited_hours,
        run = u.review_run,
        at = u.verdict_at.to_rfc3339(),
        head = short(&u.head),
        b = u.bound_hours,
        branch = u.branch,
        item = if u.item.is_empty() {
            "(none named)"
        } else {
            u.item.as_str()
        },
        build = u.build,
    );
    let metadata = json!({
        "area": "jobs",
        "scope": SCOPE,
        CAR_KEY: u.car,
        "car": u.car,
        "branch": u.branch,
        "review_run": u.review_run,
        "item": u.item,
        "reviewed_sha": u.head,
        "verdict_at": u.verdict_at.to_rfc3339(),
        "waited_hours": u.waited_hours,
        "bound_hours": u.bound_hours,
        "build": u.build,
        "measured_at": now.to_rfc3339(),
        "detail": detail,
    });
    json!({
        "kind": "backlog-item",
        "title": format!(
            "UNREPAIRED CHANGES: car {} ({}) {}h at review {}'s CHANGES on the held head",
            short(&u.car),
            u.car_title,
            u.waited_hours,
            short(&u.review_run),
        ),
        "subject": {"subject_kind": "custom", "id": u.car},
        "owner_id": owner,
        "priority": "urgent",
        "status": "open",
        "tags": [],
        "metadata": with_lane(metadata, InputChannel::Telemetry),
    })
}

pub struct JobsChangesRepairWatch {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    messages_base: String,
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl JobsChangesRepairWatch {
    pub fn new(
        jobs_base: impl Into<String>,
        messages_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            messages_base: messages_base.into(),
            owner,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// The verdict rule's return, judged again: what it did or found,
    /// for the alarm's reader. `agents` is the registry's reading, read
    /// once per sweep and only when a car is owed a write: `Err` names
    /// why it named no seat ([`read_roster`]).
    async fn return_the_build(
        &self,
        car: &Json,
        changes: &Changes,
        now: DateTime<Utc>,
        agents: &mut Option<Result<Vec<Json>, String>>,
        rule: &str,
    ) -> Result<(String, String), HandlerError> {
        let item_id = match owed_item(car, changes) {
            Ok(item) => item,
            Err(why) => {
                // The car's own link, for the alarm, when the door refuses.
                let named = [boss_jobs::car::BACKLOG_ITEM, boss_jobs::car::PARTIAL_ITEM]
                    .into_iter()
                    .map(|key| text(car, &format!("/metadata/{key}")))
                    .find(|item| !item.is_empty())
                    .unwrap_or_default();
                return Ok((named.to_string(), format!("not returned: {why}")));
            }
        };
        let Some(item) = read_job(&self.client, self.base(), &item_id).await? else {
            return Ok((item_id, "the item is gone (404)".into()));
        };
        let state = build_state(&item);
        let plan = sweep_plan(&item, changes);
        if let Plan::Leave(why) = &plan {
            return Ok((item_id, format!("{state} — left: {why}")));
        }
        let at = now.to_rfc3339();
        // The roster only names the seat (review 1245c9c4 F1): one that
        // names none is the note's and the alarm's `unnominated`, never a
        // stop before the return or the alarm. Read once per sweep.
        let roster = match agents.take() {
            Some(roster) => roster,
            None => read_roster(&self.client, self.base(), rule).await,
        };
        let nominee = nominee_of(
            &self.client,
            self.base(),
            car,
            &roster,
            changes,
            rule,
            Some(at.as_str()),
        )
        .await;
        *agents = Some(roster);
        let note = |released: Option<&str>, nominated: Result<&str, &str>| {
            note_body(
                car,
                &item_id,
                changes,
                released,
                nominated,
                Some(at.as_str()),
                rule,
            )
        };
        let did = match return_build(
            &self.client,
            self.base(),
            rule,
            &item_id,
            plan,
            Some(&nominee),
            note,
        )
        .await?
        {
            Returned::Left(why) => format!("{state} — left: {why}"),
            Returned::Noted {
                released,
                nominated,
            } => {
                tracing::info!(rule, car = %changes.car, item = %item_id,
                    released = released.as_deref().unwrap_or("nobody"),
                    nominated = ?nominated,
                    "{HANDLER}: returned the item's build to the car's builder for its repair");
                let to = match &nominated {
                    Ok(seat) => format!("to its builder's seat {seat}"),
                    Err(why) => format!("to its station, nominated to nobody ({why})"),
                };
                format!(
                    "returned {to} by this sweep (was {state}; released from {})",
                    released.as_deref().unwrap_or("nobody, it was waiting")
                )
            }
            Returned::Nominated(seat) => {
                tracing::info!(rule, car = %changes.car, item = %item_id, seat = %seat,
                    "{HANDLER}: nominated a returned build to the car's builder");
                format!("nominated to its builder's seat {seat} by this sweep (was {state})")
            }
        };
        Ok((item_id, did))
    }

    /// The open packet a duplicate close of `u`'s car settles its next
    /// alarm on, or `None` to file it (module doc, backlog 1f4fe3a0).
    /// Every failed or doubtful read answers `None`: it is logged and the
    /// car is alarmed, never held on a guess. The read is per car, by the
    /// subject every alarm names, so it grows with one car's closed
    /// alarms rather than with all of them.
    async fn settled_by(&self, u: &Unrepaired, rule: &str) -> Option<String> {
        let filter = format!(
            "kind=backlog-item&status=closed&subject_id={}&metadata_has={CAR_KEY}",
            u.car
        );
        let closed = match jobs_where(&self.client, self.base(), &filter, rule).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(rule, car = %u.car,
                    "{HANDLER}: the car's closed alarms are unreadable, so no settle holds: {e}");
                return None;
            }
        };
        let original = settling_original(&closed, u)?;
        match read_job(&self.client, self.base(), original).await {
            Ok(Some(row)) if text(&row, "/status") == "open" => Some(original.to_string()),
            Ok(Some(row)) => {
                tracing::info!(rule, car = %u.car, original,
                    status = text(&row, "/status"),
                    "{HANDLER}: the original a duplicate close named is no longer open");
                None
            }
            Ok(None) => {
                tracing::info!(rule, car = %u.car, original,
                    "{HANDLER}: the original a duplicate close named is gone (404)");
                None
            }
            Err(e) => {
                tracing::warn!(rule, car = %u.car, original,
                    "{HANDLER}: the original a duplicate close named is unreadable: {e}");
                None
            }
        }
    }
}

#[async_trait]
impl Handler for JobsChangesRepairWatch {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let decl = declaration(args).map_err(HandlerError::Permanent)?;
        let now = ctx
            .event_payload
            .get(TICK_AT)
            .and_then(Json::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| {
                HandlerError::Permanent(format!(
                    "the firing carries no `{TICK_AT}` — {HANDLER} judges hours and needs a \
                     sub-day cadence (hourly, every-<n>-minutes)"
                ))
            })?;

        let packets = open_jobs_of_kind(&self.client, self.base(), &decl.kind, rule).await?;
        let held = held_cars(&packets);
        let mut unrepaired: Vec<Unrepaired> = Vec::new();
        let mut undated = 0usize;
        let mut unjudged_head = 0usize;
        let mut agents: Option<Result<Vec<Json>, String>> = None;
        for (car, reviewer) in &held {
            let Some(run) = read_job(&self.client, self.base(), reviewer).await? else {
                continue;
            };
            // A release, no verdict yet, or a review of another car.
            let Some(changes) = changes_of(&run).filter(|c| c.car == text(car, "/id")) else {
                continue;
            };
            let (item, build) = self
                .return_the_build(car, &changes, now, &mut agents, rule)
                .await?;
            if !changes.run.eq_ignore_ascii_case(reviewer)
                || car_release::builder_run(car) == Some(changes.run.as_str())
            {
                continue;
            }
            let Some(at) = verdict_at(&run) else {
                undated += 1;
                tracing::warn!(rule, car = %changes.car, review = %changes.run,
                    "{HANDLER}: the CHANGES verdict carries no readable `at`, so its age is unjudged");
                continue;
            };
            let waited = waited_hours(at, now);
            if waited <= decl.alarm_hours as f64 {
                continue;
            }
            let held_head = car_release::hold_sha(car);
            match held_head.and_then(|head| car_release::reviewed_head_matches(head, &changes.head))
            {
                Some(true) => {}
                Some(false) => {
                    tracing::info!(rule, car = %changes.car, review = %changes.run,
                        "{HANDLER}: the recorded heads differ; the car owes a re-review");
                    continue;
                }
                None => {
                    unjudged_head += 1;
                    tracing::warn!(rule, car = %changes.car, review = %changes.run,
                        "{HANDLER}: a held or reviewed head is missing or unreadable");
                    continue;
                }
            }
            unrepaired.push(Unrepaired {
                car: changes.car.clone(),
                car_title: text(car, "/title").to_string(),
                branch: text(car, "/metadata/branch").to_string(),
                review_run: changes.run.clone(),
                item,
                head: changes.head.clone(),
                verdict_at: at,
                waited_hours: waited,
                bound_hours: decl.alarm_hours,
                build,
            });
        }
        if unrepaired.is_empty() {
            tracing::info!(
                rule,
                held = held.len(),
                undated,
                unjudged_head,
                "{HANDLER}: no unrepaired CHANGES"
            );
            return Ok(());
        }

        let open = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind=backlog-item&status=open&metadata_has={CAR_KEY}"),
            rule,
        )
        .await?;
        // An open alarm is assigned to nobody, so its owner is told
        // directly; the re-send collapses on its id (backlog 35dabc3d).
        for alarm in open
            .iter()
            .filter(|a| a.pointer("/metadata/scope").and_then(Json::as_str) == Some(SCOPE))
        {
            let id = text(alarm, "/id");
            let to = text(alarm, "/owner_id");
            tell_owner(
                &self.client,
                &self.messages_base,
                SCOPE,
                id,
                alarm,
                to,
                rule,
            )
            .await?;
        }
        let owner = owner_for_filing(self.owner.as_ref(), rule).await;
        let mut filed = 0usize;
        let mut settled = 0usize;
        for u in &unrepaired {
            let held = alarm_item::open_item(&open, CAR_KEY, &u.car);
            if held.is_none()
                && let Some(original) = self.settled_by(u, rule).await
            {
                settled += 1;
                tracing::info!(rule, car = %u.car, review = %u.review_run, original,
                    "{HANDLER}: the car's last alarm was closed as a duplicate of an open \
                     packet at this head and review; not re-filed");
                continue;
            }
            let occ = Occurrence::new(
                now.to_rfc3339(),
                format!(
                    "{}h at review {}'s CHANGES on the held head",
                    u.waited_hours,
                    short(&u.review_run)
                ),
            );
            let alarm = alarm_body(u, &owner, now, rule);
            let raised = alarm_item::raise_minted(
                &self.client,
                self.base(),
                held,
                alarm.clone(),
                &occ,
                Default::default(),
                rule,
            )
            .await?;
            if let Raised::Filed(Some(id)) = &raised {
                tell_owner(
                    &self.client,
                    &self.messages_base,
                    SCOPE,
                    id,
                    &alarm,
                    &owner,
                    rule,
                )
                .await?;
                filed += 1;
            }
        }
        tracing::info!(
            rule,
            held = held.len(),
            unrepaired = unrepaired.len(),
            undated,
            unjudged_head,
            filed,
            settled,
            "{HANDLER}: read {} open {} packet(s)",
            packets.len(),
            decl.kind
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::jobs_changes_return_the_build::NOTE_KEY;
    use super::super::listing_stub;
    use super::*;

    const RULE: &str = "a-changes-held-car-is-returned-and-alarmed-until-repaired";
    const NOW: &str = "2026-11-21T17:00:00+00:00";
    const CAR: &str = "d59e29b5-0000-4000-8000-000000000000";
    const ITEM: &str = "56b81861-0000-4000-8000-000000000000";
    const REVIEWER: &str = "ff17eca5-0000-4000-8000-000000000000";
    const BUILDER: &str = "39a3dbc6-0000-4000-8000-000000000000";
    const REPAIR: &str = "7cb3a88a-0000-4000-8000-000000000000";
    const BUILD_STEP: &str = "00000000-0000-4000-8000-000000000b1d";
    const H1: &str = "b9c34453b9c34453b9c34453b9c34453b9c34453";
    const H2: &str = "85ec71cd85ec71cd85ec71cd85ec71cd85ec71cd";
    const BRANCH: &str = "feat/job-convert-cohort-mode";

    fn args() -> Vec<(String, Value)> {
        vec![
            ("kind".into(), Value::String("ship-a-change".into())),
            ("alarm_hours".into(), Value::Int(12)),
        ]
    }

    /// A held car in the shape the live board had: its review step held
    /// at `hold_sha`, dispatched to the reviewer run.
    fn held_car(hold_sha: &str) -> Json {
        json!({"id": CAR, "kind": "ship-a-change", "status": "open",
               "title": "boss job convert moves a cohort",
               "metadata": {"branch": BRANCH, "agent_run": BUILDER,
                            "built_by": "claude@algedonic.dev", "backlog_item": ITEM},
               "steps": [{"id": "00000000-0000-4000-8000-000000000003", "spec_slug": "review",
                          "title": boss_jobs::car::REVIEW, "status": "active",
                          "metadata": {"hold": "touches an ops verb", "hold_sha": hold_sha,
                                       "agent_run": REVIEWER}}]})
    }

    fn verdict(v: &str, sha: &str, at: &str) -> Json {
        json!({"id": REVIEWER, "kind": "agent-run", "status": "closed",
               "metadata": {"packet": CAR, "step": "review",
                   "review": {"car": CAR, "branch": BRANCH, "reviewed_sha": sha,
                              "verdict": v, "at": at}}})
    }

    fn item(status: &str, holder: Option<&str>, edge: Option<&str>, noted: bool) -> Json {
        let mut md = json!({"agent_profile": "builder"});
        if let Some(e) = edge {
            md[EDGE_KEY] = json!(e);
        }
        if noted {
            md[NOTE_KEY] = json!({"review": REVIEWER, "head": H1});
        }
        json!({"id": ITEM, "kind": "backlog-item", "status": "open",
               "steps": [{"id": BUILD_STEP, "spec_slug": "build", "status": status,
                          "assignee_id": holder, "metadata": md}]})
    }

    fn run(id: &str, status: &str) -> Json {
        json!({"id": id, "kind": "agent-run", "status": status})
    }

    fn gate(id: &str, opened_at: &str) -> Json {
        json!({"id": id, "kind": "gate-run", "status": "closed", "opened_at": opened_at,
               "metadata": {"branch": BRANCH}})
    }

    fn listing(rows: Vec<Json>) -> Json {
        let n = rows.len();
        json!({"data": rows, "total": n})
    }

    #[test]
    fn the_declaration_names_its_kind_and_its_bound() {
        let d = declaration(&args()).unwrap();
        assert_eq!(d.kind, "ship-a-change");
        assert_eq!(d.alarm_hours, 12);
        for missing in ["kind", "alarm_hours"] {
            let a: Vec<_> = args().into_iter().filter(|(k, _)| k != missing).collect();
            assert!(declaration(&a).unwrap_err().contains(missing));
        }
        let mut bad = args();
        bad[1].1 = Value::Int(0);
        assert!(declaration(&bad).unwrap_err().contains("alarm_hours"));
    }

    #[test]
    fn only_an_open_held_car_with_a_reviewer_is_read() {
        let mut unheld = held_car(H1);
        unheld["steps"][0]["metadata"]["hold"] = json!(false);
        let mut closed = held_car(H1);
        closed["status"] = json!("closed");
        let mut unreviewed = held_car(H1);
        unreviewed["steps"][0]["metadata"]["agent_run"] = Json::Null;
        let board = vec![held_car(H1), unheld, closed, unreviewed];
        let got: Vec<&str> = held_cars(&board).into_iter().map(|(_, r)| r).collect();
        assert_eq!(got, vec![REVIEWER]);
    }

    /// b007e3e3: the build this verdict returned was taken again by a
    /// repair run that ended refused. The verdict rule leaves a noted,
    /// active build as its holder's; the sweep releases it — the release
    /// then judges the run, so an OPEN repair run still keeps it. A noted
    /// build with no run edge is a hand's claim, and is left.
    #[test]
    fn a_noted_build_taken_again_is_released_only_on_a_run_edge() {
        let changes = changes_of(&verdict("changes", H1, "2026-11-16T04:04:08Z")).unwrap();
        let taken = item("active", Some("agent-codex"), Some(REPAIR), true);
        assert!(matches!(plan(&taken, &changes), Plan::Leave(_)));
        assert!(matches!(
            sweep_plan(&taken, &changes),
            Plan::Release {
                edge: Some(REPAIR),
                ..
            }
        ));
        let by_hand = item("active", Some("emp-david"), None, true);
        assert!(matches!(sweep_plan(&by_hand, &changes), Plan::Leave(_)));
        // Returned and still nobody's: owed its nomination (be65f8ef).
        let waiting = item("ready", None, Some(BUILDER), true);
        assert!(matches!(sweep_plan(&waiting, &changes), Plan::Nominate(_)));
        let named = item("ready", Some("agent-codex"), Some(BUILDER), true);
        assert!(matches!(sweep_plan(&named, &changes), Plan::Leave(_)));
    }

    // -- end to end, against the stub jobs API ---------------------------

    const OPEN: &str = "/api/jobs?kind=ship-a-change&status=open";
    const ALARMS: &str =
        "/api/jobs?kind=backlog-item&status=open&metadata_has=changes_unrepaired_car";
    const PUT_BUILD: &str = "PUT /api/jobs/56b81861-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d";
    const PATCH_BUILD: &str = "PATCH /api/jobs/56b81861-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d/metadata";
    const NOMINATE_BUILD: &str = "POST /api/jobs/56b81861-0000-4000-8000-000000000000/steps/00000000-0000-4000-8000-000000000b1d/nominate-if-unassigned";
    const AGENTS: &str = "/api/agents";

    /// The agents registry: each seat by its row id, its login an alias.
    fn agents() -> Json {
        listing(vec![
            json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"]}),
            json!({"id": "agent-codex", "aliases": ["codex@algedonic.dev"]}),
        ])
    }

    const GATE_ROUTE: &str = "/api/jobs?kind=gate-run&metadata=%7B%22branch%22%3A%22feat%2Fjob-convert-cohort-mode%22%7D";

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: RULE.into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_day": "2026-11-21", "_at": NOW}),
        }
    }

    fn handler(stub: &listing_stub::Stub) -> Arc<JobsChangesRepairWatch> {
        JobsChangesRepairWatch::new(
            stub.base.clone(),
            stub.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
    }

    fn by_id(id: &str) -> &'static str {
        Box::leak(format!("/api/jobs/{id}").into_boxed_str())
    }

    /// The board, the reviewer's verdict, the item, the runs and the
    /// car's gate-runs as the stub answers them.
    async fn serve(
        car: Json,
        verdict: Json,
        item: Json,
        runs: Vec<Json>,
        gates: Vec<Json>,
    ) -> listing_stub::Stub {
        serve_roster(car, verdict, item, runs, gates, Some(agents())).await
    }

    /// …with the agents registry answering `roster`, or refusing the read
    /// (404) when it is `None` (review 1245c9c4 F1).
    async fn serve_roster(
        car: Json,
        verdict: Json,
        item: Json,
        runs: Vec<Json>,
        gates: Vec<Json>,
        roster: Option<Json>,
    ) -> listing_stub::Stub {
        let mut answers = vec![
            (OPEN, listing(vec![car])),
            (by_id(REVIEWER), verdict),
            (by_id(ITEM), item),
            (GATE_ROUTE, listing(gates)),
            (ALARMS, listing_stub::empty_listing()),
        ];
        if let Some(roster) = roster {
            answers.push((AGENTS, roster));
        }
        for r in runs {
            let id = text(&r, "/id").to_string();
            answers.push((by_id(&id), r));
        }
        listing_stub::serve(answers).await
    }

    /// THE CASE (d59e29b5, 2026-11-13): a CHANGES eight days old, the
    /// build active on a builder run that closed after the verdict and a
    /// matching recorded hold. One sweep returns the build to its
    /// builder's seat (be65f8ef) AND files one alarm naming the car.
    #[tokio::test]
    async fn an_eight_day_old_changes_on_a_closed_run_is_returned_and_alarmed() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-13T04:34:24Z"),
            item("active", Some("agent-codex"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![gate("g-1", "2026-11-12T01:11:36Z")],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let writes = stub.writes();
        let put = writes
            .iter()
            .position(|w| w == PUT_BUILD)
            .expect("released");
        let nominate = writes
            .iter()
            .position(|w| w == NOMINATE_BUILD)
            .expect("nominated");
        let patch = writes.iter().position(|w| w == PATCH_BUILD).expect("noted");
        assert!(
            put < nominate && nominate < patch,
            "the release, the nomination, then the note: {writes:?}"
        );
        let sent = stub.sent();
        let record = &sent.iter().find(|s| s.0 == NOMINATE_BUILD).unwrap().1;
        assert_eq!(record["assignee_id"], "agent-claude", "built_by's seat");
        assert_eq!(record["at"], NOW);
        let alarm = &sent
            .iter()
            .find(|s| s.0 == "POST /api/jobs")
            .expect("alarm")
            .1;
        assert_eq!(alarm["metadata"][CAR_KEY], CAR);
        assert_eq!(alarm["metadata"]["review_run"], REVIEWER);
        assert_eq!(alarm["metadata"]["item"], ITEM);
        assert_eq!(alarm["priority"], "urgent");
        let build = alarm["metadata"]["build"].as_str().unwrap();
        assert!(
            build.contains("returned to its builder's seat agent-claude by this sweep"),
            "{build}"
        );
        assert!(build.contains("released from agent-codex"), "{build}");
        let title = alarm["title"].as_str().unwrap();
        assert!(
            title.starts_with("UNREPAIRED CHANGES: car d59e29b5"),
            "{title}"
        );
        assert!(title.contains("204.4h"), "{title}");
        let msg = sent
            .iter()
            .find(|s| s.0 == "POST /api/messages/send")
            .expect("told");
        assert_eq!(msg.1["recipient_id"], "emp-owner");
    }

    /// Car 360f2842 (backlog ab1b663a, 2026-12-10): the reviewer's claim
    /// was freed after its CHANGES, so the step is ready and names the run
    /// only as `released.from_run`. The sweep reads that run as the
    /// reviewer of record, and the return now reads it the same way: the
    /// build goes back to its station, and the alarm says so instead of
    /// "not returned: … dispatched to (none)".
    #[tokio::test]
    async fn a_changes_whose_reviewer_claim_was_freed_is_returned_and_alarmed() {
        let mut car = held_car(H1);
        let step = &mut car["steps"][0];
        step["status"] = json!("ready");
        step["metadata"]["agent_run"] = Json::Null;
        step["metadata"][boss_jobs::step_release::KEY] = json!({
            "by": "claude@algedonic.dev", "from": "agent-claude-b",
            boss_jobs::step_release::FROM_RUN: REVIEWER});
        let stub = serve(
            car,
            verdict("changes", H1, "2026-11-13T04:34:24Z"),
            item("active", Some("agent-claude"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        let writes = stub.writes();
        assert!(
            writes.iter().any(|w| w == PUT_BUILD),
            "released: {writes:?}"
        );
        assert!(writes.iter().any(|w| w == PATCH_BUILD), "noted: {writes:?}");
        let sent = stub.sent();
        let alarm = &sent
            .iter()
            .find(|s| s.0 == "POST /api/jobs")
            .expect("alarm")
            .1;
        let build = alarm["metadata"]["build"].as_str().unwrap();
        assert!(
            build.contains("returned to its builder's seat agent-claude by this sweep"),
            "{build}"
        );
    }

    /// The seven routed and never pulled (b0eb9188 et al.), and any
    /// returned build of a HELD open car still standing ready and nobody's
    /// (of 44 on 2026-12-13 07:18Z, 34 named a car no longer open, which
    /// this sweep never reads; review 72d0c9c8 F2): the
    /// build is ready with this verdict's note. It is NOMINATED to the
    /// builder's seat, the one write on it — no release, no second note
    /// — and the car is alarmed.
    #[tokio::test]
    async fn a_returned_build_never_pulled_is_nominated_and_alarmed() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-19T13:45:33Z"),
            item("ready", None, Some(BUILDER), true),
            vec![],
            vec![gate("g-1", "2026-11-18T21:33:28Z")],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            vec![NOMINATE_BUILD, "POST /api/jobs", "POST /api/messages/send"],
            "the nomination, then the alarm and its message"
        );
        let sent = stub.sent();
        let alarm = &sent.iter().find(|s| s.0 == "POST /api/jobs").unwrap().1;
        let build = alarm["metadata"]["build"].as_str().unwrap();
        assert!(
            build.contains("nominated to its builder's seat agent-claude by this sweep"),
            "{build}"
        );
    }

    /// REVIEW 1245c9c4 F1 (2026-12-13): the backstop is not stopped by
    /// the roster it reads only to name a seat. An empty registry (which
    /// `read_agents` refuses for good) or a refused read leaves the
    /// closed-run build released and noted at its station, nominated to
    /// nobody with the roster named as why, and the eight-day CHANGES is
    /// still alarmed.
    #[tokio::test]
    async fn an_empty_or_unreadable_roster_still_returns_and_alarms() {
        for roster in [Some(listing_stub::empty_listing()), None] {
            let stub = serve_roster(
                held_car(H1),
                verdict("changes", H1, "2026-11-13T04:34:24Z"),
                item("active", Some("agent-codex"), Some(BUILDER), false),
                vec![run(BUILDER, "closed")],
                vec![gate("g-1", "2026-11-12T01:11:36Z")],
                roster.clone(),
            )
            .await;
            handler(&stub)
                .invoke(&args(), &ctx())
                .await
                .unwrap_or_else(|e| panic!("{roster:?}: the sweep is not stopped: {e}"));
            let writes = stub.writes();
            assert!(
                !writes.iter().any(|w| w == NOMINATE_BUILD),
                "{roster:?}: {writes:?}"
            );
            let put = writes.iter().position(|w| w == PUT_BUILD);
            let patch = writes.iter().position(|w| w == PATCH_BUILD);
            assert!(
                put.is_some() && put < patch,
                "{roster:?}: released, then noted: {writes:?}"
            );
            let sent = stub.sent();
            let note = &sent.iter().find(|s| s.0 == PATCH_BUILD).unwrap().1;
            let unnamed = note[NOTE_KEY]["unnominated"].as_str().unwrap();
            assert!(unnamed.contains("agents registry"), "{roster:?}: {unnamed}");
            let alarm = &sent
                .iter()
                .find(|s| s.0 == "POST /api/jobs")
                .unwrap_or_else(|| panic!("{roster:?}: alarmed: {writes:?}"))
                .1;
            let build = alarm["metadata"]["build"].as_str().unwrap();
            assert!(
                build.contains("to its station, nominated to nobody")
                    && build.contains("agents registry"),
                "{roster:?}: {build}"
            );
        }
    }

    #[tokio::test]
    async fn an_oversized_roster_error_does_not_bloat_the_alarm() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-13T04:34:24Z"),
            item("active", Some("agent-codex"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![gate("g-1", "2026-11-12T01:11:36Z")],
        )
        .await;
        stub.refuse_read_with_body(AGENTS, "x".repeat(1024 * 1024));

        handler(&stub).invoke(&args(), &ctx()).await.unwrap();

        assert!(stub.writes().iter().any(|write| write == PUT_BUILD));
        let sent = stub.sent();
        let alarm = sent
            .iter()
            .find(|(path, _)| path == "POST /api/jobs")
            .unwrap();
        let build = alarm.1["metadata"]["build"].as_str().unwrap();
        assert!(build.contains("agents registry") && build.contains("503"));
        assert!(
            build.len() < 4096,
            "unbounded build diagnostic: {} bytes",
            build.len()
        );
        let detail = alarm.1["metadata"]["detail"].as_str().unwrap();
        assert!(
            detail.len() < 8192,
            "unbounded alarm detail: {} bytes",
            detail.len()
        );
        let notification = sent
            .iter()
            .find(|(path, _)| path == "POST /api/messages/send")
            .unwrap();
        assert_eq!(notification.1["recipient_id"], "emp-owner");
    }

    /// Review a470cb30 F4: the same 1 MiB refusal on the OTHER exit — a
    /// build that already carries this verdict's note and stands ready
    /// and nobody's, so the return only nominates (`Plan::Nominate`). Its
    /// reason is bounded there too: nothing is released, and neither the
    /// alarm's `build` nor its `detail` carries the roster body.
    #[tokio::test]
    async fn an_oversized_roster_error_on_a_returned_build_does_not_bloat_the_alarm() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-13T04:34:24Z"),
            item("ready", None, Some(BUILDER), true),
            vec![],
            vec![gate("g-1", "2026-11-12T01:11:36Z")],
        )
        .await;
        stub.refuse_read_with_body(AGENTS, "x".repeat(1024 * 1024));

        handler(&stub).invoke(&args(), &ctx()).await.unwrap();

        assert!(!stub.writes().iter().any(|write| write == PUT_BUILD));
        assert!(!stub.writes().iter().any(|write| write == NOMINATE_BUILD));
        let sent = stub.sent();
        let alarm = sent
            .iter()
            .find(|(path, _)| path == "POST /api/jobs")
            .unwrap_or_else(|| panic!("alarmed: {:?}", stub.writes()));
        let build = alarm.1["metadata"]["build"].as_str().unwrap();
        assert!(
            build.contains("agents registry") && build.contains("503"),
            "{build}"
        );
        assert!(
            build.len() < 4096,
            "unbounded build diagnostic: {} bytes",
            build.len()
        );
        let detail = alarm.1["metadata"]["detail"].as_str().unwrap();
        assert!(
            detail.len() < 8192,
            "unbounded alarm detail: {} bytes",
            detail.len()
        );
    }

    /// A noted build someone already holds — nominated by a hand, say —
    /// is left whole: no second nomination over it.
    #[tokio::test]
    async fn a_returned_build_someone_holds_is_not_renominated() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-21T12:50:18Z"),
            item("ready", Some("agent-codex"), Some(BUILDER), true),
            vec![],
            vec![],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    #[tokio::test]
    async fn a_changes_verdict_at_a_different_held_head_is_not_alarmed() {
        let stub = serve(
            held_car(H2),
            verdict("changes", H1, "2026-11-18T09:57:39Z"),
            item("active", Some("agent-claude"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    #[tokio::test]
    async fn a_later_failed_gate_does_not_discharge_same_head_changes() {
        let mut failed = gate("g-failed", "2026-11-18T13:17:16Z");
        failed["metadata"]["verdict"] = json!("red");
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-18T09:57:39Z"),
            item("ready", None, Some(BUILDER), true),
            vec![],
            vec![failed],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            vec![NOMINATE_BUILD, "POST /api/jobs", "POST /api/messages/send"]
        );
        assert_eq!(stub.read_count(GATE_ROUTE), 0);
    }

    #[tokio::test]
    async fn a_missing_or_abbreviated_held_head_leaves_eligibility_unjudged() {
        // No held head is an unbound candidate the return still owes its
        // builder (the verdict rule returns it, `requires_forge_head_check`),
        // so the waiting build is nominated; an abbreviated one is a head
        // the verdict did not read, and nothing is owed. Neither is alarmed.
        for (held_head, writes) in [("", vec![NOMINATE_BUILD]), ("b9c34453", vec![])] {
            let stub = serve(
                held_car(held_head),
                verdict("changes", H1, "2026-11-18T09:57:39Z"),
                item("ready", None, Some(BUILDER), true),
                vec![],
                vec![],
            )
            .await;
            handler(&stub).invoke(&args(), &ctx()).await.unwrap();
            assert_eq!(stub.writes(), writes, "held head {held_head:?}");
        }
    }

    /// Inside the bound nothing is alarmed, though the return still runs;
    /// a RELEASE is not this rule's at all.
    #[tokio::test]
    async fn a_fresh_changes_or_a_release_files_nothing() {
        let stub = serve(
            held_car(H1),
            verdict("changes", H1, "2026-11-21T12:50:18Z"),
            item("active", Some("agent-claude"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            vec![PUT_BUILD, NOMINATE_BUILD, PATCH_BUILD],
            "returned to its builder, not alarmed"
        );

        let stub = serve(
            held_car(H1),
            verdict("release", H1, "2026-11-13T04:34:24Z"),
            item("active", Some("agent-claude"), Some(BUILDER), false),
            vec![run(BUILDER, "closed")],
            vec![],
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// An open repair run keeps the build (96257580 et al. are in flight),
    /// and a car whose alarm is open is not alarmed again — its owner's
    /// message is only re-sent under the collapsing id.
    #[tokio::test]
    async fn an_open_alarm_holds_and_an_open_repair_run_keeps_the_build() {
        let open_alarm = json!({"id": "al-1", "kind": "backlog-item", "status": "open",
            "owner_id": "emp-owner", "title": "UNREPAIRED CHANGES",
            "metadata": {"scope": SCOPE, CAR_KEY: CAR}});
        let stub = listing_stub::serve(vec![
            (OPEN, listing(vec![held_car(H1)])),
            (
                by_id(REVIEWER),
                verdict("changes", H1, "2026-11-13T04:34:24Z"),
            ),
            (
                by_id(ITEM),
                item("active", Some("agent-codex"), Some(REPAIR), true),
            ),
            (by_id(REPAIR), run(REPAIR, "open")),
            (GATE_ROUTE, listing(vec![])),
            (ALARMS, listing(vec![open_alarm])),
            (AGENTS, agents()),
        ])
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(stub.writes(), vec!["POST /api/messages/send"]);
        assert_eq!(stub.sent()[0].1["id"], "changes-unrepaired:al-1:emp-owner");
    }

    // -- a duplicate close settles the alarm (backlog 1f4fe3a0) ---------

    const ORIG: &str = "3347506e-0000-4000-8000-000000000000";
    const CLOSED_ALARMS: &str = "/api/jobs?kind=backlog-item&status=closed&subject_id=d59e29b5-0000-4000-8000-000000000000&metadata_has=changes_unrepaired_car";

    /// A closed alarm on the car, at `head` and `review`, answered as a
    /// duplicate of `dup_of` — or, with `None`, routed `build`.
    fn closed_alarm(
        id: &str,
        head: &str,
        review: &str,
        opened_at: &str,
        dup_of: Option<&str>,
    ) -> Json {
        let triage = match dup_of {
            Some(of) => json!({"disposition": "duplicate", "duplicate_of": of,
                               "evidence": "the car's own item holds the repair"}),
            None => json!({"disposition": "build", "evidence": "a real repair"}),
        };
        json!({"id": id, "kind": "backlog-item", "status": "closed", "opened_at": opened_at,
               "subject": {"subject_kind": "custom", "id": CAR},
               "metadata": {"scope": SCOPE, CAR_KEY: CAR, "car": CAR,
                            "reviewed_sha": head, "review_run": review},
               "steps": [{"id": format!("{id}-triage"), "spec_slug": "triage",
                          "status": "completed", "metadata": triage}]})
    }

    /// The live shape of 82cea0a5 (2026-12-08): an aged CHANGES at the
    /// held head, its build returned and waiting, with the car's closed
    /// alarms and the original they name answered as given (`None` is
    /// no route: a 404).
    async fn serve_settle(closed: Option<Vec<Json>>, original: Option<Json>) -> listing_stub::Stub {
        let mut answers = vec![
            (OPEN, listing(vec![held_car(H1)])),
            (
                by_id(REVIEWER),
                verdict("changes", H1, "2026-11-19T13:45:33Z"),
            ),
            (by_id(ITEM), item("ready", None, Some(BUILDER), true)),
            (ALARMS, listing_stub::empty_listing()),
            (AGENTS, agents()),
        ];
        if let Some(rows) = closed {
            answers.push((CLOSED_ALARMS, listing(rows)));
        }
        if let Some(o) = original {
            answers.push((by_id(ORIG), o));
        }
        listing_stub::serve(answers).await
    }

    fn original(status: &str) -> Json {
        json!({"id": ORIG, "kind": "backlog-item", "status": status, "steps": []})
    }

    fn alarm_filed(stub: &listing_stub::Stub) -> bool {
        stub.writes().iter().any(|w| w == "POST /api/jobs")
    }

    /// 70109309 then 35989542 on car 82cea0a5: the first alarm was
    /// closed duplicate of the car's open item, and nothing changed
    /// before the next pass. That pass files nothing.
    #[tokio::test]
    async fn a_duplicate_close_at_the_same_head_and_review_is_not_refiled() {
        let stub = serve_settle(
            Some(vec![closed_alarm(
                "al-0",
                H1,
                REVIEWER,
                "2026-11-21T02:00:01Z",
                Some(ORIG),
            )]),
            Some(original("open")),
        )
        .await;
        handler(&stub).invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            vec![NOMINATE_BUILD],
            "the build goes to its builder, and no alarm is filed"
        );
        assert_eq!(stub.read_count(by_id(ORIG)), 1, "the original was read");
    }

    /// Every new fact re-arms the watch, and so does every doubt: a
    /// settle that cannot be read is no settle.
    #[tokio::test]
    async fn a_new_fact_or_an_unreadable_read_refiles() {
        let dup = |head: &str, review: &str| {
            closed_alarm("al-0", head, review, "2026-11-21T02:00:01Z", Some(ORIG))
        };
        let cases: Vec<(&str, Option<Vec<Json>>, Option<Json>)> = vec![
            (
                "a new head",
                Some(vec![dup(H2, REVIEWER)]),
                Some(original("open")),
            ),
            (
                "a new review",
                Some(vec![dup(H1, REPAIR)]),
                Some(original("open")),
            ),
            (
                "the original closed",
                Some(vec![dup(H1, REVIEWER)]),
                Some(original("closed")),
            ),
            ("the original gone", Some(vec![dup(H1, REVIEWER)]), None),
            (
                "the original unreadable",
                Some(vec![dup(H1, REVIEWER)]),
                Some(json!({"error": "not a job"})),
            ),
            ("the closed alarms unreadable", None, Some(original("open"))),
            (
                "the closed alarm's head unread",
                Some(vec![dup("", REVIEWER)]),
                Some(original("open")),
            ),
            (
                "the closed alarm's review unread",
                Some(vec![dup(H1, "")]),
                Some(original("open")),
            ),
            (
                "the newest close is not a duplicate",
                Some(vec![
                    dup(H1, REVIEWER),
                    closed_alarm("al-1", H1, REVIEWER, "2026-11-21T03:00:01Z", None),
                ]),
                Some(original("open")),
            ),
            (
                "a close with no instant",
                Some(vec![
                    dup(H1, REVIEWER),
                    closed_alarm("al-1", H1, REVIEWER, "", Some(ORIG)),
                ]),
                Some(original("open")),
            ),
        ];
        for (case, closed, orig) in cases {
            let stub = serve_settle(closed, orig).await;
            handler(&stub).invoke(&args(), &ctx()).await.unwrap();
            assert!(alarm_filed(&stub), "{case}: {:?}", stub.writes());
        }
    }

    #[tokio::test]
    async fn a_firing_with_no_instant_is_refused() {
        let stub = listing_stub::serve(vec![]).await;
        let mut c = ctx();
        c.event_payload = json!({"_day": "2026-11-21"});
        let err = handler(&stub).invoke(&args(), &c).await.unwrap_err();
        assert!(
            matches!(err, HandlerError::Permanent(ref m) if m.contains("_at")),
            "{err}"
        );
    }

    /// The shipped rule: hourly over the open ship-a-change board, with a
    /// twelve-hour bound (the operator's, 2026-11-21).
    #[test]
    fn the_shipped_rule_sweeps_the_cars_hourly_with_a_twelve_hour_bound() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let rule = raw
            .rules
            .iter()
            .find(|r| r.do_steps.iter().any(|d| d.handler == HANDLER))
            .expect("a shipped rule invokes this handler");
        assert_eq!(rule.name, RULE);
        let args: Vec<(String, Value)> = rule
            .do_steps
            .iter()
            .flat_map(|d| d.args.iter())
            .map(|(k, v)| {
                let v = v.trim().trim_matches('"');
                let parsed = v
                    .parse::<i64>()
                    .map_or_else(|_| Value::String(v.into()), Value::Int);
                (k.clone(), parsed)
            })
            .collect();
        let d = declaration(&args).unwrap_or_else(|e| panic!("{}: {e}", rule.name));
        assert_eq!(d.kind, "ship-a-change");
        assert_eq!(d.alarm_hours, 12);
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsChangesRepairWatch::new(
            "http://unused",
            "http://unused",
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        );
        assert_eq!(h.name(), HANDLER);
        assert!(
            crate::cascade::handler_emits().contains_key(HANDLER),
            "the cascade table knows what this handler emits"
        );
    }
}
