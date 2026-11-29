//! `jobs.supersede_by_next` — an open packet of a recurring kind is
//! superseded once a newer packet of that kind exists on its Subject
//! (design 47c74967 Q4, backlog 21679131).
//!
//! A cadence with no open-packet guard needs another way to end what it
//! opened: on 2026-11-28 the weekly retro rule had left 47 department
//! retros and 6 protocol retros open, one per Subject per week. The
//! kind's row declares the `superseded` terminal (both markers set, its
//! review not done); this handler supplies the two markers, and the
//! protocol does the closing. It completes, claims and moves no step.
//!
//! THE NEWER PACKET IS READ, NEVER INFERRED. The successor is the first
//! row of the newest-opened listing for the same kind, Subject and real
//! partition, whatever its status: a newer retro already recorded still
//! superseded the older one. A listing that does not answer with a packet
//! of that identity, while an open one is in hand, is a bad read and
//! refuses that Subject rather than deciding anything.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use boss_core::partition::Partition;
use boss_dispatcher::rules::expr::Value as ExprValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg_string};
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::common::{api_client, get_json, jobs_where, rows_or_refuse, write_json};
use super::jobs_complete_linked_step::step_by_slug;

/// The handler's registered name.
pub const HANDLER: &str = "jobs.supersede_by_next";

/// The two markers a `superseded` terminal waits on, and the terminal's
/// own slug. The words are publish-to-github's, so one supersession reads
/// the same on every kind.
pub const SUPERSEDED: &str = "superseded";
pub const SUPERSEDED_BY: &str = "superseded_by";
pub const TRANSLATION: &str = "supersession_translation";

/// Why a packet was left alone — each the record's own answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It is the newest packet on its Subject.
    Newest,
    /// A hold on the packet or on one of its steps.
    Held,
    /// Someone has a step in hand; judged again tomorrow.
    Active,
    /// Its review is completed, so it runs to its own terminal.
    Reviewed,
    /// The markers are already written.
    Marked,
    /// Its pinned version declares no `superseded` terminal.
    NoTerminal,
    Supersede,
}

/// A packet's id, as a UUID.
pub(super) fn row_id(row: &Value) -> Option<Uuid> {
    row.get("id")?.as_str()?.parse().ok()
}

/// A `hold` that says something, on a packet or on a step.
pub(super) fn explicit_hold(row: &Value) -> bool {
    match &row["metadata"]["hold"] {
        Value::Null | Value::Bool(false) => false,
        Value::String(reason) => !reason.trim().is_empty(),
        _ => true,
    }
}

/// Whether the packet carries the `superseded` terminal its row declares:
/// a withdrawn outcome step, so a packet pinned before the row had one is
/// never marked for a terminal it cannot reach.
pub(super) fn declares_superseded(job: &Value) -> bool {
    step_by_slug(job, SUPERSEDED).is_some_and(|step| {
        step["kind"] == "outcome" && step["metadata"]["outcome_kind"] == "withdrawn"
    })
}

/// Whether the packet already names what superseded it.
pub(super) fn already_superseded(job: &Value) -> bool {
    job["metadata"][SUPERSEDED_BY]
        .as_str()
        .is_some_and(|by| !by.trim().is_empty())
}

/// The packet's admission instant. `opened_on` is a day, and two packets
/// of one day are ordered only by the instant.
pub(super) fn opened_at(job: &Value) -> Option<DateTime<Utc>> {
    job["opened_at"].as_str()?.parse().ok()
}

/// A packet of `kind` on the custom Subject `subject`, in the real world.
fn is_packet_of(job: &Value, kind: &str, subject: &str) -> bool {
    job["kind"] == kind
        && job["subject"]["subject_kind"] == "custom"
        && job["subject"]["id"] == subject
        && is_real(job)
}

fn is_real(job: &Value) -> bool {
    (job["partition"].is_null() || job["partition"] == "real") && job["simulated"] != true
}

/// Judge one open packet against the newest of its identity. Pure.
pub fn judge(job: &Value, newest: &Value) -> Result<Verdict, String> {
    let (Some(mine), Some(theirs)) = (opened_at(job), opened_at(newest)) else {
        return Err(format!(
            "packet {} or its newest sibling {} has no readable admission instant",
            job["id"], newest["id"]
        ));
    };
    if theirs <= mine {
        return Ok(Verdict::Newest);
    }
    let steps = job["steps"]
        .as_array()
        .ok_or_else(|| format!("packet {} lists no steps", job["id"]))?;
    Ok(if explicit_hold(job) || steps.iter().any(explicit_hold) {
        Verdict::Held
    } else if step_by_slug(job, "review").is_some_and(|s| s["status"] == "completed") {
        Verdict::Reviewed
    } else if already_superseded(job) {
        Verdict::Marked
    } else if steps.iter().any(|s| s["status"] == "active") {
        Verdict::Active
    } else if !declares_superseded(job) {
        Verdict::NoTerminal
    } else {
        Verdict::Supersede
    })
}

/// The markers that open a packet's `superseded` terminal.
pub(super) fn markers(by: &str, translation: String) -> Value {
    json!({ SUPERSEDED_BY: by, TRANSLATION: translation })
}

pub struct JobsSupersedeByNext {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsSupersedeByNext {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// The newest real packet of `kind` on `subject`, whatever its status.
    async fn newest(&self, kind: &str, subject: &str, rule: &str) -> Result<Value, HandlerError> {
        let what = format!("the newest-{kind} read for {subject}");
        let listing = get_json(
            &self.client,
            &format!(
                "{}/api/jobs?kind={kind}&subject_id={subject}&partition=real&limit=1",
                self.base()
            ),
            rule,
        )
        .await?;
        let rows: Vec<Value> = rows_or_refuse(&listing, &what).map_err(HandlerError::Downstream)?;
        rows.into_iter()
            .next()
            .filter(|row| is_packet_of(row, kind, subject) && row_id(row).is_some())
            .ok_or_else(|| {
                HandlerError::Downstream(format!(
                    "{what} answered no such packet while an open one is listed"
                ))
            })
    }

    async fn supersede(
        &self,
        job: &Value,
        newest: &Value,
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let (Some(id), Some(by)) = (row_id(job), row_id(newest)) else {
            return Err(HandlerError::Downstream(format!(
                "packet {} or its newest sibling {} has no valid id",
                job["id"], newest["id"]
            )));
        };
        let translation = format!(
            "Superseded by {by}, the next {kind} on {subject} (opened {theirs}; this one \
             opened {mine}), marked by the dispatcher rule {rule} on firing {firing}. \
             Design 47c74967 Q4.",
            kind = text(&job["kind"]),
            subject = text(&job["subject"]["id"]),
            theirs = text(&newest["opened_at"]),
            mine = text(&job["opened_at"]),
            rule = ctx.rule_name,
            firing = ctx.triggering_event_id,
        );
        write_json(
            &self.client,
            Method::PATCH,
            &format!("{}/api/jobs/{id}/metadata", self.base()),
            &markers(&by.to_string(), translation),
            &ctx.rule_name,
        )
        .await
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("unknown")
}

#[async_trait]
impl Handler for JobsSupersedeByNext {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, ExprValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let kind = arg_string(args, "kind")?;
        if kind.trim().is_empty() {
            return Err(HandlerError::Permanent(format!(
                "{HANDLER}: `kind` is empty; an unfiltered read is never superseded"
            )));
        }
        // Retros are real work; a simulated day is not their firing.
        if !Partition::from_event_payload(&ctx.event_payload).is_real() {
            return Ok(());
        }
        let rule = ctx.rule_name.as_str();
        let filter = format!("kind={kind}&status=open&partition=real");
        let mut open: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for job in jobs_where(&self.client, self.base(), &filter, rule).await? {
            if let Some(subject) = job["subject"]["id"].as_str().map(str::to_string)
                && job["status"] == "open"
                && is_packet_of(&job, kind, &subject)
            {
                open.entry(subject).or_default().push(job);
            }
        }

        // One Subject's failed read or refused write never costs the
        // others theirs; every failure is the one error at the end.
        let mut errors: Vec<String> = Vec::new();
        let mut superseded = 0usize;
        let mut no_terminal: Vec<String> = Vec::new();
        for (subject, jobs) in &open {
            let newest = match self.newest(kind, subject, rule).await {
                Ok(newest) => newest,
                Err(e) => {
                    errors.push(format!("{subject}: {e}"));
                    continue;
                }
            };
            for job in jobs {
                match judge(job, &newest) {
                    Ok(Verdict::Supersede) => match self.supersede(job, &newest, ctx).await {
                        Ok(()) => superseded += 1,
                        Err(e) => errors.push(format!("{subject} {}: {e}", job["id"])),
                    },
                    Ok(Verdict::NoTerminal) => no_terminal.push(text(&job["id"]).to_string()),
                    Ok(verdict) => {
                        tracing::info!(rule, packet = %job["id"], ?verdict, "{HANDLER}: left alone");
                    }
                    Err(e) => errors.push(format!("{subject}: {e}")),
                }
            }
        }
        if !no_terminal.is_empty() {
            tracing::warn!(
                rule,
                kind,
                count = no_terminal.len(),
                packets = ?no_terminal,
                "{HANDLER}: these packets are superseded but their pinned version declares no \
                 `{SUPERSEDED}` terminal — `boss job convert <packet>` moves each onto one"
            );
        }
        tracing::info!(
            rule,
            kind,
            subjects = open.len(),
            superseded,
            failed = errors.len(),
            "{HANDLER} pass done"
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(HandlerError::Downstream(format!(
                "{HANDLER}: {} sub-operation(s) failed this pass: {}",
                errors.len(),
                errors.join(" | ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::listing_stub::serve;

    const OPEN: &str = "/api/jobs?kind=department-retro&status=open&partition=real&full=true";
    const FINANCE: &str = "/api/jobs?subject_id=finance&limit=1";

    fn ctx() -> InvocationContext {
        InvocationContext {
            rule_name: "an-earlier-retro-is-superseded-by-the-next-daily".into(),
            triggering_event_id: "clock-day:2026-12-01".into(),
            triggering_topic: "clock.day".into(),
            event_payload: json!({"_day": "2026-12-01"}),
            event_timestamp: None,
        }
    }

    fn args() -> Vec<(String, ExprValue)> {
        vec![("kind".into(), ExprValue::String("department-retro".into()))]
    }

    fn retro(n: u128, department: &str, opened_at: &str) -> Value {
        json!({
            "id": Uuid::from_u128(n),
            "kind": "department-retro",
            "status": "open",
            "opened_at": opened_at,
            "partition": "real",
            "subject": {"subject_kind": "custom", "id": department},
            "metadata": {"department": department},
            "steps": [
                {"spec_slug": "collect", "status": "ready", "kind": "task", "metadata": {}},
                {"spec_slug": "review", "status": "pending", "kind": "sign-off", "metadata": {}},
                {"spec_slug": "superseded", "status": "pending", "kind": "outcome",
                 "metadata": {"outcome_kind": "withdrawn"}},
            ],
        })
    }

    fn listing(rows: Vec<Value>) -> Value {
        json!({"total": rows.len(), "data": rows})
    }

    #[tokio::test]
    async fn every_earlier_open_retro_is_marked_with_the_newest_and_the_newest_is_kept() {
        let w46 = retro(1, "finance", "2026-11-09T00:02:00Z");
        let w47 = retro(2, "finance", "2026-11-16T00:02:00Z");
        let w48 = retro(3, "finance", "2026-11-23T00:02:00Z");
        let stub = serve(vec![
            (FINANCE, listing(vec![w48.clone()])),
            (OPEN, listing(vec![w48, w47, w46])),
        ])
        .await;
        JobsSupersedeByNext::new(&stub.base)
            .invoke(&args(), &ctx())
            .await
            .unwrap();
        let sent = stub.sent();
        let paths: Vec<&str> = sent.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [2u128, 1].map(|n| format!("PATCH /api/jobs/{}/metadata", Uuid::from_u128(n)))
        );
        for (_, body) in &sent {
            assert_eq!(
                body[SUPERSEDED_BY],
                json!(Uuid::from_u128(3).to_string()),
                "the newest, by id"
            );
            let why = body[TRANSLATION].as_str().unwrap();
            assert!(why.contains("2026-11-23T00:02:00Z"), "{why}");
            assert!(why.contains("clock-day:2026-12-01"), "{why}");
            assert_eq!(
                body.as_object().unwrap().len(),
                2,
                "nothing else is written"
            );
        }
    }

    /// A newer retro that has already closed still superseded the older
    /// one: the successor is the newest packet, not the newest OPEN one.
    #[tokio::test]
    async fn a_newer_retro_already_recorded_still_supersedes() {
        let mut recorded = retro(2, "finance", "2026-11-23T00:02:00Z");
        recorded["status"] = json!("closed");
        let stub = serve(vec![
            (FINANCE, listing(vec![recorded])),
            (
                OPEN,
                listing(vec![retro(1, "finance", "2026-11-16T00:02:00Z")]),
            ),
        ])
        .await;
        JobsSupersedeByNext::new(&stub.base)
            .invoke(&args(), &ctx())
            .await
            .unwrap();
        assert_eq!(stub.sent().len(), 1);
    }

    #[test]
    fn a_packet_the_record_protects_is_left_alone() {
        let newest = retro(9, "finance", "2026-11-23T00:02:00Z");
        let older = || retro(1, "finance", "2026-11-16T00:02:00Z");
        assert_eq!(judge(&older(), &newest), Ok(Verdict::Supersede), "control");
        assert_eq!(judge(&newest, &newest), Ok(Verdict::Newest));
        assert_eq!(
            judge(&newest, &older()),
            Ok(Verdict::Newest),
            "an older row never supersedes a newer one"
        );

        let mut held = older();
        held["steps"][0]["metadata"]["hold"] = json!("waiting on the owner");
        assert_eq!(judge(&held, &newest), Ok(Verdict::Held));
        let mut job_held = older();
        job_held["metadata"]["hold"] = json!(true);
        assert_eq!(judge(&job_held, &newest), Ok(Verdict::Held));
        let mut active = older();
        active["steps"][0]["status"] = json!("active");
        assert_eq!(judge(&active, &newest), Ok(Verdict::Active));
        let mut reviewed = older();
        reviewed["steps"][1]["status"] = json!("completed");
        assert_eq!(judge(&reviewed, &newest), Ok(Verdict::Reviewed));
        let mut marked = older();
        marked["metadata"][SUPERSEDED_BY] = json!("the-first-successor");
        assert_eq!(judge(&marked, &newest), Ok(Verdict::Marked));
        let mut pinned = older();
        pinned["steps"].as_array_mut().unwrap().pop();
        assert_eq!(judge(&pinned, &newest), Ok(Verdict::NoTerminal));
        let mut undated = older();
        undated["opened_at"] = json!(null);
        assert!(judge(&undated, &newest).is_err());
    }

    /// No answer is not a fact: an empty newest read while an open packet
    /// is in hand, a row of another identity, and a listing with no rows
    /// array each refuse and write nothing.
    #[tokio::test]
    async fn a_newest_read_that_cannot_be_right_supersedes_nothing() {
        let mut simulated = retro(8, "finance", "2026-11-23T00:02:00Z");
        simulated["partition"] = json!("simulated");
        for answer in [
            listing(vec![]),
            listing(vec![retro(8, "sales", "2026-11-23T00:02:00Z")]),
            listing(vec![simulated]),
            json!({"total": 1}),
        ] {
            let stub = serve(vec![
                (FINANCE, answer),
                (
                    OPEN,
                    listing(vec![retro(1, "finance", "2026-11-16T00:02:00Z")]),
                ),
            ])
            .await;
            assert!(
                JobsSupersedeByNext::new(&stub.base)
                    .invoke(&args(), &ctx())
                    .await
                    .is_err()
            );
            assert!(stub.writes().is_empty());
        }
    }

    /// One Subject's bad read costs the others nothing, and is still loud.
    #[tokio::test]
    async fn one_subjects_failure_does_not_stop_the_rest() {
        let stub = serve(vec![
            (FINANCE, listing(vec![])),
            (
                "/api/jobs?subject_id=sales&limit=1",
                listing(vec![retro(4, "sales", "2026-11-23T00:02:00Z")]),
            ),
            (
                OPEN,
                listing(vec![
                    retro(1, "finance", "2026-11-16T00:02:00Z"),
                    retro(2, "sales", "2026-11-16T00:02:00Z"),
                ]),
            ),
        ])
        .await;
        let err = JobsSupersedeByNext::new(&stub.base)
            .invoke(&args(), &ctx())
            .await
            .expect_err("finance's read failed");
        assert!(err.to_string().contains("finance"), "{err}");
        assert_eq!(
            stub.writes(),
            vec![format!("PATCH /api/jobs/{}/metadata", Uuid::from_u128(2))]
        );
    }

    #[tokio::test]
    async fn a_simulated_day_and_an_empty_kind_touch_nothing() {
        let stub = serve(vec![]).await;
        let handler = JobsSupersedeByNext::new(&stub.base);
        let mut simulated = ctx();
        simulated.event_payload["_partition"] = json!("simulated");
        handler.invoke(&args(), &simulated).await.unwrap();
        let empty = vec![("kind".into(), ExprValue::String(" ".into()))];
        assert!(
            handler
                .invoke(&empty, &ctx())
                .await
                .unwrap_err()
                .is_permanent()
        );
        assert!(stub.writes().is_empty());
    }
}
