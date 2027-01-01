//! `jobs.clear_waiting` — a closed Job wakes its waiters (e9291570).
//!
//! Fires on `jobs.job.closed` (flat payload: the closing Job's `id`).
//! Waiters declared their block by writing `metadata.waiting_on` (the
//! `('*', 'waiting_on')` job edge, migration 110); this handler finds
//! them with the jobs API's `?waiting_on=` filter — prefix-aware, so
//! a waiter that wrote an 8-char prefix still wakes — reading every page
//! of it, and clears the key on each. The clear goes through the job's
//! conditional door, `POST /api/jobs/{id}/metadata/conditional` (review
//! 9a79128e; it was the plain merge door, 9e7000f6, and before that a
//! whole-row PUT from the listing's copy), landing only on the block the
//! listing showed, and that door re-evaluates metadata-gated steps as the
//! PUT does (aa9980c8), so a step whose `ready_when` references
//! `job.metadata.waiting_on` becomes ready in the same write. Clearing writes `""` rather than
//! deleting the key: the edge guard resolves the empty string
//! trivially, and boards read "" as no wait.
//!
//! Idempotent by construction: re-delivery finds no remaining waiters
//! (the filter matches only jobs still carrying the value) and no-ops.
//!
//! A STEP WAKES ITS OWN WAITERS (backlog e6416efa). `boss block <item>
//! --on <job>:<step>` names one step of the blocker in
//! `waiting_on_step` (`boss_jobs::block`); the rule
//! `jobs-clear-waiting-on-step` fires this handler on `step.done.*`,
//! whose payload carries the step's `spec_slug`, and it clears only the
//! waiters that named that slug. Every clear leaves `waiting_on_cleared` saying what
//! the block was and why it ended.

use super::common::{dispatcher_actor_header, dispatcher_reader_header, sim_origin_value};
use async_trait::async_trait;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_jobs::{block, car, conditional_metadata::Command, item_bundle};
use std::collections::HashSet;
use std::sync::Arc;

pub struct JobsClearWaiting {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsClearWaiting {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: crate::handlers::common::api_client(),
            jobs_base: jobs_base.into(),
        })
    }

    /// Construct with a custom reqwest client (tests point it at a
    /// local server).
    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
        })
    }
}

#[async_trait]
impl Handler for JobsClearWaiting {
    fn name(&self) -> &'static str {
        "jobs.clear_waiting"
    }

    async fn invoke(
        &self,
        _args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        // The close ends every block on the packet. A step completion
        // ends only blocks on that step. Use the topic so a malformed
        // completion cannot acquire the broader effect of a close.
        let payload = &ctx.event_payload;
        let (blocker, completed_step) = match ctx.triggering_topic.as_str() {
            boss_jobs::events::JOB_CLOSED => (payload.get("id"), None),
            topic if topic.starts_with("step.done.") => {
                let Some(step_id) = payload
                    .get("step_id")
                    .and_then(|v| v.as_str())
                    .filter(|id| !id.is_empty())
                else {
                    return Ok(());
                };
                (payload.get("job_id"), Some(step_id))
            }
            _ => return Ok(()),
        };
        let Some(blocker_id) = blocker.and_then(|v| v.as_str()).filter(|id| !id.is_empty()) else {
            // Malformed payload: nothing to retry into existence.
            return Ok(());
        };

        let base = self.jobs_base.trim_end_matches('/');
        let job8: String = blocker_id.chars().take(8).collect();
        let by = format!("rule:{}", ctx.rule_name);
        let at = ctx.event_timestamp.map(|t| t.to_rfc3339());
        // The completion names its slug; a payload that does not (an
        // older publisher) is answered from the blocker, once.
        let mut slug: Option<String> = payload
            .get("spec_slug")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // Each waiter is written at most once per block it was listed
        // with: a waiter the door refused as moved is not tried again
        // unless a later listing shows it carrying a different block.
        let mut tried: HashSet<String> = HashSet::new();
        let mut bundle_close = None;
        let bundle_wait = |metadata: &serde_json::Value| {
            completed_step.is_none()
                && block::waits_on(metadata) == Some(blocker_id)
                && block::waits_on_step(metadata).is_none()
                && item_bundle::bundled_into(metadata) == Some(blocker_id)
        };

        // EVERY PAGE, AND AGAIN UNTIL NOTHING IS LEFT (review 9a79128e,
        // finding 3). This read one page of 100 and filtered it for the
        // slug, so a waiter past that page was never woken, and the
        // completion is the only event that would ever wake it. The
        // shared walk reads every page on the listing's `total`; a pass
        // that writes is followed by another, because a waiter another
        // writer moved out of the filter between two pages shifts the
        // offsets under the walk and can hide one behind it. A pass that
        // finds nothing new ends the firing.
        for _ in 0..MAX_PASSES {
            let waiters = self.waiters(base, blocker_id, &ctx.rule_name).await?;
            let (woken, why): (Vec<serde_json::Value>, String) = match completed_step {
                None => (waiters, format!("{job8} closed")),
                Some(step_id) => {
                    // Only a step-level waiter can be woken by a step;
                    // with none, the blocker is never read (most
                    // completions).
                    if !waiters
                        .iter()
                        .any(|w| block::waits_on_step(&metadata_of(w)).is_some())
                    {
                        return Ok(());
                    }
                    let s = match &slug {
                        Some(s) => s.clone(),
                        None => {
                            let s = self.completed_slug(base, blocker_id, step_id).await?;
                            slug = Some(s.clone());
                            s
                        }
                    };
                    let woken = waiters
                        .into_iter()
                        .filter(|w| block::woken_by_step(&metadata_of(w), &s))
                        .collect();
                    (woken, format!("{job8}:{s} completed"))
                }
            };
            let todo: Vec<(String, serde_json::Value)> = woken
                .iter()
                .filter_map(|w| {
                    let id = w.get("id").and_then(|v| v.as_str())?;
                    let md = metadata_of(w);
                    let listed = serde_json::to_string(&block::as_read(&md)).ok()?;
                    tried
                        .insert(format!("{id} {listed}"))
                        .then(|| (id.to_string(), md))
                })
                .collect();
            if todo.is_empty() {
                return Ok(());
            }
            // The usual wake needs only its indexed waiter listing. A
            // close with a possible bundle member reads the parent once.
            if bundle_close.is_none() && todo.iter().any(|(_, md)| bundle_wait(md)) {
                bundle_close = Some(
                    self.bundle_close(base, blocker_id, at.is_some(), &ctx.rule_name)
                        .await,
                );
            }
            for (id, md) in todo {
                let is_bundle_wait = bundle_wait(&md);
                if let (Some(source), Some(instant)) = (
                    bundle_close
                        .as_ref()
                        .and_then(|close| close.as_ref().ok())
                        .filter(|_| is_bundle_wait)
                        .and_then(|close| close.explicit_leaves.as_ref()),
                    ctx.event_timestamp,
                ) && let Some((member_id, reason)) =
                    source.leaves.iter().find(|(member_id, _)| member_id == &id)
                {
                    let current = super::common::get_row(
                        &self.client,
                        &format!("{base}/api/jobs/{member_id}"),
                        &ctx.rule_name,
                    )
                    .await?;
                    if current["id"] != id {
                        return Err(HandlerError::Downstream(
                            "the bundle member read returned a different packet".into(),
                        ));
                    }
                    let current_md = &current["metadata"];
                    if current["status"] != "open"
                        || block::as_read(current_md) != block::as_read(&md)
                        || item_bundle::bundled_into(current_md) != Some(blocker_id)
                    {
                        continue;
                    }
                    if current.get("partition") == source.parent.get("partition") {
                        let member: boss_core::job::Job =
                            serde_json::from_value(current).map_err(|error| {
                                HandlerError::Downstream(format!(
                                    "bundle member unreadable: {error}"
                                ))
                            })?;
                        match item_bundle::plan_bundle_left(
                            &member,
                            &source.parent,
                            &source.car,
                            (member.id, reason),
                            &by,
                            instant,
                            uuid::Uuid::new_v4(),
                        ) {
                            Ok(Some(mut command)) => {
                                neutralize_legacy_bundle_why(&mut command.patch, blocker_id);
                                self.write_clear(
                                    base,
                                    &id,
                                    &member.metadata,
                                    command,
                                    &ctx.rule_name,
                                )
                                .await?;
                                continue;
                            }
                            Ok(None) => continue,
                            Err(error) => {
                                tracing::warn!(member = %id, %error, "explicit bundle leave could not be recorded");
                            }
                        }
                    }
                }
                let (note, marker) = match bundle_close.as_ref().filter(|_| is_bundle_wait) {
                    Some(Ok(close)) if close.members.contains(&id) => {
                        let marker = match &close.unanswered {
                            Ok(ids) if ids.contains(&id) => Some((close.car, None)),
                            Ok(_) => None,
                            Err(reason) => Some((close.car, Some(*reason))),
                        };
                        (close.note.as_str(), marker)
                    }
                    Some(Err(reason)) => (why.as_str(), Some((None, Some(*reason)))),
                    _ => (why.as_str(), None),
                };
                let mut patch = block::clear_patch(&md, note, &by, at.as_deref());
                // Once the clear lands, an event replay cannot find this
                // wait. Keep an unread coverage result in the same write.
                if let Some((car, unverified)) = marker {
                    let mut evidence = serde_json::json!({
                        "parent": blocker_id, "car": car, "at": at
                    });
                    if let Some(reason) = unverified {
                        evidence["coverage"] = serde_json::json!("unverified");
                        evidence["why"] = serde_json::json!(reason);
                    }
                    patch[item_bundle::PARENT_CLOSED_UNANSWERED] = evidence;
                }
                if is_bundle_wait && let Some(fields) = patch.as_object_mut() {
                    neutralize_legacy_bundle_why(fields, blocker_id);
                }
                self.clear(base, &id, &md, patch, &ctx.rule_name).await?;
            }
        }
        Err(HandlerError::Downstream(format!(
            "waiters on {job8} were still listed as woken after {MAX_PASSES} passes; every \
             clear so far landed or was judged moved, and a redelivery reads the rest afresh"
        )))
    }
}

/// How many listings one firing reads before it hands the rest to a
/// redelivery. The second pass normally finds nothing and ends it.
const MAX_PASSES: usize = 3;

fn metadata_of(w: &serde_json::Value) -> serde_json::Value {
    w.get("metadata")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Object(Default::default()))
}

fn neutralize_legacy_bundle_why(
    patch: &mut serde_json::Map<String, serde_json::Value>,
    parent: &str,
) {
    let Some(receipt) = patch.get_mut(block::WAITING_ON_CLEARED) else {
        return;
    };
    let old_why = &mut receipt["blocked_why"];
    let legacy = item_bundle::block_why(parent, "");
    if let Some(bundle_why) = old_why.as_str().and_then(|s| s.strip_prefix(&legacy)) {
        *old_why =
            serde_json::Value::String(format!("waiting on the linked parent — {bundle_why}"));
    }
}

fn bundle_answers(value: Option<&serde_json::Value>) -> Option<Vec<&str>> {
    match value {
        Some(value) => value
            .as_array()?
            .iter()
            .map(serde_json::Value::as_str)
            .collect(),
        None => Some(Vec::new()),
    }
}

struct BundleClosure {
    members: Vec<String>,
    note: String,
    car: Option<uuid::Uuid>,
    unanswered: Result<HashSet<String>, &'static str>,
    explicit_leaves: Option<BundleLeaveSource>,
}

struct BundleLeaveSource {
    parent: serde_json::Value,
    car: serde_json::Value,
    leaves: Vec<(String, String)>,
}

impl JobsClearWaiting {
    /// Read the approved member list and the closing car independently.
    /// The parent's arrival receipt identifies its car. A bundle or a
    /// car's prose alone says nothing about any member's delivery.
    async fn bundle_close(
        &self,
        base: &str,
        parent_id: &str,
        has_timestamp: bool,
        rule_name: &str,
    ) -> Result<BundleClosure, &'static str> {
        const APPROVAL_UNVERIFIED: &str = "parent approval could not be verified";
        let parent = super::common::get_row(
            &self.client,
            &format!("{base}/api/jobs/{parent_id}"),
            rule_name,
        )
        .await
        .map_err(|error| {
            tracing::warn!(parent = parent_id, %error, "bundle approval could not be read during the wake");
            APPROVAL_UNVERIFIED
        })?;
        if parent["id"] != parent_id
            || parent["kind"] != "backlog-item"
            || parent["status"] != "closed"
        {
            return Err(APPROVAL_UNVERIFIED);
        }
        let members = parent["metadata"][item_bundle::BUNDLE]["members"]
            .as_array()
            .filter(|ids| !ids.is_empty() && ids.len() <= item_bundle::MAX_MEMBERS)
            .and_then(|ids| {
                ids.iter()
                    .map(|id| {
                        id.as_str()
                            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
                            .map(str::to_owned)
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or(APPROVAL_UNVERIFIED)?;

        const ARRIVAL_RULE: &str = "complete-feedback-branch-on-car-merged";
        let completed_by = format!("automation:rule:{ARRIVAL_RULE}");
        let build = car::find_step(&parent, "build", "Build the change");
        let arrival_stamp = build.and_then(|step| step.pointer("/metadata/arrived_from"));
        let arrival = build
            .filter(|step| step["status"] == "completed" && step["completed_by"] == completed_by)
            .map(|step| &step["metadata"]["arrived_from"])
            .filter(|arrival| arrival["by_rule"] == ARRIVAL_RULE && arrival["outcome"] == "merged");
        let mut closure =
            format!("Bundle parent {parent_id} closed. Its closing car is unverified.");
        let mut closing_car = None;
        let mut explicit_leaves = None;
        if let Some(car_id) = arrival
            .and_then(|arrival| arrival["car"].as_str())
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
        {
            let car = super::common::get_row(
                &self.client,
                &format!("{base}/api/jobs/{car_id}"),
                rule_name,
            )
            .await;
            let car = match car {
                Ok(car) => car,
                Err(error) => {
                    tracing::warn!(parent = parent_id, %car_id, %error, "closing car could not be read during the wake");
                    serde_json::Value::Null
                }
            };
            let md = &car["metadata"];
            let names_parent = md[car::BACKLOG_ITEM] == parent_id
                || md[car::ALSO_ANSWERS]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|id| id == parent_id));
            if car["id"] == car_id.to_string()
                && car["kind"] == "ship-a-change"
                && car["status"] == "closed"
                && md["outcome"] == "merged"
                && names_parent
            {
                closure = format!(
                    "Bundle parent {parent_id} closed. Its build recorded merged car {car_id}."
                );
                closing_car = Some(car_id);
                if has_timestamp {
                    explicit_leaves = self
                        .frozen_bundle_leaves(base, &parent, car, rule_name)
                        .await;
                }
            }
        }
        // A manual close can lack any arrival stamp. A claimed arrival
        // that cannot be verified is different: its car remains unknown.
        let manual_close = parent["steps"].is_array() && arrival_stamp.is_none();
        if manual_close {
            closure = format!("Bundle parent {parent_id} closed without a recorded car.");
        }
        let unanswered = if !has_timestamp {
            Err("parent close event has no timestamp")
        } else if !manual_close && closing_car.is_none() {
            Err("parent closing car could not be verified")
        } else {
            self.unanswered_bundle_members(base, &members, rule_name)
                .await
                .map_err(|error| {
                    tracing::warn!(parent = parent_id, %error, "bundle member coverage is unknown; only the wait is cleared");
                    "delivery car listing could not be verified"
                })
        };
        Ok(BundleClosure {
            members,
            note: format!("{closure} The member's own car edges determine its delivery."),
            car: closing_car,
            unanswered,
            explicit_leaves,
        })
    }

    /// The car's exact boarding receipt locates an immutable gate submission.
    /// A park copy alone cannot establish the car's leave declaration.
    async fn frozen_bundle_leaves(
        &self,
        base: &str,
        parent: &serde_json::Value,
        car_row: serde_json::Value,
        rule_name: &str,
    ) -> Option<BundleLeaveSource> {
        use boss_jobs::{gate_reservation, protocol_scope};

        let parent_id = parent["id"].as_str()?;
        let partition = parent.get("partition")?;
        let metadata = &car_row["metadata"];
        let leaves = metadata.get(item_bundle::BUNDLE_LEAVES)?;
        let declarations = item_bundle::leave_pairs(leaves).ok()?;
        if declarations.is_empty()
            || car_row.get("partition") != Some(partition)
            || !item_bundle::approval_complete(&parent["metadata"])
        {
            return None;
        }
        let head = metadata["boarded_head"].as_str()?;
        let locator = metadata.get(protocol_scope::SOURCE)?;
        let gate_id: uuid::Uuid = locator["gate_run"].as_str()?.parse().ok()?;
        let receipt = car::select_receipt(&car_row)?;
        if locator["head"] != head || receipt["head"] != head || receipt["verdict"] != "green" {
            return None;
        }
        let gate = match super::common::get_row(
            &self.client,
            &format!("{base}/api/jobs/{gate_id}"),
            rule_name,
        )
        .await
        {
            Ok(gate) => gate,
            Err(error) => {
                tracing::warn!(%gate_id, %error, "frozen bundle declaration could not be read");
                return None;
            }
        };
        let verdict = car::find_step(&gate, "record-verdict", "Record verdict")?;
        let gate_metadata = &gate["metadata"];
        let submission = gate_reservation::submission(gate_metadata).ok()??;
        let frozen = gate_reservation::source_metadata(gate_metadata).ok()?;
        let answers = bundle_answers(metadata.get(car::ALSO_ANSWERS))?;
        if gate["id"] != gate_id.to_string()
            || gate["kind"] != "gate-run"
            || gate["status"] != "closed"
            || gate.get("partition") != Some(partition)
            || verdict["status"] != "completed"
            || verdict["metadata"]["verdict"] != "green"
            || car::select_receipt(&gate).as_ref() != Some(&receipt)
            || submission.intent.packet != gate_id.to_string()
            || submission.intent.head != head
            || locator["submission_command"] != submission.command.to_string()
            || frozen.get("branch")?.as_str()? != metadata.get("branch")?.as_str()?
            || frozen.get(item_bundle::PARK_BUNDLE_LEAVES) != Some(leaves)
            || frozen.get(car::PARK_BACKLOG_ITEM) != metadata.get(car::BACKLOG_ITEM)
            || bundle_answers(frozen.get(car::PARK_ALSO_ANSWERS))? != answers
        {
            return None;
        }
        let closes = metadata
            .get(car::BACKLOG_ITEM)
            .and_then(serde_json::Value::as_str)
            .into_iter()
            .chain(answers)
            .collect::<Vec<_>>();
        let mut placed = vec![false; declarations.len()];
        item_bundle::closing_parent_coverage(
            parent_id,
            &parent["metadata"],
            &closes,
            &declarations,
            &mut placed,
        )
        .ok()?;
        let leaves: Vec<_> = declarations
            .into_iter()
            .zip(placed)
            .filter_map(|(leave, belongs)| belongs.then_some(leave))
            .collect();
        (!leaves.is_empty()).then(|| BundleLeaveSource {
            parent: parent.clone(),
            car: car_row,
            leaves,
        })
    }

    /// The primary delivery edge has an exact filter. The list edge has
    /// only a presence filter, so read its bounded projection once per
    /// bundle. A truncated or unreadable listing establishes no absence.
    async fn unanswered_bundle_members(
        &self,
        base: &str,
        members: &[String],
        rule_name: &str,
    ) -> Result<HashSet<String>, HandlerError> {
        let secondary = self
            .delivery_cars(base, ("metadata_has", car::ALSO_ANSWERS), rule_name)
            .await?;
        let mut answered = HashSet::new();
        for car in &secondary {
            let links = car["metadata"][car::ALSO_ANSWERS]
                .as_array()
                .filter(|links| links.iter().all(serde_json::Value::is_string))
                .ok_or_else(|| {
                    HandlerError::Downstream("car listing has an invalid also_answers edge".into())
                })?;
            if car::is_landed(car) {
                answered.extend(links.iter().filter_map(serde_json::Value::as_str));
            }
        }
        let primary = futures::future::try_join_all(
            members
                .iter()
                .filter(|id| !answered.contains(id.as_str()))
                .map(|id| async move {
                    let filter = serde_json::json!({ car::BACKLOG_ITEM: id }).to_string();
                    let cars = self
                        .delivery_cars(base, ("metadata", &filter), rule_name)
                        .await?;
                    if cars
                        .iter()
                        .any(|car| car["metadata"][car::BACKLOG_ITEM] != id.as_str())
                    {
                        return Err(HandlerError::Downstream(
                            "car listing did not honor the backlog_item filter".into(),
                        ));
                    }
                    Ok((id, cars.iter().any(car::is_landed)))
                }),
        )
        .await?;
        Ok(primary
            .into_iter()
            .filter(|(_, landed)| !landed)
            .map(|(id, _)| id.clone())
            .collect())
    }

    async fn delivery_cars(
        &self,
        base: &str,
        filter: (&str, &str),
        rule_name: &str,
    ) -> Result<Vec<serde_json::Value>, HandlerError> {
        const PAGE: usize = 200;
        const MAX_ROWS: usize = 1_000;
        let limit = PAGE.to_string();
        let picks = [
            car::BACKLOG_ITEM,
            car::ALSO_ANSWERS,
            "merged",
            "outcome",
            boss_jobs::car_unland::UNLANDED_MARKER,
            boss_jobs::car_supersede::SUPERSEDED_MARKER,
        ]
        .join(",");
        let mut cars = Vec::new();
        let mut ids = HashSet::new();
        let mut expected_total = None;
        loop {
            let offset = cars.len();
            let url = reqwest::Url::parse_with_params(
                &format!("{base}/api/jobs"),
                [
                    ("kind", "ship-a-change"),
                    filter,
                    ("limit", &limit),
                    ("pick", &picks),
                    ("offset", &offset.to_string()),
                ],
            )
            .map_err(|error| {
                HandlerError::Downstream(format!("invalid bundle coverage read URL: {error}"))
            })?;
            let mut body = super::common::get_json(&self.client, url.as_str(), rule_name).await?;
            let total = body["total"]
                .as_u64()
                .and_then(|total| usize::try_from(total).ok());
            let rows = body["data"]
                .as_array_mut()
                .filter(|rows| {
                    total.is_some_and(|total| {
                        total <= MAX_ROWS
                            && expected_total.is_none_or(|expected| expected == total)
                            && total
                                .checked_sub(offset)
                                .map(|remaining| remaining.min(PAGE))
                                == Some(rows.len())
                    })
                })
                .ok_or_else(|| {
                    HandlerError::Downstream(format!(
                        "GET {url}: car coverage listing incomplete (total {total:?})"
                    ))
                })?;
            expected_total = total;
            for row in rows {
                let valid = row["kind"] == "ship-a-change"
                    && matches!(
                        row["status"].as_str(),
                        Some("open" | "closed" | "cancelled" | "draft")
                    )
                    && row["id"].as_str().is_some_and(|id| {
                        uuid::Uuid::parse_str(id).is_ok() && ids.insert(id.to_owned())
                    })
                    && row["picked"].is_object();
                if !valid {
                    return Err(HandlerError::Downstream(format!(
                        "GET {url}: car coverage row is invalid or repeated"
                    )));
                }
                let metadata = row["picked"].take();
                // Keep only the standing and delivery edges that this
                // read judged. Slim step rows are still large.
                cars.push(serde_json::json!({"status": row["status"], "metadata": metadata}));
            }
            if Some(cars.len()) == total {
                return Ok(cars);
            }
        }
    }

    /// Every open waiter on `blocker_id`, every page of it. A listing
    /// with no `data` array is NO ANSWER: read as zero waiters it ACKed
    /// the close, the one event that will ever wake them, and every
    /// waiter stayed blocked (backlog 37fc5837). The walk refuses it, and
    /// the refusal names this read.
    async fn waiters(
        &self,
        base: &str,
        blocker_id: &str,
        rule_name: &str,
    ) -> Result<Vec<serde_json::Value>, HandlerError> {
        super::common::jobs_where_slim(
            &self.client,
            base,
            &format!("waiting_on={blocker_id}&status=open"),
            rule_name,
        )
        .await
        .map_err(|e| match e {
            HandlerError::Downstream(why) => HandlerError::Downstream(format!(
                "the waiter read (GET /api/jobs?waiting_on=): {why}"
            )),
            other => other,
        })
    }

    /// End ONE waiter's block, as the listing showed it, through the
    /// job's conditional door (review 9a79128e, finding 2): the edge to
    /// `""`, the companions removed, and what it was and why it ended
    /// kept beside it (e6416efa), landing only while the waiter is open
    /// and its block still reads as listed. This was a plain merge
    /// (9e7000f6, itself replacing a whole-row PUT), so a block that had
    /// REPLACED the listed one between the listing and the write was
    /// wiped by a wake that never judged it. A refusal is judged against
    /// the record, not its status: the waiter is read again, and only one
    /// that no longer carries the listed block (or is no longer open) is
    /// left as it stands. One still reading as listed is a refusal this
    /// handler does not understand, and it errs for a redelivery.
    async fn clear(
        &self,
        base: &str,
        id: &str,
        listed: &serde_json::Value,
        patch: serde_json::Value,
        rule_name: &str,
    ) -> Result<(), HandlerError> {
        let mut command = block::guarded(listed, patch, uuid::Uuid::new_v4());
        if command
            .patch
            .contains_key(item_bundle::PARENT_CLOSED_UNANSWERED)
        {
            for key in [
                item_bundle::BUNDLED_INTO,
                item_bundle::PARENT_CLOSED_UNANSWERED,
            ] {
                let value = listed.get(key);
                command.expected.insert(
                    key.to_string(),
                    boss_jobs::conditional_metadata::Expected {
                        present: value.is_some(),
                        value: value.cloned().unwrap_or_default(),
                    },
                );
            }
        }
        self.write_clear(base, id, listed, command, rule_name).await
    }

    async fn write_clear(
        &self,
        base: &str,
        id: &str,
        listed: &serde_json::Value,
        command: Command,
        rule_name: &str,
    ) -> Result<(), HandlerError> {
        let url = format!("{base}/api/jobs/{id}/metadata/conditional");
        let resp = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .header("x-boss-user", dispatcher_actor_header(rule_name))
            .header("x-sim-origin", sim_origin_value())
            .json(&command)
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("POST {url}: {e}")))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::CONFLICT {
            let now =
                super::common::get_row(&self.client, &format!("{base}/api/jobs/{id}"), rule_name)
                    .await?;
            let open = now.get("status").and_then(|v| v.as_str()) == Some("open");
            if !open || block::as_read(&metadata_of(&now)) != block::as_read(listed) {
                return Ok(());
            }
        }
        Err(HandlerError::Downstream(format!(
            "POST {url} returned {status}: {body}"
        )))
    }
    /// The slug of the step that completed, read off the blocker. The
    /// completion marker carries only ids, and a block names the step by
    /// slug — the word an operator types. A step the read does not hold
    /// is NO ANSWER: guessing would wake the wrong waiters or none, so
    /// it refuses for redelivery.
    async fn completed_slug(
        &self,
        base: &str,
        blocker_id: &str,
        step_id: &str,
    ) -> Result<String, HandlerError> {
        let url = format!("{base}/api/jobs/{blocker_id}");
        let resp = self
            .client
            .get(&url)
            .header("x-boss-user", dispatcher_reader_header())
            .header("x-sim-origin", sim_origin_value())
            .send()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url}: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(HandlerError::Downstream(format!(
                "GET {url} returned {status}: {body}"
            )));
        }
        let job: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| HandlerError::Downstream(format!("GET {url} response not JSON: {e}")))?;
        // A body that is not a job is a bad answer (backlog 602640e1).
        let job = super::common::row_or_refuse(job, &format!("GET {url}"))
            .map_err(HandlerError::Downstream)?;
        job.get("steps")
            .and_then(|s| s.as_array())
            .into_iter()
            .flatten()
            .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(step_id))
            .and_then(|s| s.get("spec_slug").and_then(|v| v.as_str()))
            .filter(|slug| !slug.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                HandlerError::Downstream(format!(
                    "the blocker read (GET {url}) holds no step {step_id} with a slug — \
                     cannot tell which step-level waiters it wakes"
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx(payload: serde_json::Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "jobs-clear-waiting-on".into(),
            triggering_event_id: "evt-close-1".into(),
            triggering_topic: "jobs.job.closed".into(),
            event_payload: payload,
        }
    }

    #[tokio::test]
    async fn noop_when_close_payload_missing_id() {
        let h = JobsClearWaiting::new("http://127.0.0.1:1");
        // No id → no-op Ok, NOT a downstream error: there is nothing
        // a redelivery could find, so erroring would retry forever.
        let res = h
            .invoke(&[], &ctx(json!({ "closed_on": "2026-08-10" })))
            .await;
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn unreachable_api_is_a_downstream_error_for_redelivery() {
        let h = JobsClearWaiting::new("http://127.0.0.1:1");
        let res = h.invoke(&[], &ctx(json!({ "id": "j-1" }))).await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))));
    }

    /// A waiter read with no `data` array is no answer (backlog
    /// 37fc5837). Read as zero waiters it acked the close, and the
    /// close is the only event that will ever wake them — so every
    /// waiter stayed blocked, silently. Refusing redelivers instead.
    #[tokio::test]
    async fn a_waiter_read_with_no_data_array_refuses_by_name() {
        use crate::handlers::listing_stub::{assert_refused_by_name, no_data_array, serve};
        let stub = serve(vec![("/api/jobs?waiting_on=j-1", no_data_array())]).await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &ctx(json!({ "id": "j-1" }))).await;
        assert_refused_by_name(res, "the waiter read");
    }

    /// THE CLEAR MERGES ONE KEY, NEVER THE ROW (backlog 9e7000f6). The
    /// wake PUT the whole job back — the copy the waiter LISTING held,
    /// with `waiting_on` set to "" — and the job PUT replaces what it is
    /// sent, so anything written to the waiter between the listing and
    /// the PUT (a metadata key, a status) was reverted to the listing's
    /// copy. The stub refuses that write as the stale-copy it is
    /// ([`listing_stub::whole_job_row_put`]); the clear now goes through
    /// the job merge door, which runs the same wake of metadata-gated
    /// steps as the PUT did.
    #[tokio::test]
    async fn the_clear_merges_waiting_on_through_the_job_merge_door() {
        use crate::handlers::listing_stub::serve;
        let stub = serve(vec![(
            "/api/jobs?waiting_on=j-1",
            json!({ "data": [{
                "id": "w-1", "status": "open",
                "metadata": { "waiting_on": "j-1", "note": "as the listing read it" },
            }], "total": 1 }),
        )])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &ctx(json!({ "id": "j-1" }))).await;
        assert!(res.is_ok(), "{res:?}; writes {:?}", stub.writes());
        assert_eq!(
            clears(&stub),
            vec![(
                "POST /api/jobs/w-1/metadata/conditional".to_string(),
                cleared(json!({ "waiting_on": "j-1" }), "j-1 closed")
            )]
        );
    }

    use boss_jobs::block;

    const BLOCKER: &str = "35f828cf-0000-4000-8000-000000000001";

    #[tokio::test]
    async fn a_bundle_parent_close_records_its_car_without_claiming_member_delivery() {
        use crate::handlers::listing_stub::serve;

        const MEMBER: &str = "65d083da-0000-4000-8000-000000000001";
        const CAR: &str = "98c4dd89-0000-4000-8000-000000000001";
        const ARRIVAL_RULE: &str = "complete-feedback-branch-on-car-merged";
        let mut member = waiter(MEMBER, None);
        member["metadata"]["bundled_into"] = json!(BLOCKER);
        member["metadata"]["waiting_on_why"] =
            json!("bundled into 35f828cf (boss bundle): built and closed with it — shared work");
        let ordinary = waiter("ordinary", None);
        let mut nonmember = waiter("not-approved", None);
        nonmember["metadata"]["bundled_into"] = json!(BLOCKER);
        let parent = json!({
            "id": BLOCKER, "kind": "backlog-item", "status": "closed",
            "metadata": {"bundle": boss_jobs::item_bundle::record(
                &[MEMBER.to_string()], "shared work", "coordinator", "2026-12-02T00:20:33Z"
            )},
            "steps": [{"spec_slug": "build", "status": "completed",
                "completed_by": format!("automation:rule:{ARRIVAL_RULE}"),
                "metadata": {"arrived_from": {
                    "by_rule": ARRIVAL_RULE, "car": CAR, "outcome": "merged"
                }}
            }],
        });
        let car = json!({
            "id": CAR, "kind": "ship-a-change", "status": "closed",
            "metadata": {"outcome": "merged", "backlog_item": BLOCKER},
        });
        let stub = serve(vec![
            (
                "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
                json!({"data": [member, ordinary, nonmember], "total": 3}),
            ),
            ("/api/jobs/35f828cf-0000-4000-8000-000000000001", parent),
            ("/api/jobs/98c4dd89-0000-4000-8000-000000000001", car),
            ("/api/jobs?metadata_has=also_answers", json!({"data": [], "total": 0})),
            ("/api/jobs?metadata=%7B%22backlog_item%22%3A%2265d083da-0000-4000-8000-000000000001%22%7D",
                json!({"data": [], "total": 0})),
        ])
        .await;
        let handler = JobsClearWaiting::new(stub.base.clone());
        let mut close = ctx(json!({"id": BLOCKER}));
        close.event_timestamp = Some("2026-12-02T03:58:33Z".parse().unwrap());
        handler.invoke(&[], &close).await.unwrap();

        let writes = clears(&stub);
        assert_eq!(writes.len(), 3);
        let clear = &writes[0].1["patch"];
        assert_eq!(clear["waiting_on"], "");
        assert_eq!(
            clear["bundle_parent_closed_unanswered"],
            json!({"parent": BLOCKER, "car": CAR, "at": "2026-12-02T03:58:33+00:00"})
        );
        let receipt = &clear["waiting_on_cleared"];
        assert_eq!(receipt["job"], BLOCKER);
        assert_eq!(
            receipt["why"],
            format!(
                "Bundle parent {BLOCKER} closed. Its build recorded merged car {CAR}. The member's own car edges determine its delivery."
            )
        );
        assert_eq!(
            receipt["blocked_why"],
            "waiting on the linked parent — shared work"
        );
        for (_, ordinary_write) in &writes[1..] {
            assert!(
                ordinary_write["patch"]
                    .get("bundle_parent_closed_unanswered")
                    .is_none()
            );
            assert_eq!(
                ordinary_write["patch"]["waiting_on_cleared"]["why"],
                "35f828cf closed"
            );
        }
    }

    #[tokio::test]
    async fn a_closed_bundle_records_only_the_frozen_leave_in_the_guarded_wake() {
        use crate::handlers::listing_stub::{empty_listing, serve_sequence};
        use boss_jobs::gate_reservation::{LaunchIntent, Submission};

        const MEMBER: &str = "65d083da-0000-4000-8000-000000000001";
        const OTHER: &str = "65d083da-0000-4000-8000-000000000002";
        const CAR: &str = "98c4dd89-0000-4000-8000-000000000001";
        const GATE: &str = "bdd79f7f-0000-4000-8000-000000000001";
        const COMMAND: &str = "cb831d1a-0000-4000-8000-000000000001";
        const ARRIVAL_RULE: &str = "complete-feedback-branch-on-car-merged";
        const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let leaves = json!([{"member": MEMBER, "reason": "needs separate proof"}]);
        let receipt = json!({"head": HEAD, "verdict": "green"});
        for (matches_frozen_source, secondary_parent, moved) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, true, true),
        ] {
            let mut member = waiter(MEMBER, None);
            member["metadata"]["bundled_into"] = json!(BLOCKER);
            member["metadata"]["waiting_on_why"] =
                json!(item_bundle::block_why(BLOCKER, "shared work"));
            let mut current = member.clone();
            current.as_object_mut().unwrap().extend(
                json!({"kind": "backlog-item", "subject": {"subject_kind":"custom", "id":"fixture"},
                       "title": "A left member", "owner_id": "fixture", "priority": 200,
                       "opened_on": "2026-12-02", "tags": [], "partition": "real"})
                    .as_object().unwrap().clone(),
            );
            if moved {
                current["metadata"]["waiting_on"] = json!(OTHER);
            }
            let parent = json!({
                "id": BLOCKER, "kind": "backlog-item", "status": "closed",
                "partition": "real",
                "metadata": {"bundle": item_bundle::record(&[MEMBER.to_string()],
                    "shared work", "coordinator", "2026-12-02T00:20:33Z")},
                "steps": [{"spec_slug": "build", "status": "completed",
                    "completed_by": format!("automation:rule:{ARRIVAL_RULE}"),
                    "metadata": {"arrived_from": {
                        "by_rule": ARRIVAL_RULE, "car": CAR, "outcome": "merged"
                    }}
                }],
            });
            let primary = if secondary_parent { OTHER } else { BLOCKER };
            let answers = if secondary_parent {
                vec![BLOCKER]
            } else {
                vec![]
            };
            let car = json!({
                "id": CAR, "kind": "ship-a-change", "status": "closed", "partition": "real",
                "metadata": {"outcome": "merged", "backlog_item": primary, "also_answers": answers,
                    "branch":"fix/fixture", "boarded_head": HEAD, "merge_ref": "b0a7ded",
                    "bundle_leaves": leaves, "regate_receipt": receipt,
                    "authored_workflow_source": {"gate_run": GATE, "head": HEAD,
                                                  "submission_command": COMMAND}}
            });
            let frozen_leaves = if matches_frozen_source {
                leaves.clone()
            } else {
                json!([])
            };
            let envelope = serde_json::to_value(Submission {
                contract_version: 1,
                command: COMMAND.parse().unwrap(),
                submitted_by: "agent:fixture".into(),
                supervisor: "automation:fixture".into(),
                intent: LaunchIntent {
                    contract_version: 1,
                    packet: GATE.into(),
                    namespace: "fixture".into(),
                    name: "fixture".into(),
                    head: HEAD.into(),
                    mode: "full".into(),
                    transition_generation: None,
                    file_id: "fixture-file".into(),
                    sha256: "b".repeat(64),
                    size_bytes: 1,
                },
                source: json!({"branch": "fix/fixture", "sha": HEAD, "park_also_answers": answers,
                    "park_backlog_item": primary, "park_bundle_leaves": frozen_leaves})
                .as_object()
                .unwrap()
                .clone(),
            })
            .unwrap();
            let gate = json!({
                "id": GATE, "kind": "gate-run", "status": "closed", "partition": "real",
                "metadata": {"branch": "fix/fixture", "sha": HEAD,
                    "gate_submission": envelope,
                    "_immutable_metadata": {"gate_submission": envelope}},
                "steps": [{"spec_slug": "record-verdict", "status":"completed",
                           "metadata": {"verdict":"green", "receipt": receipt}}]
            });
            let stub = serve_sequence(vec![
                ("/api/jobs/35f828cf-0000-4000-8000-000000000001", parent),
                ("/api/jobs/98c4dd89-0000-4000-8000-000000000001", car),
                ("/api/jobs/bdd79f7f-0000-4000-8000-000000000001", gate),
                ("/api/jobs/65d083da-0000-4000-8000-000000000001", current),
                ("/api/jobs?metadata_has=also_answers", empty_listing()),
                ("/api/jobs?metadata=%7B%22backlog_item%22%3A%2265d083da-0000-4000-8000-000000000001%22%7D",
                    empty_listing()),
            ], vec![("/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001&status=open&full=false&limit=500&offset=0",
                     vec![json!({"data": [member], "total": 1}), empty_listing()])]).await;
            let handler = JobsClearWaiting::new(stub.base.clone());
            let mut close = ctx(json!({"id": BLOCKER}));
            close.event_timestamp = Some("2026-12-02T03:58:33Z".parse().unwrap());
            handler.invoke(&[], &close).await.unwrap();
            handler.invoke(&[], &close).await.unwrap();
            let writes = clears(&stub);
            if moved {
                assert!(writes.is_empty(), "a different wait was written");
                continue;
            }
            assert_eq!(writes.len(), 1);
            let write = &writes[0].1;
            assert_eq!(write["patch"]["waiting_on"], "");
            if matches_frozen_source {
                assert_eq!(
                    write["patch"]["bundle_left"],
                    json!({
                        "parent": BLOCKER, "car": CAR, "merge_ref": "b0a7ded",
                        "reason": "needs separate proof"
                    })
                );
                assert_eq!(write["expected"]["bundled_into"]["value"], BLOCKER);
                assert_eq!(write["expected"]["bundle_left"]["present"], false);
                assert!(
                    write["patch"]
                        .get("bundle_parent_closed_unanswered")
                        .is_none()
                );
            } else {
                assert!(write["patch"].get("bundle_left").is_none());
                assert_eq!(
                    write["patch"]["bundle_parent_closed_unanswered"]["car"],
                    CAR
                );
            }
        }
    }

    #[tokio::test]
    async fn an_incomplete_bundle_coverage_read_leaves_an_unverified_marker() {
        use crate::handlers::listing_stub::serve;

        const MEMBER: &str = "65d083da-0000-4000-8000-000000000001";
        let secondary = json!({"id": "c973151a-0000-4000-8000-000000000001",
            "kind": "ship-a-change", "status": "open",
            "picked": {"also_answers": [MEMBER], "merged": "true"}});
        let primary = json!({"id": "c973151a-0000-4000-8000-000000000002",
            "kind": "ship-a-change", "status": "closed",
            "picked": {"backlog_item": MEMBER, "outcome": "merged"}});
        let empty = json!({"data": [], "total": 0});
        let marker = json!({"parent": BLOCKER, "car": null, "at": "2026-12-02T03:58:33+00:00"});
        let unverified = |at: Option<&str>, why: &str| {
            json!({"parent": BLOCKER, "car": null, "at": at,
                "coverage": "unverified", "why": why})
        };
        let at = Some("2026-12-02T03:58:33+00:00");
        let missing_car = json!([{"spec_slug": "build", "status": "completed",
            "completed_by": "automation:rule:complete-feedback-branch-on-car-merged",
            "metadata": {"arrived_from": {
                "by_rule": "complete-feedback-branch-on-car-merged", "outcome": "merged",
                "car": "98c4dd89-0000-4000-8000-000000000001"
            }}
        }]);
        for (secondary_page, primary_page, steps, timestamped, expected) in [
            (
                json!({"data": [secondary], "total": 1}),
                empty.clone(),
                json!([]),
                true,
                serde_json::Value::Null,
            ),
            (
                empty.clone(),
                json!({"data": [primary], "total": 1}),
                json!([]),
                true,
                serde_json::Value::Null,
            ),
            (
                json!({"data": [], "total": 1}),
                empty.clone(),
                json!([]),
                true,
                unverified(at, "delivery car listing could not be verified"),
            ),
            (
                empty.clone(),
                empty.clone(),
                missing_car,
                true,
                unverified(at, "parent closing car could not be verified"),
            ),
            (
                empty.clone(),
                empty.clone(),
                json!([]),
                false,
                unverified(None, "parent close event has no timestamp"),
            ),
            (empty.clone(), empty, json!([]), true, marker),
        ] {
            let mut member = waiter(MEMBER, None);
            member["metadata"]["bundled_into"] = json!(BLOCKER);
            let parent = json!({
                "id": BLOCKER, "kind": "backlog-item", "status": "closed", "steps": steps,
                "metadata": {"bundle": item_bundle::record(
                    &[MEMBER.to_string()], "shared work", "coordinator", "2026-12-02T00:20:33Z"
                )},
            });
            let stub = serve(vec![
                ("/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
                    json!({"data": [member], "total": 1})),
                ("/api/jobs/35f828cf-0000-4000-8000-000000000001", parent),
                ("/api/jobs?metadata_has=also_answers", secondary_page),
                ("/api/jobs?metadata=%7B%22backlog_item%22%3A%2265d083da-0000-4000-8000-000000000001%22%7D",
                    primary_page),
            ]).await;
            let mut close = ctx(json!({"id": BLOCKER}));
            close.event_timestamp = timestamped.then(|| "2026-12-02T03:58:33Z".parse().unwrap());
            JobsClearWaiting::new(stub.base.clone())
                .invoke(&[], &close)
                .await
                .unwrap();
            let writes = clears(&stub);
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].1["patch"]["waiting_on"], "");
            assert_eq!(
                writes[0].1["patch"][item_bundle::PARENT_CLOSED_UNANSWERED],
                expected
            );
            if !expected.is_null() {
                assert_eq!(
                    writes[0].1["expected"][item_bundle::BUNDLED_INTO]["value"],
                    BLOCKER
                );
            }
        }
    }

    #[tokio::test]
    async fn an_unreadable_parent_does_not_hold_the_bundle_wait_open() {
        use crate::handlers::listing_stub::serve;

        let mut member = waiter("member", None);
        member["metadata"]["bundled_into"] = json!(BLOCKER);
        member["metadata"]["waiting_on_why"] =
            json!(item_bundle::block_why(BLOCKER, "shared work"));
        // No parent response is configured. The close still ends the
        // exact wait, and the note claims only what the event supplied.
        let stub = serve(vec![(
            "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
            json!({"data": [member], "total": 1}),
        )])
        .await;
        JobsClearWaiting::new(stub.base.clone())
            .invoke(&[], &ctx(json!({"id": BLOCKER})))
            .await
            .unwrap();

        let writes = clears(&stub);
        assert_eq!(writes.len(), 1);
        let patch = &writes[0].1["patch"];
        assert_eq!(patch["waiting_on"], "");
        assert_eq!(
            patch[item_bundle::PARENT_CLOSED_UNANSWERED],
            json!({"parent": BLOCKER, "car": null, "at": null, "coverage": "unverified",
                "why": "parent approval could not be verified"})
        );
        assert_eq!(patch["waiting_on_cleared"]["why"], "35f828cf closed");
        assert_eq!(
            patch["waiting_on_cleared"]["blocked_why"],
            "waiting on the linked parent — shared work"
        );
    }

    /// The guarded clear a wake writes for a waiter whose metadata read
    /// `md`: the merge and the block it must still read as, from the
    /// shared definitions, so the expected body is not a third copy of
    /// the key names. The command's idempotency key is fresh per write,
    /// so it is left out ([`clears`]).
    fn cleared(md: serde_json::Value, why: &str) -> serde_json::Value {
        json!({
            "patch": block::clear_patch(&md, why, "rule:jobs-clear-waiting-on", None),
            "expected": block::as_read(&md),
        })
    }

    /// Every write the stub accepted, as `(path, {patch, expected})`.
    fn clears(stub: &crate::handlers::listing_stub::Stub) -> Vec<(String, serde_json::Value)> {
        stub.sent()
            .into_iter()
            .map(|(path, body)| {
                (
                    path,
                    json!({ "patch": body["patch"], "expected": body["expected"] }),
                )
            })
            .collect()
    }

    fn step_ctx(job_id: &str, step_id: &str) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "jobs-clear-waiting-on".into(),
            triggering_event_id: "evt-step-1".into(),
            triggering_topic: "step.done.task".into(),
            event_payload: json!({ "job_id": job_id, "step_id": step_id }),
        }
    }

    fn waiter(id: &str, step: Option<&str>) -> serde_json::Value {
        json!({ "id": id, "status": "open",
                "metadata": block::block_patch(BLOCKER, step, "sequenced after it", "agent-a", "t0") })
    }

    #[tokio::test]
    async fn the_wake_uses_the_event_topic_even_when_payload_fields_overlap() {
        use crate::handlers::listing_stub::serve;
        let whole = waiter("w-close", None);
        let named = waiter("w-merged", Some("merged"));
        let read = "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001";
        let stub = serve(vec![(
            read,
            json!({"data": [whole.clone(), named.clone()], "total": 2}),
        )])
        .await;
        let handler = JobsClearWaiting::new(stub.base.clone());

        let mut malformed = step_ctx(BLOCKER, "s-merged");
        malformed.event_payload = json!({"id": BLOCKER, "job_id": BLOCKER, "spec_slug": "merged"});
        handler.invoke(&[], &malformed).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());

        let closed = ctx(json!({"id": BLOCKER, "step_id": "s-merged"}));
        handler.invoke(&[], &closed).await.unwrap();
        assert_eq!(
            clears(&stub),
            [whole, named].map(|w| (
                format!(
                    "POST /api/jobs/{}/metadata/conditional",
                    w["id"].as_str().unwrap()
                ),
                cleared(w["metadata"].clone(), "35f828cf closed"),
            )),
        );
    }

    /// THE STEP-LEVEL WAKE (backlog e6416efa). David, 2026-11-25: the
    /// item names the step it is blocked on "so that the system can
    /// automatically trigger the job for readiness when the blocking
    /// item is done". A completed step ends the block of exactly the
    /// waiters that named THAT step — not a waiter on another step of
    /// the same packet, and not a whole-packet waiter, whose block ends
    /// at the close.
    #[tokio::test]
    async fn a_completed_step_wakes_only_the_waiters_on_that_step() {
        use crate::handlers::listing_stub::serve;
        let merged_waiter = waiter("w-merged", Some("merged"));
        let stub = serve(vec![
            (
                "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
                json!({ "data": [
                    merged_waiter.clone(),
                    waiter("w-proven", Some("proven")),
                    waiter("w-close", None),
                ], "total": 3 }),
            ),
            (
                "/api/jobs/35f828cf-0000-4000-8000-000000000001",
                json!({ "id": BLOCKER, "status": "open", "steps": [
                    { "id": "s-merged", "spec_slug": "merged", "status": "completed" },
                    { "id": "s-proven", "spec_slug": "proven", "status": "pending" },
                ]}),
            ),
        ])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &step_ctx(BLOCKER, "s-merged")).await;
        assert!(res.is_ok(), "{res:?}; writes {:?}", stub.writes());
        assert_eq!(
            clears(&stub),
            vec![(
                "POST /api/jobs/w-merged/metadata/conditional".to_string(),
                cleared(
                    merged_waiter["metadata"].clone(),
                    "35f828cf:merged completed"
                )
            )]
        );
    }

    /// The live payload names the slug (`step.done.*` hoists
    /// `spec_slug` to its root): the blocker is never read for it.
    #[tokio::test]
    async fn a_completion_naming_its_slug_wakes_without_reading_the_blocker() {
        use crate::handlers::listing_stub::serve;
        let merged_waiter = waiter("w-merged", Some("merged"));
        let stub = serve(vec![(
            "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
            json!({ "data": [merged_waiter.clone(), waiter("w-proven", Some("proven"))],
                    "total": 2 }),
        )])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let mut c = step_ctx(BLOCKER, "s-merged");
        c.event_payload["spec_slug"] = json!("merged");
        let res = h.invoke(&[], &c).await;
        assert!(res.is_ok(), "{res:?}; writes {:?}", stub.writes());
        assert_eq!(
            clears(&stub),
            vec![(
                "POST /api/jobs/w-merged/metadata/conditional".to_string(),
                cleared(
                    merged_waiter["metadata"].clone(),
                    "35f828cf:merged completed"
                )
            )]
        );
        assert_eq!(
            stub.read_count("/api/jobs/35f828cf-0000-4000-8000-000000000001"),
            0
        );
    }

    /// Most completions have no step-level waiter: one listing read, and
    /// the blocker is never read for its slug.
    #[tokio::test]
    async fn a_completion_with_no_step_level_waiter_writes_nothing() {
        use crate::handlers::listing_stub::serve;
        let stub = serve(vec![(
            "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
            json!({ "data": [waiter("w-close", None)], "total": 1 }),
        )])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &step_ctx(BLOCKER, "s-merged")).await;
        assert!(res.is_ok(), "{res:?}");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
        assert_eq!(
            stub.read_count("/api/jobs/35f828cf-0000-4000-8000-000000000001"),
            0
        );
    }

    /// A step the blocker read does not hold is no answer: the slug is
    /// what decides who wakes, so the wake refuses for redelivery rather
    /// than guess.
    #[tokio::test]
    async fn a_completed_step_the_blocker_does_not_hold_refuses() {
        use crate::handlers::listing_stub::serve;
        let stub = serve(vec![
            (
                "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
                json!({ "data": [waiter("w-merged", Some("merged"))], "total": 1 }),
            ),
            (
                "/api/jobs/35f828cf-0000-4000-8000-000000000001",
                json!({ "id": BLOCKER, "status": "open", "steps": [] }),
            ),
        ])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &step_ctx(BLOCKER, "s-merged")).await;
        assert!(matches!(res, Err(HandlerError::Downstream(_))), "{res:?}");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    // ------------------------------------------------------------------
    // Against the REAL jobs router over an in-memory store (review
    // 9a79128e of car b377a625): its listing pages as the live one does,
    // and its conditional door judges a write under the row's lock.
    // ------------------------------------------------------------------

    use boss_jobs::JobsRepository as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn open_job(title: &str, metadata: serde_json::Value) -> boss_core::job::Job {
        let mut job = boss_core::job::Job::new(
            "backlog-item",
            boss_core::job::Subject::new("custom", "/it/backlog"),
            title,
            "emp-owner",
            boss_core::job::Priority::Urgent,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
        );
        job.status = boss_core::job::JobStatus::Open;
        job.metadata = metadata;
        job
    }

    /// Another writer's move between the wake's listing and its write:
    /// `(waiter, metadata)` lands on the store, once, as the FIRST write
    /// to that waiter's metadata arrives and before the door handles it.
    type Drift = Option<(boss_core::job::JobId, serde_json::Value)>;

    async fn served(jobs: Arc<boss_jobs::InMemoryJobs>, drift: Drift) -> String {
        use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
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
        let fired = Arc::new(AtomicBool::new(false));
        let app = app.layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let jobs = jobs.clone();
                let fired = fired.clone();
                let drift = drift.clone();
                async move {
                    if let Some((waiter, md)) = drift
                        && req.method() != axum::http::Method::GET
                        && req
                            .uri()
                            .path()
                            .starts_with(&format!("/api/jobs/{waiter}/metadata"))
                        && !fired.swap(true, Ordering::SeqCst)
                    {
                        let mut row = jobs.get_job(&waiter).await.unwrap().unwrap();
                        row.metadata = md;
                        jobs.update_job(&row).await.unwrap();
                    }
                    next.run(req).await
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    fn completed(blocker: &boss_core::job::Job, slug: &str) -> InvocationContext {
        let mut c = step_ctx(&blocker.id.to_string(), "s-done");
        c.event_payload["spec_slug"] = json!(slug);
        c
    }

    /// EVERY PAGE OF WAITERS IS WOKEN (review 9a79128e, finding 3). The
    /// wake read ONE page of 100 and filtered it for the slug, so a
    /// waiter past it stayed blocked on a step that had completed — and
    /// the completion is the only event that would ever wake it. 520
    /// waiters on `merged` is more than one page of the shared walk
    /// (500) and five of the old read; the five on `proven` stay.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_completed_step_wakes_its_waiters_on_every_page() {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let blocker = open_job("the blocker", json!({}));
        jobs.create_job(&blocker).await.unwrap();
        let on = blocker.id.to_string();
        let mut merged = Vec::new();
        for i in 0..520 {
            let md = block::block_patch(&on, Some("merged"), "sequenced", "agent-a", "t0");
            let w = open_job(&format!("waiter {i}"), md);
            jobs.create_job(&w).await.unwrap();
            merged.push(w.id);
        }
        let mut proven = Vec::new();
        for i in 0..5 {
            let md = block::block_patch(&on, Some("proven"), "sequenced", "agent-a", "t0");
            let w = open_job(&format!("proven waiter {i}"), md);
            jobs.create_job(&w).await.unwrap();
            proven.push(w.id);
        }
        let base = served(jobs.clone(), None).await;
        let res = JobsClearWaiting::new(base)
            .invoke(&[], &completed(&blocker, "merged"))
            .await;
        assert!(res.is_ok(), "{res:?}");
        let mut still = 0;
        for w in &merged {
            let md = jobs.get_job(w).await.unwrap().unwrap().metadata;
            if block::waits_on(&md).is_some() {
                still += 1;
            }
        }
        assert_eq!(still, 0, "{still} of 520 waiters on `merged` still wait");
        for w in &proven {
            let md = jobs.get_job(w).await.unwrap().unwrap().metadata;
            assert_eq!(block::waits_on_step(&md), Some("proven"), "{md}");
        }
    }

    /// A REPLACEMENT DEPENDENCY STAYS INTACT (review 9a79128e, finding
    /// 2). Between the wake's listing and its write, another writer ended
    /// the waiter's block on `merged` and blocked it on a different
    /// packet. The wake judged the listed block, not that one: its write
    /// must take nothing, and the new block keeps its edge and its why.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_block_replaced_under_the_wake_is_left_as_it_stands() {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let blocker = open_job("the blocker", json!({}));
        jobs.create_job(&blocker).await.unwrap();
        let other = open_job("another blocker", json!({}));
        jobs.create_job(&other).await.unwrap();
        let on = blocker.id.to_string();
        let w = open_job(
            "a waiter",
            block::block_patch(&on, Some("merged"), "sequenced", "agent-a", "t0"),
        );
        jobs.create_job(&w).await.unwrap();
        let replacement =
            block::block_patch(&other.id.to_string(), None, "a new reason", "agent-b", "t1");
        let base = served(jobs.clone(), Some((w.id, replacement.clone()))).await;
        let res = JobsClearWaiting::new(base)
            .invoke(&[], &completed(&blocker, "merged"))
            .await;
        assert!(res.is_ok(), "the moved waiter is no failure: {res:?}");
        let md = jobs.get_job(&w.id).await.unwrap().unwrap().metadata;
        assert_eq!(md, replacement, "the replacement block is intact");
    }

    /// The close still wakes every waiter — a step-level one too, since
    /// a closed packet completes none of its steps again.
    #[tokio::test]
    async fn a_close_wakes_step_level_waiters_too() {
        use crate::handlers::listing_stub::serve;
        let w = waiter("w-merged", Some("merged"));
        let stub = serve(vec![(
            "/api/jobs?waiting_on=35f828cf-0000-4000-8000-000000000001",
            json!({ "data": [w.clone()], "total": 1 }),
        )])
        .await;
        let h = JobsClearWaiting::new(stub.base.clone());
        let res = h.invoke(&[], &ctx(json!({ "id": BLOCKER }))).await;
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(
            clears(&stub),
            vec![(
                "POST /api/jobs/w-merged/metadata/conditional".to_string(),
                cleared(w["metadata"].clone(), "35f828cf closed")
            )]
        );
    }
}
