//! `messages.notify` — turn a step lifecycle event into an inbox
//! message ADDRESSED TO SOMEONE.
//!
//! This is the **push** side of the human-powered-state-machine
//! dispatcher. The **pull** side (the `/api/jobs/assignments` My Day
//! query) is what actually drives work; this handler adds awareness.
//!
//! Two events reach a person, and nothing else does:
//!
//! - a step becoming READY **with an assignee** — somebody put it in
//!   front of you, so it sends a `direct`;
//! - a step marked `notify_on_done` COMPLETING — the wait-is-over
//!   announcement, which still resolves a role to its on-call member
//!   and sends a `signal`.
//!
//! A ready step with only an `authority_role` sends NOTHING (David,
//! 2026-08-14: "we aren't ready for human on-call yet"). It is still
//! routed — it sits in the role's pull queue — but nobody is paged for
//! a duty that does not exist. A READY step with neither an assignee
//! nor a role was always a no-op.
//!
//! A MARKED done step that reaches no one is NOT a no-op: somebody asked
//! to be told, so it dead-letters onto its packet (see
//! `reached_no_one`, backlog eba750db).

use super::common::{
    StepEvent, dispatcher_actor_header, dispatcher_reader_header, get_json, rows_or_refuse,
    sim_origin_value,
};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// The id prefix of the notice a step's READY or ASSIGNED event sends —
/// `notify:{step}:{recipient}` — when the rule passes no `id_prefix`.
/// One constant because `messages.expire_notices` retires exactly these
/// when the step ends (backlog 0b2bac00): the sender and the retirer
/// read the same definition, so the two cannot drift apart.
pub const DEFAULT_ID_PREFIX: &str = "notify";

#[derive(Debug, Deserialize)]
struct EmployeeLite {
    id: String,
}

pub struct MessagesNotify {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    people_base: String,
    messages_base: String,
}

impl MessagesNotify {
    pub fn new(
        jobs_base: impl Into<String>,
        people_base: impl Into<String>,
        messages_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client: crate::handlers::common::api_client(),
            jobs_base: jobs_base.into(),
            people_base: people_base.into(),
            messages_base: messages_base.into(),
        })
    }

    /// Construct with a custom reqwest client (tests point it at a
    /// mock server; production passes a fresh client).
    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
        people_base: impl Into<String>,
        messages_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
            people_base: people_base.into(),
            messages_base: messages_base.into(),
        })
    }

    /// Registry-declared assignment awareness excludes actors that read
    /// queues (efd5a07d). No guessed agent prefix: aliases are registry data.
    async fn machine_recipient(
        &self,
        recipient: &str,
        rule_name: &str,
    ) -> Result<bool, HandlerError> {
        // An automaton by the one mapping (backlog 8e8d0b1a): the
        // automation: ids, the legacy bare rule: id and the platform. A
        // robot is never guessed here; the registry below decides it.
        if recipient
            .parse::<boss_core::actor::ActorId>()
            .is_ok_and(|a| a.executor_kind() == boss_core::actor::ExecutorKind::Automaton)
        {
            return Ok(true);
        }
        let url = format!("{}/api/agents", self.jobs_base.trim_end_matches('/'));
        let listing = get_json(&self.client, &url, rule_name).await?;
        let agents: Vec<boss_jobs::agents::AgentRow> =
            rows_or_refuse(&listing, "GET /api/agents").map_err(HandlerError::Downstream)?;
        // This reader returns the whole roster, without pagination. An
        // incomplete/dark read cannot classify someone as a human.
        if agents.is_empty()
            || listing.get("total").and_then(serde_json::Value::as_u64) != Some(agents.len() as u64)
            || listing.get("error").is_some_and(|e| !e.is_null())
        {
            return Err(HandlerError::Downstream(
                "GET /api/agents did not answer a complete nonempty roster".into(),
            ));
        }
        let mut ids = std::collections::BTreeSet::new();
        for agent in &agents {
            if agent.id.trim().is_empty()
                || !ids.insert(agent.id.as_str())
                || agent.aliases.iter().any(|alias| alias.trim().is_empty())
            {
                return Err(HandlerError::Downstream(
                    "GET /api/agents answered empty or duplicate identities".into(),
                ));
            }
        }
        Ok(agents.iter().any(|agent| {
            agent.id == recipient || agent.aliases.iter().any(|alias| alias == recipient)
        }))
    }
}

#[async_trait]
impl Handler for MessagesNotify {
    fn name(&self) -> &'static str {
        "messages.notify"
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let ev = StepEvent::from_payload(&ctx.event_payload)?;

        let flags: Vec<_> = args
            .iter()
            .filter(|(key, _)| key == "skip_machine_recipients")
            .map(|(_, value)| value)
            .collect();
        let skip_machine_recipients = match flags.as_slice() {
            [] => false,
            [Value::Bool(value)] => *value,
            _ => {
                return Err(HandlerError::Permanent(
                    "skip_machine_recipients must be one boolean rule argument".into(),
                ));
            }
        };

        // `id_prefix` (optional rule arg, default "notify"): a step
        // may legitimately notify twice in its life — at READY (this
        // handler's original job) and at DONE (the wait-over signal;
        // rule `notify-on-step-done-marked`). The dedup id must not
        // collapse the two, so the done-rule passes its own prefix.
        let id_prefix = args
            .iter()
            .find(|(k, _)| k == "id_prefix")
            .and_then(|(_, v)| match v {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            })
            .unwrap_or(DEFAULT_ID_PREFIX);

        // An ASSIGNEE wins over a role, and a step with neither is the
        // only no-op.
        //
        // This used to key on `authority_role` alone, reasoning that a
        // step without one was "generic — an operator picks it off a
        // queue". That is true of outcome steps and false of the
        // `task` StepType, which is documented as "Simple assigned
        // task for HR, IT, admin" with `required_roles = []`:
        // assignment IS its routing mechanism. So filing a task FOR
        // someone told them nothing, and the manual notification the
        // Job model exists to remove had to be sent by hand.
        //
        // The assignee takes precedence because it is the more
        // specific claim: a role says someone like you should do this,
        // an assignee says you specifically.
        //
        // Measured before changing it: of 39,347 steps, 2,550 carry an
        // assignee and no role, and 2,525 of those are on simulated
        // Jobs — about 14 extra messages per sim-day, in a system
        // already sending thousands. Proportionate, not a storm.
        let recipient_id: Option<String> = ev.assignee_id.map(str::to_string);
        let role = ev
            .metadata
            .get("authority_role")
            .and_then(|v| v.as_str())
            .filter(|r| !r.is_empty());
        let is_done = ctx.triggering_topic.starts_with("step.done.");
        // THE JOB'S OWNER, for a done announcement only — the person
        // waiting on the packet. The role arm below was this signal's
        // ONLY recipient until pr-train v2 (backlog af796788, live
        // 2026-09-18T12:53Z) moved every conductor step from
        // `authority_role = "platform-admin"` to the conductor as its
        // `audience`: right about who EXECUTES the step, and it left a
        // done signal with no role and no assignee, so it fell into the
        // no-op below without an error, a dead letter, or a failed
        // firing. The last `done:` send was the 12:40Z train that day
        // (backlog 58f0b536). Tried after the role, so a step that
        // still names one is answered exactly as before; never for a
        // READY topic, whose "no on-call broadcast" rule stands.
        let owner = if is_done { ev.job_owner_id } else { None };
        if recipient_id.is_none() && role.is_none() && owner.is_none() {
            // A READY or ASSIGNED step naming no one is the pull queue's,
            // and nobody asked for a push: a real no-op. A DONE topic is
            // not — it reaches this handler only through
            // `notify-on-step-done-marked`, because the step was MARKED
            // to tell someone. Returning `Ok(())` there hid 619 marked
            // completions on 216 trains for a week (backlog eba750db).
            if is_done {
                return Err(reached_no_one(
                    ctx,
                    &ev,
                    "it carries no assignee, no authority_role and no job owner",
                ));
            }
            return Ok(());
        }

        // NO ON-CALL BROADCAST FOR A READY STEP. David, 2026-08-14,
        // answering approval 934cb22c: "No. We aren't ready for human
        // on-call yet."
        //
        // The fallback resolved a step's `authority_role` to the
        // deterministic on-call member and messaged them, which is
        // where the volume came from: `automation:dispatcher` sent 910
        // messages to one person in two days, and the residue is
        // pipeline steps an AGENT works — every step an agent completes
        // makes the next one ready and pings the human holding the
        // role. Nobody is on call, so the message is addressed to a
        // duty that does not exist yet.
        //
        // Nothing is lost that drives work: the PULL side is the real
        // routing (the `/api/jobs/assignments` role queue — "Up for
        // grabs" on My Day), and a role-only step still sits there.
        // The push was awareness, and awareness aimed at a vacancy is
        // noise.
        //
        // A step.done topic is EXEMPT, and that exemption is why this
        // is a condition rather than a deleted branch.
        // `notify-on-step-done-marked` is opt-in per step
        // (`notify_on_done: true`, which the pr-train Workflow sets on
        // ci / merged / deployed) and it is how an operator learns a
        // wait is over — David asked for it on 2026-08-09. Low volume
        // by construction, and addressed to a real question.
        //
        // Keyed on the TRIGGERING TOPIC, not on the `id_prefix` rule
        // argument. The first cut used the prefix, and the suite caught
        // it: `a_done_topic_announces_done_not_ready` invokes a
        // `step.done.*` topic with no args, so a done announcement
        // would have been suppressed because a DEDUP-ID argument
        // happened to be absent. The topic is what the event IS; the
        // prefix is bookkeeping about message ids, and hanging
        // behaviour off it would be a coincidence rather than a rule.
        if recipient_id.is_none() && !is_done {
            return Ok(());
        }

        // With an assignee, there is nothing to resolve — that IS the
        // recipient. Only the role path needs a lookup.
        //
        // The two paths also differ in KIND, and that is the whole
        // point of the taxonomy (David, 2026-08-14: "let's make
        // assignment-to-a-person a direct"). An ASSIGNEE means somebody
        // put this step in front of you specifically, which is what
        // `direct` means and what the inbox's default "needs you"
        // filter shows. The role fallback means the machine could not
        // find a person and picked the on-call member of a role, which
        // is a `signal` — true, useful, and not addressed to anyone.
        //
        // Measured why it matters: the admin's inbox held 1,980 unread
        // signals against 3 unread directs, so anything arriving as a
        // signal is invisible by default. The first `approval` packets
        // were assigned to a person and still landed as signals, which
        // meant a question asked of him did not appear where he looks.
        let (recipient, waiting_on, kind) = match (&recipient_id, role) {
            (Some(id), _) => (id.clone(), format!("assigned to {id}"), "direct"),
            (None, Some(r)) => {
                // Resolve the role to its active members; notify the
                // deterministic on-call member (lowest id), mirroring
                // the assignment pick so the recipient is stable.
                let people_url = format!(
                    "{}/api/people?role={}&status=active",
                    self.people_base.trim_end_matches('/'),
                    r,
                );
                let resp = self
                    .client
                    .get(&people_url)
                    .header("x-boss-user", dispatcher_reader_header())
                    .header("x-sim-origin", sim_origin_value())
                    .send()
                    .await
                    .map_err(|e| HandlerError::Downstream(format!("GET {people_url}: {e}")))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(HandlerError::Downstream(format!(
                        "GET {people_url} returned {status}: {body}"
                    )));
                }
                let mut emps: Vec<EmployeeLite> = resp.json().await.map_err(|e| {
                    HandlerError::Downstream(format!("people response not JSON: {e}"))
                })?;
                emps.sort_by(|a, b| a.id.cmp(&b.id));
                // No active member in the role. Only a DONE topic gets
                // this far (every other role-only step returned above),
                // so this is a marked wait-is-over signal with nobody to
                // receive it: a vacant role on a protocol step, which is
                // the thing to fix, and the dead-letter names it.
                let Some(first) = emps.first() else {
                    return Err(reached_no_one(
                        ctx,
                        &ev,
                        &format!("no active member holds its authority_role {r}"),
                    ));
                };
                (
                    first.id.clone(),
                    format!("waiting on the {r} team"),
                    "signal",
                )
            }
            // A `signal`, like the role arm it stands in for: the
            // wait-is-over notice is true until the job closes, and
            // `expire-signals-on-job-closed` retires signals only —
            // a `direct` here would outlive every train in the inbox.
            (None, None) => match owner {
                Some(o) => (o.to_string(), format!("owned by {o}"), "signal"),
                // Unreachable today — the first guard returns before a
                // step with no one gets here — and an error rather than
                // `Ok(())` so a later edit to that guard cannot reopen
                // the silence this arm used to be.
                None => {
                    return Err(reached_no_one(
                        ctx,
                        &ev,
                        "it carries no assignee, no authority_role and no job owner",
                    ));
                }
            },
        };

        if skip_machine_recipients && self.machine_recipient(&recipient, &ctx.rule_name).await? {
            return Ok(());
        }

        // Name the Subject, not just the step kind. Seven feedback
        // Jobs produce seven identical "Ready: task step needs the
        // platform-admin team" lines, and an inbox where every row
        // reads the same is a list you scroll past.
        //
        // The VERB follows the life moment on the triggering topic:
        // this handler serves both step.ready.* (its original job)
        // and step.done.* (the wait-over signal, rule
        // `notify-on-step-done-marked`). The first live done
        // notification read "Ready: …" (backlog `2f2565fb`) — a
        // wait-over signal announcing itself as new work.
        let done = ctx.triggering_topic.starts_with("step.done.");
        let subject = if done {
            format!("Done: {} — {}", ev.kind, ev.subject_id)
        } else {
            format!("Ready: {} — {}", ev.kind, ev.subject_id)
        };
        let body = if done {
            format!(
                "The '{}' step on {} {} completed — the wait it gated is \
                 over. Opening this message goes straight to the step.",
                ev.kind, ev.subject_kind, ev.subject_id
            )
        } else {
            format!(
                "A '{}' step is ready on {} {}, {}. \
                 Opening this message goes straight to the step.",
                ev.kind, ev.subject_kind, ev.subject_id, waiting_on
            )
        };
        let msg = json!({
            // Deterministic id `notify:{step_id}:{recipient}`. A
            // redelivered `step.ready.<kind>` event (JetStream
            // at-least-once) re-runs this handler; the stable id collapses
            // on the messages `ON CONFLICT (id) DO NOTHING` insert instead
            // of stacking a duplicate inbox row. Per-recipient so a future
            // role-fan-out keys cleanly; one row per (step, recipient).
            "id": format!("{id_prefix}:{}:{}", ev.step_id, recipient),
            "sender_id": "automation:dispatcher",
            "recipient_id": recipient,
            "subject": subject,
            "body": body,
            "kind": kind,
            // Link to the STEP, not the Job. The notification exists
            // because one specific step became ready; landing on the
            // Job leaves the reader to find it again among the others,
            // which is work the message already did. `/jobs/{job}/
            // steps/{step}` is the full-page step surface, so the link
            // opens the thing the message is about.
            //
            // `entity_type` follows the entity: nothing keys on it
            // (the inbox renders `entity_path` directly and shows the
            // type only as a label), and calling a step a job would be
            // a small lie that costs nothing to avoid.
            "entity_ref": {
                "entity_type": "step",
                "entity_id": ev.step_id,
                "entity_path": format!("/jobs/{}/steps/{}", ev.job_id, ev.step_id),
            },
        });
        let msg_url = format!(
            "{}/api/messages/send",
            self.messages_base.trim_end_matches('/')
        );
        let mresp = self
            .client
            .post(&msg_url)
            .header("x-boss-user", dispatcher_actor_header(&ctx.rule_name))
            .header("x-sim-origin", sim_origin_value())
            .json(&msg)
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("POST {msg_url}: {e}")))?;
        if !mresp.status().is_success() {
            let status = mresp.status();
            let body = mresp.text().await.unwrap_or_default();
            return Err(HandlerError::Downstream(format!(
                "POST {msg_url} returned {status}: {body}"
            )));
        }
        Ok(())
    }
}

/// The error a MARKED step's done signal returns when it can reach no
/// one (backlog eba750db).
///
/// WHERE IT LANDS — the dispatcher's own dead-letter channel, not a new
/// one. `Permanent` makes the runner settle the event on its FIRST
/// delivery and land `dead_letter` on the packet this step belongs to
/// (`boss_dispatcher::rules::dead_letter`): the rule, this handler, the
/// topic, the event id and the text below. That is read in three
/// places — on the packet itself, where the one waiting on it looks;
/// on `/it/registry/rules`, whose per-rule dead-letter count is how a
/// firing rule tells stalled from idle; and in `audit_log`, as the
/// metadata PATCH's `jobs.job.updated`. Permanent, because the same
/// payload names no one on every redelivery.
///
/// NOT A NEW ALARM. A recorded dead-letter is a finding on its packet
/// and its rule, and the alarm already standing on this channel fires
/// when a dead-letter could NOT be recorded (the estate chain's
/// `dead_letters_unrecorded`) — which is the silent case. A page per
/// occurrence would be three per train while a role or owner is
/// missing: noise about one cause, which the rules list already counts.
fn reached_no_one(ctx: &InvocationContext, ev: &StepEvent<'_>, why: &str) -> HandlerError {
    HandlerError::Permanent(format!(
        "{rule} reached no one: step {step} on job {job} completed marked notify_on_done, \
         and {why}, so no done signal was sent",
        rule = ctx.rule_name,
        step = ev.step_id,
        job = ev.job_id,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_roster() -> serde_json::Value {
        json!({"data": [{
            "id": "agent-unexpected-cpu", "display_name": "Registered queue executor",
            "default_model": "test-model", "aliases": ["cpu-login@example.invalid"]
        }], "total": 1})
    }

    async fn recipient_fixture(
        roster: serde_json::Value,
        status: axum::http::StatusCode,
    ) -> (
        String,
        Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use axum::{
            Json, Router,
            routing::{get, post},
        };
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writes = sent.clone();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let read_count = reads.clone();
        let app = Router::new()
            .route(
                "/api/agents",
                get(move || {
                    let roster = roster.clone();
                    let read_count = read_count.clone();
                    async move {
                        read_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (status, Json(roster))
                    }
                }),
            )
            .route(
                "/api/messages/send",
                post(move |Json(body): Json<serde_json::Value>| {
                    let writes = writes.clone();
                    async move {
                        writes.lock().unwrap().push(body);
                        Json(json!({"ok": true}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), sent, reads)
    }

    async fn assert_queue_recipient_skipped(recipient: &str, expected_reads: usize) {
        let (base, sent, reads) =
            recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        let mut payload = assigned_ready_payload();
        payload["assignee_id"] = json!(recipient);
        h.invoke(
            &[("skip_machine_recipients".into(), Value::Bool(true))],
            &ctx(payload),
        )
        .await
        .unwrap();
        assert!(
            sent.lock().unwrap().is_empty(),
            "queue recipient {recipient} received a message"
        );
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            expected_reads
        );
    }

    #[tokio::test]
    async fn declared_filter_skips_registered_id_without_prefix_guess() {
        assert_queue_recipient_skipped("agent-unexpected-cpu", 1).await;
    }

    #[tokio::test]
    async fn declared_filter_skips_registry_alias() {
        assert_queue_recipient_skipped("cpu-login@example.invalid", 1).await;
    }

    #[tokio::test]
    async fn declared_filter_skips_automation_without_registry_read() {
        assert_queue_recipient_skipped("automation:fixture-worker", 0).await;
    }

    #[tokio::test]
    async fn declared_filter_keeps_human_recipient_and_stable_message_id() {
        let (base, sent, reads) =
            recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        for _ in 0..2 {
            h.invoke(
                &[("skip_machine_recipients".into(), Value::Bool(true))],
                &ctx(assigned_ready_payload()),
            )
            .await
            .unwrap();
        }
        let posted = sent.lock().unwrap();
        assert_eq!(posted.len(), 2);
        assert_eq!(posted[0]["recipient_id"], "emp-aa-001");
        assert_eq!(
            posted[0]["id"],
            "notify:22222222-2222-2222-2222-222222222222:emp-aa-001"
        );
        assert_eq!(posted[0]["id"], posted[1]["id"]);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn declared_filter_refuses_dark_or_malformed_registry_before_sending() {
        for (roster, status) in [
            (agent_roster(), axum::http::StatusCode::SERVICE_UNAVAILABLE),
            (json!([]), axum::http::StatusCode::OK),
            (
                json!({"data": agent_roster()["data"], "total": 2}),
                axum::http::StatusCode::OK,
            ),
            (json!({"data": [], "total": 0}), axum::http::StatusCode::OK),
            (
                json!({"data": agent_roster()["data"]}),
                axum::http::StatusCode::OK,
            ),
            (
                json!({"data": agent_roster()["data"], "total": 1.5}),
                axum::http::StatusCode::OK,
            ),
            (
                json!({"data": agent_roster()["data"], "total": 1, "error": "unavailable"}),
                axum::http::StatusCode::OK,
            ),
            (
                json!({"data": [agent_roster()["data"][0], agent_roster()["data"][0]], "total": 2}),
                axum::http::StatusCode::OK,
            ),
            (
                json!({"data": [{"id": "agent-fixture", "display_name": "CPU", "default_model": "test", "aliases": false}], "total": 1}),
                axum::http::StatusCode::OK,
            ),
            (
                json!({"data": [{"id": "agent-fixture", "display_name": "CPU", "default_model": "test", "aliases": [""]}], "total": 1}),
                axum::http::StatusCode::OK,
            ),
        ] {
            let (base, sent, _) = recipient_fixture(roster, status).await;
            let h = MessagesNotify::with_client(
                crate::handlers::common::api_client(),
                base.clone(),
                base.clone(),
                base,
            );
            let result = h
                .invoke(
                    &[("skip_machine_recipients".into(), Value::Bool(true))],
                    &ctx(assigned_ready_payload()),
                )
                .await;
            assert!(
                result.is_err(),
                "a dark/malformed registry must refuse before sends"
            );
            assert!(sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn declared_filter_refuses_invalid_argument_before_sending() {
        let (base, sent, _) = recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        assert!(
            h.invoke(
                &[(
                    "skip_machine_recipients".into(),
                    Value::String("true".into())
                )],
                &ctx(assigned_ready_payload())
            )
            .await
            .is_err()
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn undeclared_done_notice_preserves_human_delivery_without_registry_read() {
        let (base, sent, reads) =
            recipient_fixture(json!([]), axum::http::StatusCode::SERVICE_UNAVAILABLE).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        h.invoke(&[], &ctx_on("step.done.task", assigned_ready_payload()))
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn declared_filter_does_not_guess_agents_from_an_unregistered_prefix() {
        let (base, sent, _) = recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        let mut payload = assigned_ready_payload();
        payload["assignee_id"] = json!("agent-unregistered");
        h.invoke(
            &[("skip_machine_recipients".into(), Value::Bool(true))],
            &ctx(payload),
        )
        .await
        .unwrap();
        assert_eq!(
            sent.lock().unwrap()[0]["recipient_id"],
            "agent-unregistered"
        );
    }

    #[tokio::test]
    async fn declared_filter_refuses_duplicate_argument_before_sending() {
        let (base, sent, _) = recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        let args = [
            ("skip_machine_recipients".into(), Value::Bool(false)),
            ("skip_machine_recipients".into(), Value::Bool(true)),
        ];
        assert!(
            h.invoke(&args, &ctx(assigned_ready_payload()))
                .await
                .is_err()
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    /// The rule files are the policy: exercise their evaluated args
    /// through the handler, rather than reproducing them in a fixture.
    #[tokio::test]
    async fn shipped_ready_and_assigned_rules_skip_queue_actors_and_keep_humans() {
        use boss_dispatcher::rules::expr::NoHelpers;
        use boss_dispatcher::rules::registry::{Registry, match_event};
        for (rule_name, topic) in [
            ("notify-assignee-on-step-ready", "step.ready.task"),
            ("notify-assignee-on-step-assigned", "step.assigned.task"),
        ] {
            let source = std::fs::read_to_string(
                boss_testing::dispatcher_rules_dir().join(format!("{rule_name}.toml")),
            )
            .unwrap();
            let raw: toml::Value = toml::from_str(&source).unwrap();
            // `skip_machine_recipients` went live at v2: an edit at the
            // version the row already holds is not live, so the pin is
            // "at least the version that carried it", not an exact one —
            // v3 named the rule's station (design 3d91184f) and broke an
            // exact `Some(2)` with no change to what this test exercises.
            let version = raw["rule"][0]["version"].as_integer();
            assert!(
                version.is_some_and(|v| v >= 2),
                "{rule_name} must carry skip_machine_recipients at a live version (>= 2), got {version:?}"
            );
            let registry = Registry::from_toml(&source).unwrap();
            let (base, sent, _) =
                recipient_fixture(agent_roster(), axum::http::StatusCode::OK).await;
            let h = MessagesNotify::with_client(
                crate::handlers::common::api_client(),
                base.clone(),
                base.clone(),
                base,
            );
            for recipient in [
                "agent-unexpected-cpu",
                "cpu-login@example.invalid",
                "automation:fixture-worker",
                "emp-aa-001",
            ] {
                let mut payload = assigned_ready_payload();
                payload["assignee_id"] = json!(recipient);
                let outcome = match_event(&registry, topic, &payload, &NoHelpers);
                assert_eq!(outcome.matched.len(), 1, "{rule_name}: {recipient}");
                let invocation = &outcome.matched[0].invocations[0];
                let mut context = ctx_on(topic, payload);
                context.rule_name = rule_name.into();
                h.invoke(&invocation.args, &context).await.unwrap();
            }
            let posted = sent.lock().unwrap();
            assert_eq!(posted.len(), 1, "only the human receives {rule_name}");
            assert_eq!(posted[0]["recipient_id"], "emp-aa-001");
            assert_eq!(
                posted[0]["id"],
                "notify:22222222-2222-2222-2222-222222222222:emp-aa-001"
            );
        }
    }

    #[tokio::test]
    async fn explicit_false_keeps_delivery_without_registry_dependency() {
        let (base, sent, reads) =
            recipient_fixture(json!({}), axum::http::StatusCode::SERVICE_UNAVAILABLE).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            base.clone(),
            base.clone(),
            base,
        );
        h.invoke(
            &[("skip_machine_recipients".into(), Value::Bool(false))],
            &ctx(assigned_ready_payload()),
        )
        .await
        .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        ctx_on("step.ready.bill-approval", payload)
    }

    fn ctx_on(topic: &str, payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "notify-assignee-on-step-ready".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: topic.into(),
            event_payload: payload,
        }
    }

    /// The FIRST live done-notification (backlog `2f2565fb`, fired
    /// 2026-08-09 by the `notify-on-step-done-marked` rule) read
    /// "Ready: task — train/20260809-1931": the wait-over signal
    /// announced itself as new work, because the subject hardcoded
    /// the READY wording. The verb follows the triggering topic's
    /// life moment.
    #[tokio::test]
    async fn a_done_topic_announces_done_not_ready() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        h.invoke(&[], &ctx_on("step.done.task", ready_payload()))
            .await
            .expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        let subject = sent["subject"].as_str().unwrap_or_default();
        let body = sent["body"].as_str().unwrap_or_default();
        assert!(
            subject.starts_with("Done:"),
            "a done topic must announce Done, got: {subject}"
        );
        assert!(
            body.contains("completed"),
            "the body must say the step completed, got: {body}"
        );
        assert!(
            !body.contains("is ready"),
            "a done body must not claim readiness, got: {body}"
        );
    }

    /// Stand-ins for `boss-people` and `boss-messages`. The messages
    /// side captures the posted body so the test can assert what an
    /// operator would actually receive — nothing pinned that before,
    /// which is why the link could point anywhere without a failure.
    async fn mock_services() -> (
        String,
        String,
        std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    ) {
        // Deliberately out of id order: the handler picks the
        // deterministic on-call member (lowest id).
        mock_services_with(serde_json::json!([{ "id": "emp-zz" }, { "id": "emp-aa" }])).await
    }

    /// The same stand-ins, with the role's active members given — `[]`
    /// is a role nobody holds.
    async fn mock_services_with(
        members: serde_json::Value,
    ) -> (
        String,
        String,
        std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    ) {
        use axum::{
            Json, Router,
            routing::{get, post},
        };

        let people = Router::new().route(
            "/api/people",
            get(move || {
                let members = members.clone();
                async move { Json(members) }
            }),
        );
        let people_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let people_addr = people_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(people_listener, people).await.unwrap() });

        let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
        let cap = captured.clone();
        let messages = Router::new().route(
            "/api/messages/send",
            post(move |Json(body): Json<serde_json::Value>| {
                let cap = cap.clone();
                async move {
                    *cap.lock().unwrap() = Some(body);
                    Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
        let msg_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let msg_addr = msg_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(msg_listener, messages).await.unwrap() });

        (
            format!("http://{people_addr}"),
            format!("http://{msg_addr}"),
            captured,
        )
    }

    /// A ready step ADDRESSED to someone. Since the on-call
    /// broadcast was removed (David, 934cb22c: "we aren't ready for
    /// human on-call yet"), an assignee is what makes a READY step
    /// notify at all, so the tests that check message SHAPE use this.
    fn assigned_ready_payload() -> serde_json::Value {
        let mut p = ready_payload();
        p["assignee_id"] = serde_json::json!("emp-aa-001");
        p
    }

    fn ready_payload() -> serde_json::Value {
        serde_json::json!({
            "job_id": "11111111-1111-1111-1111-111111111111",
            "step_id": "22222222-2222-2222-2222-222222222222",
            "kind": "review-design",
            "subject_kind": "custom",
            "subject_id": "docs/design/the-three-layers.md",
            "metadata": { "authority_role": "platform-admin" }
        })
    }

    /// The notification exists because one specific step became ready,
    /// so it must open that step. Linking to the Job leaves the reader
    /// to find it again among the others — work the message already
    /// did.
    /// The defect this handler was filed for. A `task` step is
    /// documented as "Simple assigned task for HR, IT, admin" with
    /// `required_roles = []` — assignment IS its routing mechanism —
    /// and this handler used to key on `authority_role` alone, so
    /// filing a task FOR someone told them nothing.
    ///
    /// Caught by the inbox rather than by code: two backlog-items with
    /// gated triage steps notified automatically, while two ad-hoc
    /// tasks assigned to the same person needed a message sent by
    /// hand.
    #[tokio::test]
    async fn an_assigned_step_notifies_its_assignee_with_no_role() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let mut payload = ready_payload();
        payload["assignee_id"] = serde_json::json!("emp-bootstrap-admin");
        // No authority_role at all — the case that used to be a no-op.
        payload["metadata"] = serde_json::json!({});
        h.invoke(&[], &ctx(payload)).await.expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        assert_eq!(sent["recipient_id"], "emp-bootstrap-admin");
    }

    /// An assignee is the more specific claim: a role says someone
    /// like you should do this, an assignee says you specifically. So
    /// when both are present the person wins, and the role's on-call
    /// member (emp-aa in the mock) is NOT the recipient.
    #[tokio::test]
    async fn the_assignee_wins_over_the_role() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let mut payload = ready_payload();
        payload["assignee_id"] = serde_json::json!("emp-named");
        h.invoke(&[], &ctx(payload)).await.expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        assert_eq!(sent["recipient_id"], "emp-named");
        assert_ne!(sent["recipient_id"], "emp-aa");
    }

    /// Neither signal is still the only no-op. Outcome steps an
    /// operator picks off a queue must not generate an inbox row each.
    #[tokio::test]
    async fn a_step_with_neither_assignee_nor_role_stays_silent() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let mut payload = ready_payload();
        payload["metadata"] = serde_json::json!({});
        h.invoke(&[], &ctx(payload)).await.expect("no-op");
        assert!(captured.lock().unwrap().is_none(), "nothing should be sent");
    }

    #[tokio::test]
    async fn links_to_the_step_not_the_job() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        h.invoke(&[], &ctx(assigned_ready_payload()))
            .await
            .expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        assert_eq!(
            sent["entity_ref"]["entity_path"],
            "/jobs/11111111-1111-1111-1111-111111111111/steps/22222222-2222-2222-2222-222222222222"
        );
        assert_eq!(sent["entity_ref"]["entity_type"], "step");
        assert_eq!(
            sent["entity_ref"]["entity_id"],
            "22222222-2222-2222-2222-222222222222"
        );
    }

    /// An inbox where every row reads the same is a list you scroll
    /// past. Seven feedback Jobs produced seven identical "Ready: task
    /// step needs the platform-admin team" lines.
    #[tokio::test]
    async fn subject_names_the_subject() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        h.invoke(&[], &ctx_on("step.done.task", ready_payload()))
            .await
            .expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        let subject = sent["subject"].as_str().unwrap_or_default();
        assert!(
            subject.contains("docs/design/the-three-layers.md"),
            "subject must identify WHICH item: {subject}"
        );
        assert!(subject.contains("review-design"), "subject: {subject}");
        // This used to also assert the body named the responsible TEAM.
        // That wording only ever appeared on the ready-plus-role path,
        // and that path no longer sends anything (David, 934cb22c: "we
        // aren't ready for human on-call yet"), so there is no surviving
        // message that names a team. What the body must still do is say
        // what happened — dropping the assertion rather than replacing
        // it would leave the body unchecked.
        assert!(
            sent["body"]
                .as_str()
                .unwrap_or_default()
                .contains("completed"),
            "body must say what happened to the step: {}",
            sent["body"]
        );
    }

    /// Redelivery is at-least-once, so the id has to be stable per
    /// (step, recipient) or a JetStream retry stacks a duplicate row.
    #[tokio::test]
    async fn notifies_the_lowest_id_holder_with_a_stable_id() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        h.invoke(&[], &ctx_on("step.done.task", ready_payload()))
            .await
            .expect("notify");

        let sent = captured
            .lock()
            .unwrap()
            .clone()
            .expect("a message was sent");
        assert_eq!(sent["recipient_id"], "emp-aa");
        assert_eq!(
            sent["id"],
            "notify:22222222-2222-2222-2222-222222222222:emp-aa"
        );
    }

    /// The job-owner arm is a FALLBACK for a done topic (backlog
    /// 58f0b536): a done step that still names a role is answered by
    /// the role's on-call member exactly as before pr-train v2, even
    /// when the event also names the job's owner.
    #[tokio::test]
    async fn a_done_step_with_a_role_still_reaches_the_role_not_the_owner() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let mut payload = ready_payload();
        payload["job_owner_id"] = serde_json::json!("emp-owner");
        h.invoke(&[], &ctx_on("step.done.task", payload))
            .await
            .expect("notify");
        let sent = captured.lock().unwrap().clone().expect("posted");
        assert_eq!(sent["recipient_id"], "emp-aa");
    }

    /// The owner arm never reaches a READY topic: "no on-call
    /// broadcast for a ready step" (David, 934cb22c) stands, and a
    /// ready step with no assignee and no role stays the no-op it was
    /// — with an owner on the event or not.
    #[tokio::test]
    async fn a_ready_step_never_falls_back_to_the_jobs_owner() {
        let h = MessagesNotify::new(
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
        );
        let mut payload = ready_payload();
        payload["metadata"] = serde_json::json!({});
        payload["job_owner_id"] = serde_json::json!("emp-owner");
        let res = h.invoke(&[], &ctx(payload)).await;
        assert!(
            res.is_ok(),
            "a ready step with only an owner touches nothing: {res:?}"
        );
    }

    /// A step marked `notify_on_done` asked for someone to be told, so
    /// completing it and reaching NO ONE is a delivery that failed, not
    /// a no-op (backlog eba750db). It used to return `Ok(())`: 619
    /// marked completions on 216 trains between 2026-09-18 and
    /// 2026-09-25 sent nothing and left nothing a reader could find. A
    /// PERMANENT error is what the runner dead-letters onto the packet
    /// on the first delivery — the same payload names no one on every
    /// redelivery, so spending the budget would only delay the record.
    /// No HTTP either: the unreachable URLs would turn any call into a
    /// Downstream error instead.
    #[tokio::test]
    async fn a_marked_done_step_that_names_no_one_dead_letters() {
        let h = MessagesNotify::new(
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
        );
        let mut payload = ready_payload();
        payload["metadata"] = serde_json::json!({});
        let res = h.invoke(&[], &ctx_on("step.done.task", payload)).await;
        match res {
            Err(HandlerError::Permanent(msg)) => {
                assert!(
                    msg.contains("22222222-2222-2222-2222-222222222222"),
                    "the record names the step: {msg}"
                );
                assert!(
                    msg.contains("no assignee, no authority_role and no job owner"),
                    "the record says why no one was reached: {msg}"
                );
            }
            other => panic!("a marked step reaching no one must dead-letter, got {other:?}"),
        }
    }

    /// The same failure through the role arm: the marked step names a
    /// role, and nobody active holds it. Nothing is sent, and the
    /// dead-letter names the vacant role, which is the thing to fix.
    #[tokio::test]
    async fn a_marked_done_step_whose_role_nobody_holds_dead_letters() {
        let (people, messages, captured) = mock_services_with(serde_json::json!([])).await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let res = h
            .invoke(&[], &ctx_on("step.done.task", ready_payload()))
            .await;
        match res {
            Err(HandlerError::Permanent(msg)) => assert!(
                msg.contains("platform-admin"),
                "the record names the vacant role: {msg}"
            ),
            other => panic!("a vacant role on a marked step must dead-letter, got {other:?}"),
        }
        assert!(captured.lock().unwrap().is_none(), "nothing was sent");
    }

    /// The silences that STAY silent, pinned so the dead-letter above
    /// cannot spread to them: a READY step that names only a role is
    /// the pull queue's, by decision (David, 934cb22c: "we aren't ready
    /// for human on-call yet"). Nobody asked for a push, so reaching
    /// nobody is not a failure. (A ready step naming no one is pinned
    /// by `a_step_with_neither_assignee_nor_role_stays_silent`.)
    #[tokio::test]
    async fn a_ready_step_with_only_a_role_stays_silent_by_design() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let res = h.invoke(&[], &ctx(ready_payload())).await;
        assert!(res.is_ok(), "a role-only ready step is a no-op: {res:?}");
        assert!(captured.lock().unwrap().is_none(), "nothing was sent");
    }

    #[tokio::test]
    async fn neither_signal_makes_no_http_call_at_all() {
        // Renamed from `no_authority_role_is_noop`, which became an
        // overclaim: a step with no authority_role but WITH an assignee
        // now notifies. The narrower truth this still proves is the
        // valuable one — with neither signal the handler returns
        // without touching the network, since the URLs are unreachable
        // and any call would error.
        let h = MessagesNotify::new(
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
        );
        let payload = serde_json::json!({
            "job_id": "11111111-1111-1111-1111-111111111111",
            "step_id": "22222222-2222-2222-2222-222222222222",
            "kind": "outcome",
            "subject_kind": "vendor",
            "subject_id": "vnd-1",
            "metadata": { "outcome_kind": "completed" }
        });
        let res = h.invoke(&[], &ctx(payload)).await;
        assert!(res.is_ok(), "no-role step should be a no-op: {res:?}");
    }

    #[tokio::test]
    async fn malformed_payload_errors() {
        let h = MessagesNotify::new(
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
            "http://127.0.0.1:1",
        );
        let res = h
            .invoke(&[], &ctx(serde_json::json!("not-an-object")))
            .await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))));
    }

    /// A step can notify at READY and again at DONE (the train's
    /// keep-going signal — feedback from David 2026-08-09: BOSS
    /// itself alerts us when a wait ends). The two must not collapse
    /// on the dedup id, so the rule passes `id_prefix = "done"` and
    /// the posted message id changes prefix.
    #[tokio::test]
    async fn id_prefix_arg_separates_done_notifications_from_ready() {
        let (people, messages, captured) = mock_services().await;
        let h = MessagesNotify::with_client(
            crate::handlers::common::api_client(),
            people.clone(),
            people,
            messages,
        );
        let payload = assigned_ready_payload();
        let args = vec![(
            "id_prefix".to_string(),
            boss_dispatcher::rules::expr::Value::String("done".into()),
        )];
        h.invoke(&args, &ctx(payload)).await.expect("handles");
        let body = captured.lock().unwrap().clone().expect("posted");
        assert_eq!(
            body["id"], "done:22222222-2222-2222-2222-222222222222:emp-aa-001",
            "the id prefix must come from the rule arg"
        );
    }
}
