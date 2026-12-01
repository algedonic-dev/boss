//! The wait a design answered otherwise leaves on the item it answers
//! (backlog 541db596).
//!
//! `jobs.complete_linked_step` completes an item's `design-review` when
//! its design's review completes. When the design was answered otherwise
//! than it proposed (`boss_jobs::design_answer`), completing it opens the
//! item's build on a proposal nobody approved, and what is built is not
//! known until the design's fold says it. So the item is blocked on the
//! design's fold step first, with the block a person records by hand
//! (`boss block <item> --on <design>:fold`, `boss_jobs::block`): no pull
//! and no offer takes a step of a blocked packet, and the fold's own
//! completion ends the block (`jobs-clear-waiting-on-step`).
//!
//! A packet holds one block. One that names another packet is never
//! replaced: the hold is refused, and its caller leaves the design-review
//! open for the design's publish to complete.

use super::common::{dispatcher_actor_header, get_json, sim_origin_value};
use super::jobs_complete_linked_step::step_by_slug;
use boss_dispatcher::rules::handler::{HandlerError, InvocationContext};
use boss_jobs::block;
use serde_json::Value;

/// What became of the wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Hold {
    /// The item waits on the design, or the fold is already done and
    /// there is nothing to wait for.
    Settled,
    /// The item could not be made to wait, and why.
    Refused(String),
}

/// Has the step the item waits for been done, or the design closed, so
/// that no event is left that would end the wait?
fn over(design: &Value, until: &str) -> bool {
    let done = |v: Option<&Value>, wanted: &[&str]| {
        v.and_then(Value::as_str)
            .is_some_and(|s| wanted.contains(&s))
    };
    done(design.get("status"), &["closed", "cancelled"])
        || done(
            step_by_slug(design, until).and_then(|s| s.get("status")),
            &["completed"],
        )
}

fn metadata(job: &Value) -> Value {
    job.get("metadata")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()))
}

fn id(job: &Value) -> &str {
    job.get("id").and_then(Value::as_str).unwrap_or("")
}

/// Does a `waiting_on` edge, which may be a prefix of 8 characters or
/// more, name `job`?
fn names(edge: &str, job: &str) -> bool {
    edge.len() >= 8 && job.starts_with(edge)
}

/// Make `item` wait on `design`'s step `until`, or say why it cannot.
/// Both packets are as the caller just read them.
pub(super) async fn hold(
    client: &boss_core::machine_token::Client,
    base: &str,
    design: &Value,
    until: &str,
    item: &Value,
    why: &str,
    ctx: &InvocationContext,
) -> Result<Hold, HandlerError> {
    let design_id = id(design);
    if over(design, until) {
        return lift(client, base, design_id, until, item, ctx).await;
    }
    if block::waits_on(&metadata(design)).is_some_and(|edge| names(edge, id(item))) {
        return Ok(Hold::Refused(
            "the design itself waits on this item, so a wait on the design would never end".into(),
        ));
    }
    // A design whose protocol has no such step ends the wait at its close.
    let step = step_by_slug(design, until).map(|_| until);
    let md = metadata(item);
    match block::waits_on(&md) {
        Some(edge) if !names(edge, design_id) => {
            return Ok(Hold::Refused(format!(
                "the item already waits on {}, and one packet holds one block",
                block::describe(&md).unwrap_or_default()
            )));
        }
        // A wait on this very step, or on the whole design, lasts as long
        // as this one would and keeps its writer's reason.
        Some(_) if block::waits_on_step(&md).is_none_or(|s| Some(s) == step) => {}
        // No wait, or one on another step of this design.
        _ => {
            let by = format!("rule:{}", ctx.rule_name);
            let at = ctx.event_timestamp.map(|t| t.to_rfc3339());
            let patch = block::block_patch(design_id, step, why, &by, at.as_deref().unwrap_or(""));
            write(client, base, item, &md, patch, ctx).await?;
        }
    }
    // JUDGED AGAIN AFTER THE WRITE, as `boss block` does: the wake lists
    // the waiters after the fold's completion commits, so a block that
    // landed before that listing is woken by it, and one that landed
    // after it is followed by this read, which sees the fold done.
    let design = get_json(
        client,
        &format!("{base}/api/jobs/{design_id}"),
        &ctx.rule_name,
    )
    .await?;
    if over(&design, until) {
        let item = get_json(
            client,
            &format!("{base}/api/jobs/{}", id(item)),
            &ctx.rule_name,
        )
        .await?;
        return lift(client, base, design_id, until, &item, ctx).await;
    }
    Ok(Hold::Settled)
}

/// End a wait on this design that no event is left to end. A wait on
/// another packet, or on another step of this one, is not ours to end.
async fn lift(
    client: &boss_core::machine_token::Client,
    base: &str,
    design_id: &str,
    until: &str,
    item: &Value,
    ctx: &InvocationContext,
) -> Result<Hold, HandlerError> {
    let md = metadata(item);
    let ours = block::waits_on(&md).is_some_and(|edge| names(edge, design_id))
        && block::woken_by_step(&md, until);
    if ours {
        let at = ctx.event_timestamp.map(|t| t.to_rfc3339());
        let patch = block::clear_patch(
            &md,
            &format!("the design's {until} is already done"),
            &format!("rule:{}", ctx.rule_name),
            at.as_deref(),
        );
        write(client, base, item, &md, patch, ctx).await?;
    }
    Ok(Hold::Settled)
}

/// One guarded block write. Anything but a landing, a block another
/// writer moved included, errs for a redelivery, which reads afresh.
async fn write(
    client: &boss_core::machine_token::Client,
    base: &str,
    item: &Value,
    as_read: &Value,
    patch: Value,
    ctx: &InvocationContext,
) -> Result<(), HandlerError> {
    let url = format!("{base}/api/jobs/{}/metadata/conditional", id(item));
    let resp = client
        .post(&url)
        .header("content-type", "application/json")
        .header("x-boss-user", dispatcher_actor_header(&ctx.rule_name))
        .header("x-sim-origin", sim_origin_value())
        .json(&block::guarded(as_read, patch, uuid::Uuid::new_v4()))
        .send()
        .await
        .map_err(|e| HandlerError::Downstream(format!("POST {url}: {e}")))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    Err(HandlerError::Downstream(format!(
        "POST {url} returned {status}: {body}"
    )))
}
