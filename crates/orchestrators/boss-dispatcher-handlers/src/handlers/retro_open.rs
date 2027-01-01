//! `retro.open` — the week's retros, one per department the
//! departments registry holds, plus the platform's own (design
//! 3613f0af, backlog 1dffde5d).
//!
//! WHY A HANDLER AND NOT SEVEN `jobs.spawn` RULES. `jobs.spawn` opens
//! exactly one packet per invocation from literal args, and a rule's
//! `when` cannot iterate; so "one department-retro per department" as
//! rule data alone is one file PER DEPARTMENT, each naming a code the
//! registry already holds — a list living twice (CLAUDE.md §9a), and a
//! department declared on Tuesday with no retro until someone lands a
//! file. This handler reads the list at fire time from
//! `GET /api/departments` (the jobs API's read over the `departments`
//! table), so the rule stays ONE file and the registry stays the one
//! definition. WHICH registry that endpoint reads is not this
//! handler's business and changed under it on 2026-09-19 without an
//! edit here (backlog 80a77466): it served the employee Class drawer,
//! nine codes overlapping the real thirteen by five, which this rule
//! would have turned into nine wrong retros on its first firing.
//!
//! THE ROSTER HAS A FLOOR (backlog 86ebf7fc). That read answering
//! ZERO rows refuses the firing ([`departments_floor`]) rather than
//! fanning out over nothing and returning `Ok`. 80a77466 made the
//! endpoint answer an error as an error instead of as an empty list,
//! which is the half a port can do; this is the other half, because a
//! read can be honest and still hand back an empty registry, and a
//! company with no departments is broken in a way a retro cannot fix.
//! The handler warned here until this car, and a warning is not a
//! refusal: it bought a silent week with no packet anyone acts on.
//!
//! THE DEDUP IS A WEEK WINDOW, NOT `open_job_exists`. A clock rule
//! guarded by an open packet stops firing FOREVER once one packet is
//! left open, and says nothing — measured 2026-09-10, nineteen days of
//! no mirror check behind one undrained publish packet
//! (a-dedup-guard-silently-retires-a-cadence). A retro left open at
//! `review` for a fortnight must not cancel every later week's. So the
//! question asked per department is "was one opened THIS ISO WEEK?" —
//! the newest packet's `opened_on` against the firing day — which
//! makes the firing idempotent (a NAK'd retry re-asks and re-skips), a
//! catch-up burst after an outage collapses to one packet, and a
//! packet from last week suppresses nothing.
//!
//! THE PLATFORM'S RETRO RIDES THE SAME FIRING. `protocol-retro` was a
//! `cadence_rules` row (`protocol-retro-daily`, verb `open:<kind>`,
//! migration 202608282140) because on 2026-08-28 the dispatcher could
//! not yet schedule a packet; it can, and this is the sanctioned shape.
//! The rule's `platform_kind` / `platform_subject` args name it, the
//! same week window applies, and the packet keeps the subject the
//! cadence loop's `packet_body` filed under (`infra/protocol-retro`) so
//! the two mechanisms cannot file twins while the row is still active.
//! What this retires: the cadence row (an operator act — there is no
//! write door on `/api/cadence/rules`) and, after it, the `open:` verb
//! in boss-cli's cadence loop, which then has no user.
//!
//! ONLY A DEPARTMENT WITH A PROTOCOL HAS A WEEK TO REVIEW (backlog
//! a4fda30b, decided 2026-09-25; da600d10). W39 opened a retro for all
//! thirteen departments then held; ten declared no protocol, one sat
//! at `collect` for four days with nothing to collect, and seven were
//! left open when their departments retired. A department the week
//! window would open is now read through
//! `GET /api/departments/{code}/readiness` first, and one whose
//! `protocols.has` is false is SKIPPED — by name, with the reason, on
//! the platform retro this same firing opens ([`platform_packet`]'s
//! `departments_skipped`). That packet is where it belongs: the
//! protocol-retro reviews the platform's protocols, this rule among
//! them, and a skip nobody can read is the silent kind. No department
//! is exempt: IT was, by an `open_without_protocol` arg, until a8458043
//! gave it protocols (backlog ab6861a1 deleted the arg). A
//! retired department is not in the roster at all, so it is neither
//! opened nor skipped — the list read already refuses it.

use std::sync::Arc;

use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value as ExprValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use chrono::{Datelike, NaiveDate};
use serde_json::{Value, json};

use super::common::{api_client, empty_roster_refusal, get_json, owner_for_filing, post_json};

pub struct RetroOpen {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    /// Who the retros are filed to: the platform owner through the port
    /// (backlog 3c23662d), never a literal person.
    owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
}

impl RetroOpen {
    pub fn new(
        jobs_base: impl Into<String>,
        owner: Arc<dyn boss_core::platform_owner::PlatformOwner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            owner,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// The department's skip reason from its readiness read, or `None`
    /// when its retro opens. `Err` is a read that could not decide —
    /// neither an open nor a skip.
    async fn skip_for(&self, code: &str, rule_name: &str) -> Result<Option<String>, String> {
        let readiness = get_json(
            &self.client,
            &format!("{}/api/departments/{code}/readiness", self.base()),
            rule_name,
        )
        .await
        .map_err(|e| format!("readiness read failed: {e}"))?;
        let declares = declares_a_protocol(&readiness)?;
        Ok(skip_reason(code, declares))
    }
}

/// Two days in the same ISO week (Monday-anchored, the week the
/// `department-retros-weekly` rule fires on).
pub fn same_iso_week(a: NaiveDate, b: NaiveDate) -> bool {
    a.iso_week() == b.iso_week()
}

/// The week a retro opened on `day` reviews: the ISO week that ended
/// before it. The rule fires as a week begins, and naming that week left
/// each retro nothing whole to read until the next one opened and
/// superseded it (backlog ea55c96c).
pub fn reviewed_week(day: NaiveDate) -> String {
    week_label(day - chrono::Duration::days(7))
}

/// `YYYY-Www`, the ISO week `day` is in.
pub fn week_label(day: NaiveDate) -> String {
    let w = day.iso_week();
    format!("{}-W{:02}", w.year(), w.week())
}

/// What one retro's firing decides, from the newest packet's opened
/// day alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Open,
    /// A packet already opened this week: its opened day.
    AlreadyThisWeek(NaiveDate),
}

/// THE dedup, pure: open unless the newest packet was opened in the
/// firing day's ISO week. `None` (no packet ever) opens.
pub fn decide(newest_opened_on: Option<NaiveDate>, today: NaiveDate) -> Decision {
    match newest_opened_on {
        Some(d) if same_iso_week(d, today) => Decision::AlreadyThisWeek(d),
        _ => Decision::Open,
    }
}

/// The newest packet's `opened_on` out of a `/api/jobs?…&limit=1`
/// listing (newest-opened first), or `None` for an empty page.
///
/// A listing with no `data` array REFUSES (backlog d4698bc2): read as
/// an empty page it meant "no retro ever", and [`decide`] opens on
/// that — a twin of this week's retro filed on a bad answer.
pub fn newest_opened_on(listing: &Value) -> Result<Option<NaiveDate>, String> {
    let rows: Vec<Value> = super::common::rows_or_refuse(listing, "the newest-retro read")?;
    Ok(rows
        .first()
        .and_then(|r| r.get("opened_on"))
        .and_then(Value::as_str)
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()))
}

/// One department's retro packet. The Subject is the department code
/// (the `(kind, subject)` identity the silence sweep and this dedup
/// read) and `metadata.department` carries the same code — the field
/// the kind's admission contract requires and the readiness read
/// narrows on. Both are written in the one POST, so they cannot drift.
pub fn department_packet(
    kind: &str,
    code: &str,
    display_name: &str,
    today: NaiveDate,
    owner: &str,
    ctx: &InvocationContext,
) -> Value {
    json!({
        "kind": kind,
        "subject": { "subject_kind": "custom", "id": code },
        "title": format!("{display_name} retro — week {}", reviewed_week(today)),
        "owner_id": owner,
        "priority": "standard",
        "status": "open",
        "metadata": {
            "department": code,
            "week": reviewed_week(today),
            "spawned_by_rule": ctx.rule_name,
            "triggered_by_event_id": ctx.triggering_event_id,
            "triggered_by_topic": ctx.triggering_topic,
        },
        "tags": ["dispatcher-spawned"],
    })
}

/// A department this firing opened no retro for, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    pub department: String,
    pub reason: String,
}

/// Does the department declare a protocol? The readiness read's own
/// `protocols.has` (backlog a4fda30b, decided 2026-09-25) — the join
/// over the workflow registry lives once, in the jobs API, and is not
/// redone here. `null` is UNDETERMINED and refuses with the read's own
/// reason: skipping on it would read a dark registry as "no protocol".
pub fn declares_a_protocol(readiness: &Value) -> Result<bool, String> {
    let part = readiness.get("protocols");
    match part.and_then(|p| p.get("has")) {
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::Null) => Err(format!(
            "the readiness read's protocols part is undetermined: {}",
            part.and_then(|p| p.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or("no reason given")
        )),
        _ => Err(format!(
            "the readiness read carries no `protocols.has`: {readiness}"
        )),
    }
}

/// Why a department is skipped, or `None` when its retro opens. A
/// department declaring a protocol opens; one with no protocol is a
/// retro that would spend an analyst run to report zero. No department
/// is exempt — IT was until a8458043 gave it protocols (backlog
/// ab6861a1).
pub fn skip_reason(code: &str, declares: bool) -> Option<String> {
    if declares {
        return None;
    }
    Some(format!(
        "declares no protocol: GET /api/departments/{code}/readiness answered \
         protocols.has = false, so a retro would have nothing to review (backlog a4fda30b)"
    ))
}

/// The platform's own retro, under the subject the cadence loop's
/// `packet_body` already files it under so the two cannot twin. It
/// carries the firing's department skips: this is the packet that
/// reviews the platform's protocols, this rule among them, so a skip
/// lands on the record where the week's review reads it — not only in
/// a journal line (a4fda30b: "a skip is visible and not silent").
pub fn platform_packet(
    kind: &str,
    subject: &str,
    today: NaiveDate,
    owner: &str,
    skips: &[Skip],
    ctx: &InvocationContext,
) -> Value {
    let skipped: Vec<Value> = skips
        .iter()
        .map(|s| json!({ "department": s.department, "reason": s.reason }))
        .collect();
    json!({
        "kind": kind,
        "subject": { "subject_kind": "custom", "id": subject },
        "title": format!("{kind} — week {}", reviewed_week(today)),
        "owner_id": owner,
        "priority": "standard",
        "status": "open",
        "metadata": {
            "week": reviewed_week(today),
            "departments_skipped": skipped,
            "spawned_by_rule": ctx.rule_name,
            "triggered_by_event_id": ctx.triggering_event_id,
            "triggered_by_topic": ctx.triggering_topic,
        },
        "tags": ["dispatcher-spawned"],
    })
}

/// One department as `GET /api/departments` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Department {
    pub code: String,
    pub display_name: String,
}

/// The department rows out of the listing; a row without a code is
/// skipped by name in the error list, never silently.
pub fn departments(listing: &Value) -> Result<Vec<Department>, String> {
    // The judgement about a missing `data` array lives once, in
    // `common::rows_or_refuse` (backlog 833e2d0a). This reading was one
    // of the three that made it, and it keeps its own per-row check.
    let rows: Vec<Value> = super::common::rows_or_refuse(listing, "GET /api/departments")?;
    rows.iter()
        .map(|r| {
            let code = r
                .get("code")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("a department row carries no code: {r}"))?;
            Ok(Department {
                code: code.to_string(),
                display_name: r
                    .get("display_name")
                    .and_then(Value::as_str)
                    .unwrap_or(code)
                    .to_string(),
            })
        })
        .collect()
}

/// THE FLOOR on the department roster (backlog 86ebf7fc): zero
/// departments refuses the firing.
///
/// `GET /api/departments` already answers an error as an error rather
/// than as an empty list (80a77466), so an empty answer here is the
/// honest one — and it is still not a week worth firing over. A
/// company with no departments is broken in a way a retro cannot fix,
/// and a handler that fanned out over it would open zero packets,
/// return `Ok`, and buy a silent week. The floor's own reasoning, and
/// why it is `Permanent`, live once in
/// [`super::common::empty_roster_refusal`].
///
/// The refusal comes BEFORE the platform half deliberately: the whole
/// firing is judged untrustworthy, and the platform retro's absence is
/// not thereby hidden — `protocol-retro`/`infra/protocol-retro` is a
/// declared weekly cadence that `cadence.silence.sweep` watches
/// (see `cadence_roster`), so a suppressed week raises its own alarm.
pub fn departments_floor(rows: &[Department]) -> Result<(), HandlerError> {
    if rows.is_empty() {
        return Err(empty_roster_refusal(
            "retro.open",
            "departments",
            "GET /api/departments answered zero rows; a company with no departments is broken \
             in a way a retro cannot fix",
        ));
    }
    Ok(())
}

/// An optional string arg, refused when present and not a string.
fn optional_string(
    args: &[(String, ExprValue)],
    name: &str,
) -> Result<Option<String>, HandlerError> {
    match arg(args, name) {
        None => Ok(None),
        Some(ExprValue::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        Some(ExprValue::String(_)) => Ok(None),
        Some(other) => Err(HandlerError::BadArgType {
            arg: name.to_string(),
            expected: "string",
            got: other.kind(),
        }),
    }
}

#[async_trait]
impl Handler for RetroOpen {
    fn name(&self) -> &'static str {
        "retro.open"
    }

    async fn invoke(
        &self,
        args: &[(String, ExprValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let department_kind = arg_string(args, "department_kind")?;
        let platform_kind = optional_string(args, "platform_kind")?;
        let platform_subject = optional_string(args, "platform_subject")?;
        if platform_kind.is_some() != platform_subject.is_some() {
            return Err(HandlerError::Permanent(
                "retro.open: `platform_kind` and `platform_subject` are declared together or \
                 not at all — the subject is the identity the dedup and the silence sweep read"
                    .into(),
            ));
        }
        // THE FIRING'S DAY, DEFINED ON PURPOSE (backlog 2b03a2df). The
        // weekly rule fires as `clock.day`, which carries `_day` and no
        // instant (eabc5943), so this pass judges the week of the day the
        // calendar fired and stamps the one before it — never the day the
        // dispatcher got round to it, which a catch-up or redelivery
        // moves into the next week. No day on the firing is refused, not
        // guessed.
        let today = ctx.firing_day()?;
        let owner = owner_for_filing(self.owner.as_ref(), &ctx.rule_name).await;

        // The list is read, never declared: a department the registry
        // holds tonight has its retro on Monday with no edit anywhere.
        let listing = get_json(
            &self.client,
            &format!("{}/api/departments", self.base()),
            &ctx.rule_name,
        )
        .await?;
        let departments = departments(&listing).map_err(HandlerError::Downstream)?;
        departments_floor(&departments)?;

        // Best-effort accumulator, the sweep's posture: one department's
        // failed read or POST must never cost the others their retro.
        // Every failure surfaces as ONE error at the end so the firing
        // NAKs for redelivery, where the week window makes the retry
        // idempotent.
        let mut errors: Vec<String> = Vec::new();
        let mut opened = 0usize;
        let mut skips: Vec<Skip> = Vec::new();
        for d in &departments {
            let path = format!(
                "/api/jobs?kind={department_kind}&subject_id={}&limit=1",
                d.code
            );
            let newest = match get_json(
                &self.client,
                &format!("{}{path}", self.base()),
                &ctx.rule_name,
            )
            .await
            .and_then(|l| newest_opened_on(&l).map_err(HandlerError::Downstream))
            {
                Ok(newest) => newest,
                Err(e) => {
                    errors.push(format!("{}: newest-retro read failed: {e}", d.code));
                    continue;
                }
            };
            match decide(newest, today) {
                Decision::AlreadyThisWeek(day) => {
                    tracing::info!(
                        department = %d.code,
                        opened_on = %day,
                        "retro.open: a retro was opened this week already — not filing a twin"
                    );
                }
                Decision::Open => {
                    // Only a department that declares a protocol has a
                    // week to review (a4fda30b). Read AFTER the week
                    // window, so a retry re-reads nothing it settled.
                    match self.skip_for(&d.code, &ctx.rule_name).await {
                        Err(e) => {
                            errors.push(format!("{}: {e}", d.code));
                            continue;
                        }
                        Ok(Some(reason)) => {
                            tracing::info!(department = %d.code, %reason, "retro.open: skipped");
                            skips.push(Skip {
                                department: d.code.clone(),
                                reason,
                            });
                            continue;
                        }
                        Ok(None) => {}
                    }
                    let body = department_packet(
                        department_kind,
                        &d.code,
                        &d.display_name,
                        today,
                        &owner,
                        ctx,
                    );
                    match post_json(
                        &self.client,
                        &format!("{}/api/jobs", self.base()),
                        &body,
                        &ctx.rule_name,
                    )
                    .await
                    {
                        Ok(()) => {
                            opened += 1;
                            tracing::info!(department = %d.code, "retro.open: filed a {department_kind}");
                        }
                        Err(e) => errors.push(format!("{}: filing failed: {e}", d.code)),
                    }
                }
            }
        }

        if let (Some(kind), Some(subject)) = (platform_kind, platform_subject) {
            let path = format!("/api/jobs?kind={kind}&subject_id={subject}&limit=1");
            match get_json(
                &self.client,
                &format!("{}{path}", self.base()),
                &ctx.rule_name,
            )
            .await
            .and_then(|l| newest_opened_on(&l).map_err(HandlerError::Downstream))
            {
                Err(e) => errors.push(format!("{kind}: newest-retro read failed: {e}")),
                Ok(newest) => match decide(newest, today) {
                    Decision::AlreadyThisWeek(day) => {
                        tracing::info!(kind = %kind, opened_on = %day, "retro.open: the platform retro was opened this week already");
                    }
                    Decision::Open => {
                        let body = platform_packet(&kind, &subject, today, &owner, &skips, ctx);
                        match post_json(
                            &self.client,
                            &format!("{}/api/jobs", self.base()),
                            &body,
                            &ctx.rule_name,
                        )
                        .await
                        {
                            Ok(()) => {
                                opened += 1;
                                tracing::info!(kind = %kind, "retro.open: filed the platform retro");
                            }
                            Err(e) => errors.push(format!("{kind}: filing failed: {e}")),
                        }
                    }
                },
            }
        }

        tracing::info!(
            rule = %ctx.rule_name,
            week = %reviewed_week(today),
            departments = departments.len(),
            opened,
            skipped = skips.len(),
            failed = errors.len(),
            "retro.open pass complete"
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(HandlerError::Downstream(format!(
                "retro.open: {} sub-operation(s) failed this pass (every retro that could open \
                 did; the rest retry): {}",
                errors.len(),
                errors.join(" | ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("a date")
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "department-retros-weekly".into(),
            triggering_event_id: "clock-day:2026-09-21".into(),
            triggering_topic: "clock.day".into(),
            event_payload: json!({ "_day": "2026-09-21" }),
        }
    }

    /// The rule fires Monday 00:00Z; last Monday's packet is in the
    /// previous ISO week however close to midnight either was opened,
    /// so the firing opens. That is the jitter a "7 days ago" window
    /// gets wrong at the boundary.
    #[test]
    fn last_mondays_retro_does_not_suppress_this_mondays() {
        let monday = d("2026-09-21");
        assert_eq!(decide(Some(d("2026-09-14")), monday), Decision::Open);
        assert_eq!(
            decide(Some(d("2026-09-20")), monday),
            Decision::Open,
            "Sunday is last week"
        );
        assert_eq!(decide(None, monday), Decision::Open, "never opened");
    }

    /// A packet opened this week — by a retry, a catch-up firing, or a
    /// hand — suppresses, whatever its status. An OPEN packet from an
    /// earlier week does not: that is the guard that retired cadences
    /// for nineteen days (a-dedup-guard-silently-retires-a-cadence).
    #[test]
    fn this_weeks_retro_suppresses_and_an_older_open_one_does_not() {
        let wednesday = d("2026-09-23");
        assert_eq!(
            decide(Some(d("2026-09-21")), wednesday),
            Decision::AlreadyThisWeek(d("2026-09-21"))
        );
        assert_eq!(
            decide(Some(d("2026-09-27")), d("2026-09-21")),
            Decision::AlreadyThisWeek(d("2026-09-27")),
            "Sunday closes the week"
        );
        assert_eq!(
            decide(Some(d("2026-09-07")), wednesday),
            Decision::Open,
            "a fortnight-old packet, open or not, suppresses nothing"
        );
    }

    #[test]
    fn a_retro_reviews_the_week_that_ended_before_it_opened() {
        assert_eq!(reviewed_week(d("2026-12-28")), "2026-W52");
        // A late firing inside the week still names the last whole one.
        assert_eq!(reviewed_week(d("2026-12-31")), "2026-W52");
        // Across a year whose last week is 53.
        assert_eq!(reviewed_week(d("2027-01-04")), "2026-W53");
    }

    #[test]
    fn the_week_label_is_the_iso_week() {
        assert_eq!(week_label(d("2026-09-21")), "2026-W39");
        assert_eq!(week_label(d("2026-01-01")), "2026-W01");
        // ISO: 2027-01-01 is a Friday in 2026's last week.
        assert_eq!(week_label(d("2027-01-01")), "2026-W53");
    }

    #[test]
    fn the_newest_packet_is_the_first_row_of_the_listing() {
        let l = json!({ "data": [
            { "id": "a", "opened_on": "2026-09-21", "status": "open" },
            { "id": "b", "opened_on": "2026-09-14", "status": "closed" },
        ], "total": 2 });
        assert_eq!(newest_opened_on(&l), Ok(Some(d("2026-09-21"))));
        assert_eq!(
            newest_opened_on(&json!({ "data": [], "total": 0 })),
            Ok(None)
        );
    }

    /// Backlog d4698bc2: an error body read as "no retro ever", which
    /// DECIDES Open — a twin of this week's retro filed on the far
    /// side's bad answer. No `data` array refuses now, by name.
    #[test]
    fn a_newest_retro_read_with_no_data_array_refuses_rather_than_opening_a_twin() {
        let why = newest_opened_on(&json!({ "error": "x" })).expect_err("no answer");
        assert!(why.contains("no `data` array"), "{why}");
        assert!(why.contains("the newest-retro read"), "{why}");
    }

    /// THE FLOOR (backlog 86ebf7fc). A roster read that SUCCEEDS and
    /// answers zero departments is not a quiet week — it is the
    /// registry dark, or narrowed to nothing by the reader's policy
    /// scope, and firing happily over it buys a whole week of silence
    /// with no packet anyone acts on. 80a77466 made `Err` distinct
    /// from empty one layer down; this is the other half, and a
    /// warning was never it: a warning is not a refusal.
    #[test]
    fn a_roster_of_zero_departments_is_refused_not_fired() {
        let e = departments_floor(&[]).expect_err("zero departments refuses");
        assert!(
            e.is_permanent(),
            "an empty registry answers empty on every redelivery; the runner must not burn \
             the NAK budget re-asking"
        );
        let text = e.to_string();
        assert!(text.contains("retro.open"), "{text}");
        assert!(text.contains("departments roster is empty"), "{text}");
        assert!(
            text.contains("GET /api/departments"),
            "the refusal names the read an operator goes and runs: {text}"
        );
    }

    #[test]
    fn one_department_clears_the_floor() {
        assert!(
            departments_floor(&[Department {
                code: "sales".into(),
                display_name: "Sales".into(),
            }])
            .is_ok()
        );
    }

    #[test]
    fn the_department_list_is_read_by_code() {
        let l = json!({ "data": [
            { "code": "sales", "display_name": "Sales" },
            { "code": "support" },
        ], "total": 2 });
        assert_eq!(
            departments(&l).expect("rows"),
            vec![
                Department {
                    code: "sales".into(),
                    display_name: "Sales".into()
                },
                Department {
                    code: "support".into(),
                    display_name: "support".into()
                },
            ]
        );
        assert!(departments(&json!({ "data": [{ "display_name": "x" }] })).is_err());
        assert!(
            departments(&json!({ "total": 0 })).is_err(),
            "no data array is a refusal, not an empty list"
        );
    }

    /// The department packet carries the code TWICE by design — as the
    /// Subject (the `(kind, subject)` identity the dedup and the silence
    /// sweep read) and as `metadata.department` (the admission contract
    /// and the readiness read's key) — in one write.
    #[test]
    fn a_department_packet_names_its_department_as_subject_and_metadata() {
        let b = department_packet(
            "department-retro",
            "sales",
            "Sales",
            d("2026-09-21"),
            "emp-owner",
            &ctx(),
        );
        assert_eq!(b["kind"], "department-retro");
        assert_eq!(b["subject"]["id"], "sales");
        assert_eq!(b["subject"]["subject_kind"], "custom");
        assert_eq!(b["metadata"]["department"], "sales");
        assert_eq!(b["metadata"]["week"], "2026-W38");
        assert_eq!(b["metadata"]["spawned_by_rule"], "department-retros-weekly");
        assert_eq!(b["owner_id"], "emp-owner");
        assert_eq!(b["title"], "Sales retro — week 2026-W38");
    }

    /// Backlog a4fda30b: the verdict is the readiness read's own
    /// `protocols.has`, never a second join here. `null` is UNDETERMINED
    /// and refuses — read as "no protocol" it would skip a department on
    /// a registry that could not answer.
    #[test]
    fn the_protocol_verdict_is_the_readiness_reads_has() {
        let has = |v: Value| json!({ "protocols": { "has": v, "kinds": [] } });
        assert_eq!(declares_a_protocol(&has(json!(true))), Ok(true));
        assert_eq!(declares_a_protocol(&has(json!(false))), Ok(false));
        let why = declares_a_protocol(
            &json!({ "protocols": { "has": null, "reason": "registry dark" } }),
        )
        .expect_err("undetermined refuses");
        assert!(why.contains("undetermined"), "{why}");
        assert!(
            why.contains("registry dark"),
            "the refusal carries the read's reason: {why}"
        );
        assert!(
            declares_a_protocol(&json!({ "error": "x" })).is_err(),
            "no protocols part is a refusal, not a no"
        );
    }

    /// A department with no protocol is skipped WITH its reason, and IT
    /// is judged like every other department: its exemption went when
    /// a8458043 gave it protocols (backlog ab6861a1).
    #[test]
    fn a_department_without_a_protocol_is_skipped_by_name() {
        assert_eq!(skip_reason("sales", true), None);
        let why = skip_reason("support", false).expect("skipped");
        assert!(why.contains("support"), "{why}");
        assert!(why.contains("protocols.has = false"), "{why}");
        assert_eq!(skip_reason("it", true), None, "IT declares protocols");
        assert!(
            skip_reason("it", false).is_some(),
            "IT reading no protocol is skipped like any department"
        );
    }

    /// The skips ride the platform retro the same firing opens — the
    /// packet whose job is reviewing the platform's own protocols, this
    /// rule among them — so a skip is on the record, not only in a log.
    #[test]
    fn the_platform_packet_carries_the_weeks_skips() {
        let skips = vec![Skip {
            department: "support".into(),
            reason: "declares no protocol".into(),
        }];
        let b = platform_packet(
            "protocol-retro",
            "infra/protocol-retro",
            d("2026-09-28"),
            "emp-owner",
            &skips,
            &ctx(),
        );
        assert_eq!(
            b["metadata"]["departments_skipped"],
            json!([{ "department": "support", "reason": "declares no protocol" }])
        );
        let none = platform_packet(
            "protocol-retro",
            "infra/protocol-retro",
            d("2026-09-28"),
            "emp-owner",
            &[],
            &ctx(),
        );
        assert_eq!(
            none["metadata"]["departments_skipped"],
            json!([]),
            "no skips is a reading too, and says so"
        );
    }

    /// The platform retro keeps the subject boss-cli's cadence loop
    /// files under (`infra/protocol-retro`), so while the old row is
    /// still active the loop's single-open check sees this packet.
    #[test]
    fn the_platform_packet_keeps_the_cadence_loops_subject() {
        let b = platform_packet(
            "protocol-retro",
            "infra/protocol-retro",
            d("2026-09-21"),
            "emp-owner",
            &[],
            &ctx(),
        );
        assert_eq!(b["kind"], "protocol-retro");
        assert_eq!(b["subject"]["id"], "infra/protocol-retro");
        assert!(
            b["metadata"].get("department").is_none(),
            "the platform is not a department"
        );
        assert_eq!(b["metadata"]["week"], "2026-W38");
    }

    /// The args the weekly rule hands this handler.
    fn weekly_args() -> Vec<(String, ExprValue)> {
        [
            ("department_kind", "department-retro"),
            ("platform_kind", "protocol-retro"),
            ("platform_subject", "infra/protocol-retro"),
        ]
        .map(|(k, v)| (k.to_string(), ExprValue::String(v.into())))
        .to_vec()
    }

    fn owner() -> Arc<dyn boss_core::platform_owner::PlatformOwner> {
        Arc::new(boss_core::platform_owner::Fixed("emp-owner".into()))
    }

    /// The packets one firing files against a far side holding `answers`.
    async fn filed(answers: Vec<(&'static str, Value)>, ctx: &InvocationContext) -> Vec<Value> {
        let stub = crate::handlers::listing_stub::serve(answers).await;
        RetroOpen::new(stub.base.clone(), owner())
            .invoke(&weekly_args(), ctx)
            .await
            .expect("the firing passes");
        stub.sent()
            .into_iter()
            .filter(|(w, _)| w == "POST /api/jobs")
            .map(|(_, b)| b)
            .collect()
    }

    /// THE WEEK IS THE FIRING'S DAY, NOT THE CONSUMER'S (backlog
    /// 2b03a2df). A clock-day firing carries `_day` and no instant; the
    /// handler read `today` off the clock service instead, so a catch-up
    /// or redelivered Monday firing processed the following week filed
    /// that week's retro — and wrote the wrong week onto the packet. The
    /// firing's own day decides the window and the stamp now, and a
    /// firing with no day is refused rather than dated by the dispatcher.
    #[tokio::test]
    async fn a_day_firing_files_the_retros_for_the_week_before_its_own() {
        use crate::handlers::listing_stub::{empty_listing, serve};
        let answers = || {
            vec![
                (
                    "/api/departments",
                    json!({ "data": [{"code": "eng", "display_name": "Engineering"}], "total": 1 }),
                ),
                (
                    "/api/departments/eng/readiness",
                    json!({ "protocols": { "has": true } }),
                ),
                ("/api/jobs", empty_listing()),
            ]
        };
        let posts = filed(answers(), &ctx()).await;
        assert_eq!(posts.len(), 2, "one department + the platform: {posts:?}");
        for p in &posts {
            assert_eq!(
                p["metadata"]["week"], "2026-W38",
                "the week before the firing's _day (2026-09-21): {p}"
            );
        }

        let dark = serve(answers()).await;
        let no_day = InvocationContext {
            event_payload: json!({}),
            ..ctx()
        };
        let err = RetroOpen::new(dark.base.clone(), owner())
            .invoke(&weekly_args(), &no_day)
            .await
            .expect_err("a firing with no day");
        assert!(err.is_permanent(), "{err}");
        assert_eq!(dark.writes(), Vec::<String>::new(), "nothing filed");
    }

    /// THE CHANGEOVER (backlog ea55c96c). The firing of 2026-12-28 named
    /// W53, the week it opened in. The next firing, 2027-01-04, names W53
    /// too, now whole: it must open beside those still-open packets, which
    /// the daily rule then supersedes, and a repeat of the same firing, on
    /// the day or later that week, must file no twin.
    #[tokio::test]
    async fn the_first_firing_to_name_the_ended_week_replaces_the_retros_that_named_it_early() {
        use crate::handlers::jobs_supersede_by_next::JobsSupersedeByNext;
        use crate::handlers::listing_stub::serve;
        const FINANCE: &str = "/api/jobs?kind=department-retro&subject_id=finance";
        const PLATFORM: &str = "/api/jobs?kind=protocol-retro&subject_id=infra/protocol-retro";
        let firing = InvocationContext {
            triggering_event_id: "clock-day:2027-01-04".into(),
            event_payload: json!({ "_day": "2027-01-04" }),
            ..ctx()
        };
        // A filed body as the jobs API lists it once admitted.
        let admitted = |mut packet: Value, n: u128, day: &str| {
            packet["id"] = json!(uuid::Uuid::from_u128(n));
            packet["opened_on"] = json!(day);
            packet["opened_at"] = json!(format!("{day}T00:08:00Z"));
            packet["steps"] = json!([
                { "spec_slug": "collect", "status": "ready", "kind": "task", "metadata": {} },
                { "spec_slug": "superseded", "status": "pending", "kind": "outcome",
                  "metadata": { "outcome_kind": "withdrawn" } },
            ]);
            packet
        };
        let page = |row: &Value| json!({ "data": [row], "total": 1 });
        let holding = |finance: &Value, platform: &Value| {
            let roster = json!({ "code": "finance", "display_name": "Finance" });
            let ready = json!({ "protocols": { "has": true } });
            vec![
                ("/api/departments", page(&roster)),
                ("/api/departments/finance/readiness", ready),
                (FINANCE, page(finance)),
                (PLATFORM, page(platform)),
            ]
        };
        let early = |kind: &str, subject: &str, n: u128| {
            let packet = json!({
                "kind": kind,
                "subject": { "subject_kind": "custom", "id": subject },
                "status": "open",
                "metadata": { "week": "2026-W53" },
            });
            admitted(packet, n, "2026-12-28")
        };
        let early_finance = early("department-retro", "finance", 1);
        let early_platform = early("protocol-retro", "infra/protocol-retro", 2);

        let posts = filed(holding(&early_finance, &early_platform), &firing).await;
        let named: Vec<_> = posts
            .iter()
            .map(|p| (p["title"].as_str(), p["metadata"]["week"].as_str()))
            .collect();
        assert_eq!(
            named,
            [
                (Some("Finance retro — week 2026-W53"), Some("2026-W53")),
                (Some("protocol-retro — week 2026-W53"), Some("2026-W53")),
            ],
            "both open, whatever the early ones are named"
        );

        let finance = admitted(posts[0].clone(), 3, "2027-01-04");
        let platform = admitted(posts[1].clone(), 4, "2027-01-04");
        for (kind, newest, early, next) in [
            ("department-retro", FINANCE, &early_finance, &finance),
            ("protocol-retro", PLATFORM, &early_platform, &platform),
        ] {
            let open = json!({ "data": [next, early], "total": 2 });
            let stub = serve(vec![(newest, page(next)), ("/api/jobs?status=open", open)]).await;
            let args = [("kind".to_string(), ExprValue::String(kind.into()))];
            JobsSupersedeByNext::new(&stub.base)
                .invoke(&args, &firing)
                .await
                .expect("the daily pass");
            let sent = stub.sent();
            assert_eq!(sent.len(), 1, "only the early one is marked: {sent:?}");
            let early_id = early["id"].as_str().expect("an id");
            assert_eq!(sent[0].0, format!("PATCH /api/jobs/{early_id}/metadata"));
            assert_eq!(sent[0].1["superseded_by"], next["id"]);
        }

        // The same firing again: redelivered on the day, or handled first
        // on the Wednesday and then redelivered.
        for day in ["2027-01-04", "2027-01-06"] {
            let finance = admitted(posts[0].clone(), 3, day);
            let platform = admitted(posts[1].clone(), 4, day);
            let twins = filed(holding(&finance, &platform), &firing).await;
            assert!(twins.is_empty(), "opened on {day}: {twins:?}");
        }
    }
}
