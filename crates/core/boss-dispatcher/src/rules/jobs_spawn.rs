//! `jobs.spawn` handler — the load-bearing event-routed spawn handler.
//!
//! Spawning a Job in reaction to an event is a data-driven rule, not a
//! hardcoded branch: the rule registry composes this handler, which
//! turns args into the body of `POST /api/jobs` and stamps actor
//! provenance per the design D2 actor model.
//!
//! Rule shape:
//! ```toml
//! do = [{ handler = "jobs.spawn", args = {
//!   kind = "\"ingredient-restock\"",
//!   subject_kind = "\"vendor\"",
//!   subject = "vendor_for(part_sku)",
//! }}]
//! ```
//!
//! A `metadata.<field>` arg parameterizes the spawned Job's metadata,
//! and may be a LIST (4d53fae2):
//! ```toml
//! do = [{ handler = "jobs.spawn", args = {
//!   kind = "\"ops-request\"",
//!   "metadata.verb" = "\"tag-release\"",
//!   "metadata.args" = "[\"v\" , version, job_id]",
//! }}]
//! ```
//! An ops-request is a verb plus its args, so until the DSL had a list
//! literal a request with args could not be filed by rule at all and
//! was filed by a handler written for the purpose.
//!
//! Required args: `kind`, `subject_kind`, `subject`.
//! Optional args: `title` (defaults to "Auto-spawn from rule
//! `<rule-name>`"), `priority` (defaults to "standard"), `id_from`
//! (a nonblank string identifying one logical spawn within the rule),
//! and `parent_step_id` (the delegate-subjob parent — D7). A rule
//! supplies at most one of `id_from` and `parent_step_id`.
//!
//! ## Delegate-subjob linkage (D7)
//!
//! When `parent_step_id` is supplied (the `step.ready.delegate-subjob`
//! rule passes it), the handler:
//!   1. Stamps `parent_step_id` into the spawned (child) Job's
//!      `metadata` — the reverse link the `jobs.subjob_resolve` handler
//!      reads to find the parent step when the child closes.
//!   2. After the spawn POST succeeds, reads the new Job's `id` from
//!      the response and `PUT`s the parent step's `embedded_job` to it
//!      — the forward `Step.embedded_job` link the SPA descends into.
//! The parent *Job* id needed for that PUT comes from the triggering
//! event payload's `job_id` (the `step.ready` marker carries it).

use super::expr::Value;
use super::handler::{Handler, HandlerError, InvocationContext, arg, arg_string};
use async_trait::async_trait;
use boss_core::job::Priority;
use serde_json::json;
use std::sync::Arc;

pub struct JobsSpawn {
    /// Stamped with the machine token, redirects off. The spawn POST and
    /// the parent-step PUT went out with no token until review S2 of
    /// design 6805c764 car 2, so a jobs port in `enforce` would have
    /// refused every sub-job a rule opened.
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsSpawn {
    /// Construct with the jobs-api base URL (e.g. `http://127.0.0.1:7900`).
    /// The tests point this at a loopback server; there is no
    /// constructor taking a caller's `reqwest::Client`, whose redirect
    /// policy could not be turned off (review of 6fbc7fc7, finding 1).
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: boss_core::machine_token::Client::build(reqwest::Client::builder())
                .expect("reqwest client always builds"),
            jobs_base: jobs_base.into(),
        })
    }
}

/// The JSON a `metadata.<field>` arg lands as, or `None` for a value
/// with no JSON form.
///
/// A LIST is the reason this is a function (backlog 4d53fae2). An
/// ops-request is a verb plus its args — `["tag-release", "v1.2.3",
/// "<packet>"]` — and while `metadata.*` took scalars only, a rule
/// could not file one, so the request was filed by a handler written
/// for the purpose. The DSL now has a list literal, and this is where
/// it reaches the spawned Job's metadata.
///
/// `Absent` and `Null` answer `None` and the field is left off
/// entirely, which is what the absent-arg guard in `match_event`
/// already refuses one level up: a key present with a hole in it
/// would read as a real value downstream.
///
/// `pub` because `jobs.retract_matching` lands its `note.<field>` args
/// on a packet the same way (backlog ac0a0abd) — one reading of "a
/// rule arg as JSON", not a second copy (CLAUDE.md §9a).
pub fn metadata_arg_json(v: &Value) -> Option<serde_json::Value> {
    match v {
        Value::String(s) => Some(json!(s)),
        Value::Int(i) => Some(json!(i)),
        Value::Float(x) => Some(json!(x)),
        Value::Bool(b) => Some(json!(b)),
        Value::List(items) => Some(serde_json::Value::Array(
            items.iter().filter_map(metadata_arg_json).collect(),
        )),
        Value::Null | Value::Absent => None,
    }
}

/// The id of the child a delegate-subjob step opens, derived from that
/// step and nothing else (backlog 558396ff).
///
/// The spawn is two writes — POST the child, then PUT the parent step's
/// `embedded_job` — and since car 88123ae0 the PUT is refused 409 when it
/// races a metadata write, writing nothing. The handler errs, the event
/// is NAKed and redelivered, and the POST runs again: with an id the
/// server minted, every refusal was one more child job (conservation).
/// Keyed on the parent step, the re-sent POST names the packet the first
/// one opened, and the jobs API answers it rather than admitting it
/// twice. The step, not the delivery: one delegate-subjob step owns one
/// child, however many times its `step.ready` is read.
fn delegated_child_id(parent_step_id: &str) -> String {
    spawn_id(&format!("delegate-subjob-child:{parent_step_id}"))
}

fn spawn_id(key: &str) -> String {
    const SPAWN_NAMESPACE: uuid::Uuid =
        uuid::Uuid::from_u128(0x5a5a_d7c1_0000_4000_8000_5583_96ff_0001);
    uuid::Uuid::new_v5(&SPAWN_NAMESPACE, key.as_bytes()).to_string()
}

fn keyed_spawn_id(rule_name: &str, id_from: &str) -> String {
    // Frame the rule name so colons in one argument cannot move the
    // separator. Preserve the existing delegate key format.
    spawn_id(&format!(
        "rule-spawn:{}:{rule_name}:{id_from}",
        rule_name.len()
    ))
}

/// Is this refusal body the open-subject fence's "already occupied"
/// (backlog 66304b06)? Read off its `code`, never its prose: any other
/// 409 stays the error it is.
fn occupied(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_owned))
        .as_deref()
        == Some(boss_jobs::open_subject::OCCUPIED)
}

#[async_trait]
impl Handler for JobsSpawn {
    fn name(&self) -> &'static str {
        "jobs.spawn"
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let kind = arg_string(args, "kind")?;
        let subject_kind = arg_string(args, "subject_kind")?;
        let subject = arg_string(args, "subject")?;
        let priority = match arg(args, "priority") {
            None => Priority::Standard,
            Some(_) => {
                let priority = arg_string(args, "priority")?;
                serde_json::from_value::<Priority>(json!(priority)).map_err(|error| {
                    HandlerError::Permanent(format!("jobs.spawn priority: {error}"))
                })?
            }
        };

        // Optional delegate-subjob (D7) parent link. When present the
        // spawned Job is a child of a delegate-subjob step; we stamp
        // the reverse link into its metadata and later set the parent
        // step's forward `embedded_job` pointer.
        let parent_step_id = match arg(args, "parent_step_id") {
            None => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(other) => {
                return Err(HandlerError::BadArgType {
                    arg: "parent_step_id".to_string(),
                    expected: "string",
                    got: other.kind(),
                });
            }
        };
        let id = match arg(args, "id_from") {
            None => parent_step_id.as_deref().map(delegated_child_id),
            Some(_) => {
                let id_from = arg_string(args, "id_from")?;
                if id_from.trim().is_empty() {
                    return Err(HandlerError::Permanent(
                        "jobs.spawn id_from must be nonblank".into(),
                    ));
                }
                if parent_step_id.is_some() {
                    return Err(HandlerError::Permanent(
                        "jobs.spawn accepts either id_from or parent_step_id".into(),
                    ));
                }
                Some(keyed_spawn_id(&ctx.rule_name, id_from))
            }
        };

        // ONE OPEN PACKET PER SUBJECT (backlog 66304b06). A rule passing
        // `if_no_open_subject = true` has its packet admitted under the
        // jobs API's open-subject fence, the same fence `boss job early`
        // files through — so a `when` guard's READ is no longer the only
        // thing between this firing and a second open packet. A subject
        // already occupied is this firing SUPPRESSED, exactly as the
        // guard would have suppressed it, never an error to redeliver.
        let fenced = match arg(args, boss_jobs::open_subject::SPAWN_ARG) {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => {
                return Err(HandlerError::BadArgType {
                    arg: boss_jobs::open_subject::SPAWN_ARG.to_string(),
                    expected: "bool",
                    got: other.kind(),
                });
            }
        };

        // Build the actor identity per the rule-as-actor model. This
        // string lands in audit_log via the gateway's x-boss-user
        // header → jobs-api → events.JOB_OPENED.
        //
        // The ONE dispatcher identity (`super::actor`), not a local
        // copy (backlog 2d221b76). This handler signed as role `system`,
        // which no policy row grants anything: the child POST asks the
        // policy nothing and was admitted, and the parent-step PUT below
        // asks for (update, step) and was refused 403 on every
        // redelivery, so no delegate-subjob step could ever be linked.
        let actor_id = format!("rule:{}", ctx.rule_name);
        let user_header = super::actor::dispatcher_actor_header(&ctx.rule_name);

        let mut metadata = json!({
            "spawned_by_rule": ctx.rule_name,
            "triggered_by_event_id": ctx.triggering_event_id,
            "triggered_by_topic": ctx.triggering_topic,
        });
        if let (Some(psid), Some(map)) = (&parent_step_id, metadata.as_object_mut()) {
            // The reverse link: jobs.subjob_resolve gates on this key's
            // presence and uses it to PUT the parent step back to done.
            map.insert("parent_step_id".to_string(), json!(psid));
            // Also stamp the parent *Job* id (carried on the triggering
            // `step.ready` payload) so the resolve handler can address
            // PUT /api/jobs/{parent_job}/steps/{parent_step} without a
            // search — the child knows both ends of the link.
            if let Some(parent_job_id) = ctx.event_payload.get("job_id").and_then(|v| v.as_str()) {
                map.insert("parent_job_id".to_string(), json!(parent_job_id));
            }
        }
        // Merge any `metadata.<field>` args into the Job metadata so a rule
        // can parameterize the spawned Job — e.g. the reorder rule passes
        // `metadata.part_sku` so the restock buys one ingredient and the
        // per-SKU dedup can match an in-flight restock for that SKU.
        if let Some(map) = metadata.as_object_mut() {
            for (k, v) in args {
                if let Some(field) = k.strip_prefix("metadata.")
                    && let Some(jv) = metadata_arg_json(v)
                {
                    map.insert(field.to_string(), jv);
                }
            }
        }

        // The docstring always promised an optional `title` arg; the
        // body ignored it until the design-review spawn needed one (a
        // review titled "Auto-spawn from rule …" in an operator's
        // queue is a label, not a title).
        let title = match arg(args, "title") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => format!("Auto-spawn from rule {}", ctx.rule_name),
        };
        let mut body = json!({
            "kind": kind,
            "subject": {
                "subject_kind": subject_kind,
                "id": subject,
            },
            "title": title,
            "owner_id": actor_id,
            "priority": priority,
            "status": "open",
            "metadata": metadata,
            "tags": ["dispatcher-spawned"]
        });
        // A delegate-subjob child carries an id derived from its parent
        // step, so the redelivery that follows a refused link below
        // re-sends the SAME packet and the jobs API answers it instead
        // of admitting a second child (558396ff). Ordinary rules can
        // supply their own logical key. With neither key, jobs-api
        // still mints the id.
        if let (Some(id), Some(map)) = (id, body.as_object_mut()) {
            map.insert("id".to_string(), json!(id));
        }

        let url = if fenced {
            format!(
                "{}/api/jobs?{}=true",
                self.jobs_base.trim_end_matches('/'),
                boss_jobs::open_subject::QUERY_PARAM
            )
        } else {
            format!("{}/api/jobs", self.jobs_base.trim_end_matches('/'))
        };
        // The spawned Job inherits the triggering event's sim-ness.
        // Without this header jobs-api sees no sim chain and records
        // the Job as real — and because a Job's `simulated` bit is
        // immutable once written, a restock spawned by the simulated
        // brewery became a permanent real Job that the epoch trim
        // would never collect.
        let resp = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("x-boss-user", user_header.as_str())
            .header("x-sim-origin", crate::next_hop::sim_origin_value())
            .json(&body)
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("POST {url}: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            if fenced && status == reqwest::StatusCode::CONFLICT && occupied(&body) {
                tracing::info!(
                    rule = %ctx.rule_name,
                    %kind,
                    %subject,
                    %body,
                    "jobs.spawn suppressed: an open packet already names this subject",
                );
                return Ok(());
            }
            return Err(HandlerError::Downstream(format!(
                "POST {url} returned {status}: {body}"
            )));
        }
        let created: Option<serde_json::Value> =
            if fenced || parent_step_id.is_some() {
                Some(resp.json().await.map_err(|e| {
                    HandlerError::Downstream(format!("spawn response not JSON: {e}"))
                })?)
            } else {
                None
            };
        // A fenced admission answers that it was fenced. An older jobs
        // API ignores the query parameter and admits unfenced, and that
        // is said here rather than counted as the fence (66304b06). A
        // 200 is the already-admitted answer for an id the caller sent,
        // which admitted nothing now.
        if fenced
            && status == reqwest::StatusCode::CREATED
            && created
                .as_ref()
                .and_then(|c| c.get("admission"))
                .and_then(|a| a.as_str())
                != Some(boss_jobs::open_subject::ADMITTED)
        {
            return Err(HandlerError::Permanent(format!(
                "POST {url} admitted a packet without the open-subject fence it was asked \
                 for (answer {created:?}): the jobs API predates it, so this rule's packet \
                 was filed unfenced"
            )));
        }

        // D7 forward link: set the parent step's `embedded_job` to the
        // Job we just created so traversal descends from the
        // delegate-subjob step into the child's step graph. Skipped
        // entirely for ordinary spawns (no parent_step_id arg).
        if let Some(parent_step_id) = parent_step_id {
            // Parse `{ "id": "<uuid>" }` out of the create-job response.
            let created = created.ok_or_else(|| {
                HandlerError::Downstream("spawn response was not read".to_string())
            })?;
            let child_job_id = created
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HandlerError::Downstream("spawn response missing `id`".to_string()))?
                .to_string();

            // The parent *Job* id rides on the triggering event payload
            // (`step.ready.<kind>` carries `job_id`); we need it to
            // address the PUT /api/jobs/{job}/steps/{step}.
            let parent_job_id = ctx
                .event_payload
                .get("job_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    HandlerError::Downstream(
                        "step.ready payload missing job_id; cannot link parent step".to_string(),
                    )
                })?;

            // PATCH-on-PUT: send only `embedded_job`; the jobs-api
            // overlays it onto the current step row and keeps every
            // other field intact (status stays Ready — the step is
            // *waiting* on the child, not done yet).
            let step_url = format!(
                "{}/api/jobs/{}/steps/{}",
                self.jobs_base.trim_end_matches('/'),
                parent_job_id,
                parent_step_id,
            );
            let put_body = json!({ "embedded_job": child_job_id });
            let put_resp = self
                .client
                .put(&step_url)
                .header("Content-Type", "application/json")
                .header("x-boss-user", user_header.as_str())
                .header("x-sim-origin", crate::next_hop::sim_origin_value())
                .json(&put_body)
                .send()
                .await
                .map_err(|e| HandlerError::Downstream(format!("PUT {step_url}: {e}")))?;
            if !put_resp.status().is_success() {
                let status = put_resp.status();
                let put_text = put_resp.text().await.unwrap_or_default();
                return Err(HandlerError::Downstream(format!(
                    "PUT {step_url} returned {status}: {put_text}"
                )));
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::expr::Value;
    use super::*;

    #[tokio::test]
    async fn rejects_missing_kind_arg() {
        let h = JobsSpawn::new("http://127.0.0.1:1");
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "test".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "x".into(),
            event_payload: serde_json::json!({}),
        };
        let res = h
            .invoke(
                &[("subject_kind".to_string(), Value::String("vendor".into()))],
                &ctx,
            )
            .await;
        assert!(matches!(res, Err(HandlerError::MissingArg(_))));
    }

    #[tokio::test]
    async fn rejects_wrong_type_arg() {
        let h = JobsSpawn::new("http://127.0.0.1:1");
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "test".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "x".into(),
            event_payload: serde_json::json!({}),
        };
        let res = h
            .invoke(
                &[
                    ("kind".to_string(), Value::Int(42)),
                    ("subject_kind".to_string(), Value::String("vendor".into())),
                    ("subject".to_string(), Value::String("vnd-1".into())),
                ],
                &ctx,
            )
            .await;
        assert!(matches!(res, Err(HandlerError::BadArgType { .. })));
    }

    #[test]
    fn a_metadata_arg_carries_a_list_whole() {
        // 4d53fae2. An ops-request is a verb plus an args LIST, and a
        // `metadata.*` arg took scalars only — `_ => continue` dropped
        // anything else SILENTLY, so a rule that tried would have
        // filed a request with no args at all. Both halves are pinned:
        // the list arrives as a JSON array, and a shape the DSL cannot
        // produce here is still skipped rather than guessed at.
        assert_eq!(
            metadata_arg_json(&Value::List(vec![
                Value::String("tag-release".into()),
                Value::String("v1.2.3".into()),
                Value::Int(3),
            ])),
            Some(json!(["tag-release", "v1.2.3", 3])),
        );
        assert_eq!(
            metadata_arg_json(&Value::List(Vec::new())),
            Some(json!([])),
            "an empty args list is a verb with no args, not a skip"
        );
        assert_eq!(
            metadata_arg_json(&Value::String("x".into())),
            Some(json!("x"))
        );
        assert_eq!(metadata_arg_json(&Value::Absent), None);
    }

    /// A jobs API that holds packets by id the way the real one does
    /// since 558396ff (an id already held is answered, not re-created),
    /// and refuses the FIRST step PUT the way a PUT racing a metadata
    /// write is refused since car 88123ae0: 409, nothing written.
    #[derive(Default)]
    struct FakeJobsApi {
        children: std::sync::Mutex<Vec<String>>,
        embedded: std::sync::Mutex<Vec<String>>,
    }

    async fn serve(api: Arc<FakeJobsApi>) -> String {
        use axum::extract::{Json, State};
        use axum::http::StatusCode;
        use axum::routing::{post, put};

        async fn create(
            State(api): State<Arc<FakeJobsApi>>,
            Json(body): Json<serde_json::Value>,
        ) -> (StatusCode, Json<serde_json::Value>) {
            // No id on the wire is a fresh packet, as serde's default
            // mints one server-side.
            let id = body
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("minted-{}", api.children.lock().unwrap().len()));
            let mut children = api.children.lock().unwrap();
            if children.contains(&id) {
                return (StatusCode::OK, Json(json!({ "id": id })));
            }
            children.push(id.clone());
            (StatusCode::CREATED, Json(json!({ "id": id })))
        }
        async fn link(
            State(api): State<Arc<FakeJobsApi>>,
            Json(body): Json<serde_json::Value>,
        ) -> StatusCode {
            let mut embedded = api.embedded.lock().unwrap();
            embedded.push(
                body["embedded_job"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
            if embedded.len() == 1 {
                StatusCode::CONFLICT
            } else {
                StatusCode::NO_CONTENT
            }
        }

        let app = axum::Router::new()
            .route("/api/jobs", post(create))
            .route("/api/jobs/{job}/steps/{step}", put(link))
            .with_state(api);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_keyed_spawn_deduplicates_the_parent_and_carries_its_priority() {
        use boss_core::publisher::DomainPublisher;
        use boss_jobs::http::{JobsApiState, router};
        use boss_jobs::{InMemoryJobs, JobFilter, JobsRepository};
        use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
        use boss_testing::RecordingEventBus;

        let jobs = Arc::new(InMemoryJobs::new());
        let bus = RecordingEventBus::new();
        let policy = FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .build();
        let app = router(JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(policy),
            Arc::new(boss_clock_client::WallClockClient),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let h = JobsSpawn::new(format!("http://{addr}"));
        let mut ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "continue-backlog".into(),
            triggering_event_id: "event-1".into(),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: json!({}),
        };
        let ordinary = [
            ("kind".into(), Value::String("backlog-item".into())),
            ("subject_kind".into(), Value::String("custom".into())),
            ("subject".into(), Value::String("engineering".into())),
        ];
        let mut keyed = ordinary.to_vec();
        keyed.push(("priority".into(), Value::String("critical".into())));
        keyed.push(("id_from".into(), Value::String("source:one".into())));

        let redelivered = InvocationContext {
            triggering_event_id: "event-2".into(),
            ..ctx.clone()
        };
        let (first, second) = tokio::join!(h.invoke(&keyed, &ctx), h.invoke(&keyed, &redelivered));
        first.unwrap();
        second.unwrap();
        h.invoke(&keyed, &ctx).await.unwrap();
        let filter = JobFilter::default();
        let (admitted, total) = jobs.list_jobs(&filter, 10, 0).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(admitted[0].priority, Priority::Urgent);
        assert!(admitted[0].metadata.get("parent_step_id").is_none());

        // The same key under another rule is an independent spawn.
        // Colons in a rule name or key do not make these pairs equal.
        ctx.rule_name = "continue-backlog:source".into();
        keyed[4].1 = Value::String("one".into());
        h.invoke(&keyed, &ctx).await.unwrap();
        keyed[4].1 = Value::String("two".into());
        h.invoke(&keyed, &ctx).await.unwrap();
        h.invoke(&ordinary, &ctx).await.unwrap();
        h.invoke(&ordinary, &ctx).await.unwrap();

        let (admitted, total) = jobs.list_jobs(&filter, 10, 0).await.unwrap();
        assert_eq!(total, 5);
        // Pinned as the whole list, ranked, rather than a count of one
        // variant compared where it is used (review 1157e2b7, B1).
        let mut priorities: Vec<Priority> = admitted.iter().map(|job| job.priority).collect();
        priorities.sort_by_key(|p| std::cmp::Reverse(p.number()));
        assert_eq!(
            priorities,
            vec![
                Priority::Urgent,
                Priority::Urgent,
                Priority::Urgent,
                Priority::Standard,
                Priority::Standard,
            ]
        );
    }

    #[tokio::test]
    async fn a_redelivered_delegate_spawn_opens_one_child() {
        // Backlog 558396ff, from the review of car 88123ae0. The spawn
        // POSTs the child, then PUTs the parent step's `embedded_job`.
        // A PUT that races a metadata write is refused 409 and writes
        // nothing; the handler errs, the event is NAKed, JetStream
        // redelivers it, and the POST runs again. With an id the server
        // minted, that was a second child every time.
        let api = Arc::new(FakeJobsApi::default());
        let h = JobsSpawn::new(serve(api.clone()).await);
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "spawn-subjob-on-delegate-subjob-step-ready".into(),
            triggering_event_id: "evt-ready-1".into(),
            triggering_topic: "step.ready.delegate-subjob".into(),
            event_payload: json!({ "job_id": "parent-job-1", "step_id": "parent-step-1" }),
        };
        let args = [
            ("kind".to_string(), Value::String("equipment-repair".into())),
            ("subject_kind".to_string(), Value::String("asset".into())),
            ("subject".to_string(), Value::String("SYS-42".into())),
            (
                "parent_step_id".to_string(),
                Value::String("parent-step-1".into()),
            ),
        ];

        let first = h.invoke(&args, &ctx).await;
        assert!(
            first.is_err(),
            "precondition: the refused link is an error, so the event is redelivered"
        );
        h.invoke(&args, &ctx)
            .await
            .expect("the redelivery links the child");

        let children = api.children.lock().unwrap().clone();
        assert_eq!(
            children.len(),
            1,
            "one delegate-subjob step, one child — got {children:?}"
        );
        let embedded = api.embedded.lock().unwrap().clone();
        assert_eq!(
            embedded,
            vec![children[0].clone(), children[0].clone()],
            "both link attempts name the one child"
        );
    }

    /// A jobs API whose admission and step PUT ask the policy the way
    /// the real ones do (`create_job`: `check(user, Create, job)`;
    /// `update_step`: `check(user, Update, step)`; 403 on Deny), through
    /// the real header extractor and the real engine over the rules core
    /// ships. It records who each open and each link was signed as.
    #[derive(Default)]
    struct PolicedJobsApi {
        opened_as: std::sync::Mutex<Vec<String>>,
        linked_as: std::sync::Mutex<Vec<String>>,
    }

    fn shipped_policy() -> boss_policy_client::PolicyEngine<boss_policy_client::InMemoryPolicy> {
        boss_policy_client::PolicyEngine::new(Arc::new(
            boss_policy_client::InMemoryPolicy::with_rules(
                boss_policy_client::defaults::default_rules(),
            ),
        ))
    }

    async fn serve_policed(api: Arc<PolicedJobsApi>) -> String {
        use axum::extract::{Json, State};
        use axum::http::StatusCode;
        use axum::routing::{post, put};
        use boss_policy_client::{Action, CurrentUser, Resource};

        async fn create(
            State(api): State<Arc<PolicedJobsApi>>,
            CurrentUser(user): CurrentUser,
            Json(body): Json<serde_json::Value>,
        ) -> (StatusCode, Json<serde_json::Value>) {
            // Admission asks (create, job), as create_job does since
            // backlog f306b249. Until then it asked nothing, so the
            // child was always admitted — which is why the link's
            // refusal was invisible: a child existed, its link did not.
            // With admission asking, a `system` spawn would open nothing.
            let decision = shipped_policy()
                .check(&user, Action::Create, Resource::job())
                .await
                .expect("the in-memory engine answers");
            if !decision.is_allowed() {
                return (StatusCode::FORBIDDEN, Json(json!({})));
            }
            api.opened_as.lock().unwrap().push(user.id);
            (StatusCode::CREATED, Json(json!({ "id": body["id"] })))
        }
        async fn link(
            State(api): State<Arc<PolicedJobsApi>>,
            CurrentUser(user): CurrentUser,
        ) -> StatusCode {
            let decision = shipped_policy()
                .check(&user, Action::Update, Resource::step())
                .await
                .expect("the in-memory engine answers");
            if !decision.is_allowed() {
                return StatusCode::FORBIDDEN;
            }
            api.linked_as.lock().unwrap().push(user.id);
            StatusCode::NO_CONTENT
        }

        let app = axum::Router::new()
            .route("/api/jobs", post(create))
            .route("/api/jobs/{job}/steps/{step}", put(link))
            .with_state(api);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn the_parent_step_link_is_signed_with_an_identity_the_policy_lets_write_a_step() {
        // Backlog 2d221b76, from the adversarial review of the
        // packet-scope car. The spawn signed its writes as role
        // `system`, which no policy row grants anything — not in the
        // rules core ships, and not on the live estate (GET
        // /api/policy/rules, 2026-09-27: zero rows for `system`; only
        // platform-admin and break-glass hold update on step). The
        // child POST was admitted without a policy question, so the
        // child opened and the parent step's `embedded_job` PUT was
        // refused 403, every time, on every redelivery.
        //
        // The fixture can catch it: the same engine refuses `system`.
        let system: boss_policy_client::User = serde_json::from_value(json!({
            "id": "rule:spawn-subjob-on-delegate-subjob-step-ready",
            "role": "system",
            "access_tier": "operator",
            "territory_account_ids": [],
            "direct_report_ids": [],
            "department": null,
        }))
        .unwrap();
        assert!(
            !shipped_policy()
                .check(
                    &system,
                    boss_policy_client::Action::Update,
                    boss_policy_client::Resource::step()
                )
                .await
                .unwrap()
                .is_allowed(),
            "precondition: the shipped policy refuses role `system` a step write"
        );
        // And, since backlog f306b249 made admission ask, an open: every
        // spawn — not only a delegate-subjob's — would open nothing as
        // `system` (15 live rules, ~125 opens in the 36 hours measured).
        assert!(
            !shipped_policy()
                .check(
                    &system,
                    boss_policy_client::Action::Create,
                    boss_policy_client::Resource::job()
                )
                .await
                .unwrap()
                .is_allowed(),
            "precondition: the shipped policy refuses role `system` an open"
        );

        let api = Arc::new(PolicedJobsApi::default());
        let h = JobsSpawn::new(serve_policed(api.clone()).await);
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "spawn-subjob-on-delegate-subjob-step-ready".into(),
            triggering_event_id: "evt-ready-1".into(),
            triggering_topic: "step.ready.delegate-subjob".into(),
            event_payload: json!({ "job_id": "parent-job-1", "step_id": "parent-step-1" }),
        };
        let args = [
            ("kind".to_string(), Value::String("approval".into())),
            ("subject_kind".to_string(), Value::String("job".into())),
            ("subject".to_string(), Value::String("parent-job-1".into())),
            (
                "parent_step_id".to_string(),
                Value::String("parent-step-1".into()),
            ),
        ];

        h.invoke(&args, &ctx)
            .await
            .expect("the policy lets the dispatcher link the child to its parent step");
        assert_eq!(
            api.opened_as.lock().unwrap().clone(),
            vec!["rule:spawn-subjob-on-delegate-subjob-step-ready".to_string()],
            "the child is opened once, signed as the rule that fired"
        );
        assert_eq!(
            api.linked_as.lock().unwrap().clone(),
            vec!["rule:spawn-subjob-on-delegate-subjob-step-ready".to_string()],
            "the link is written once, and the audit actor is still the rule that fired"
        );
    }

    #[test]
    fn a_child_id_is_derived_from_its_parent_step_alone() {
        // The key is the STEP, not the delivery: a redelivery carries
        // the same event id, but so would nothing else that re-announces
        // the step, and one delegate-subjob step owns one child.
        let a = delegated_child_id("parent-step-1");
        assert_eq!(a, "b6f2ea1c-6daa-53df-8c20-f440abd1b54a");
        assert_eq!(a, delegated_child_id("parent-step-1"));
        assert_ne!(a, delegated_child_id("parent-step-2"));
        assert!(
            uuid::Uuid::parse_str(&a).is_ok(),
            "a job id is a uuid on the wire: {a}"
        );
    }

    #[tokio::test]
    async fn a_list_is_not_accepted_where_a_string_is_required() {
        // `kind` names a workflow. A list there is an authoring
        // mistake, and the handler must say so rather than stringify
        // it — `arg_string` already refuses every non-string, and this
        // pins that the new variant did not open a hole in it.
        let h = JobsSpawn::new("http://127.0.0.1:1");
        let ctx = InvocationContext {
            event_timestamp: None,
            rule_name: "test".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "x".into(),
            event_payload: serde_json::json!({}),
        };
        let res = h
            .invoke(
                &[
                    ("kind".to_string(), Value::List(vec![Value::Int(1)])),
                    ("subject_kind".to_string(), Value::String("vendor".into())),
                    ("subject".to_string(), Value::String("vnd-1".into())),
                ],
                &ctx,
            )
            .await;
        assert!(matches!(res, Err(HandlerError::BadArgType { .. })));
    }

    /// A jobs API that answers every create with one scripted reply and
    /// records the query string each create was sent with.
    async fn serve_scripted(
        status: axum::http::StatusCode,
        reply: serde_json::Value,
    ) -> (String, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = seen.clone();
        let app = axum::Router::new().route(
            "/api/jobs",
            axum::routing::post(move |uri: axum::http::Uri| {
                let capture = capture.clone();
                let reply = reply.clone();
                async move {
                    capture.lock().unwrap().push(uri.query().map(str::to_owned));
                    (status, axum::Json(reply))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    fn fenced_args(fence: Value) -> Vec<(String, Value)> {
        vec![
            (
                "kind".to_string(),
                Value::String("publish-to-github".into()),
            ),
            ("subject_kind".to_string(), Value::String("custom".into())),
            ("subject".to_string(), Value::String("github-mirror".into())),
            (boss_jobs::open_subject::SPAWN_ARG.to_string(), fence),
        ]
    }

    fn clock_ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "publish-to-github-daily".into(),
            triggering_event_id: "evt-1".into(),
            triggering_topic: "schedule".into(),
            event_payload: serde_json::json!({}),
        }
    }

    /// Backlog 66304b06: a rule passing `if_no_open_subject = true`
    /// asks the create route for the fence, and an occupied subject is
    /// the firing SUPPRESSED (Ok, nothing to redeliver), as the `when`
    /// guard would have suppressed it.
    #[tokio::test]
    async fn a_fenced_spawn_asks_for_the_fence_and_an_occupied_subject_is_suppressed() {
        let (base, seen) = serve_scripted(
            axum::http::StatusCode::CONFLICT,
            json!({"code": boss_jobs::open_subject::OCCUPIED, "open": ["held"]}),
        )
        .await;
        JobsSpawn::new(base)
            .invoke(&fenced_args(Value::Bool(true)), &clock_ctx())
            .await
            .expect("an occupied subject suppresses the firing");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [Some(format!(
                "{}=true",
                boss_jobs::open_subject::QUERY_PARAM
            ))]
        );
    }

    /// Any OTHER 409 stays an error: only the fence's own code is a
    /// suppression.
    #[tokio::test]
    async fn another_conflict_is_still_an_error() {
        let (base, _) =
            serve_scripted(axum::http::StatusCode::CONFLICT, json!({"error": "other"})).await;
        let res = JobsSpawn::new(base)
            .invoke(&fenced_args(Value::Bool(true)), &clock_ctx())
            .await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))), "{res:?}");
    }

    /// An older jobs API ignores the query parameter and admits
    /// unfenced; the 201 then lacks `admission`, and that is said.
    #[tokio::test]
    async fn an_unfenced_admission_is_not_counted_as_the_fence() {
        let (base, _) =
            serve_scripted(axum::http::StatusCode::CREATED, json!({"id": "minted"})).await;
        let res = JobsSpawn::new(base)
            .invoke(&fenced_args(Value::Bool(true)), &clock_ctx())
            .await;
        assert!(matches!(res, Err(HandlerError::Permanent(_))), "{res:?}");
        let (base, _) = serve_scripted(
            axum::http::StatusCode::CREATED,
            json!({"id": "minted", "admission": boss_jobs::open_subject::ADMITTED}),
        )
        .await;
        JobsSpawn::new(base)
            .invoke(&fenced_args(Value::Bool(true)), &clock_ctx())
            .await
            .expect("a fenced admission");
    }

    /// Unasked, the create goes out as it always has, and a fence arg
    /// that is not a bool is an authoring mistake, refused.
    #[tokio::test]
    async fn an_unfenced_spawn_sends_no_query_and_a_wrong_fence_type_is_refused() {
        let (base, seen) =
            serve_scripted(axum::http::StatusCode::CREATED, json!({"id": "minted"})).await;
        JobsSpawn::new(base.clone())
            .invoke(&fenced_args(Value::Bool(false)), &clock_ctx())
            .await
            .expect("unfenced");
        assert_eq!(seen.lock().unwrap().as_slice(), [None]);
        let res = JobsSpawn::new(base)
            .invoke(&fenced_args(Value::String("true".into())), &clock_ctx())
            .await;
        assert!(
            matches!(res, Err(HandlerError::BadArgType { .. })),
            "{res:?}"
        );
    }
}
