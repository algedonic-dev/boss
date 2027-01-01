//! `POST /api/agent-runs/{id}/progress` and `GET
//! /api/agent-runs/{id}/stream`: a run says what it is doing, and a
//! browser follows it (feedback a4e440f3, design 5763e2ca). What a line
//! may carry, how much is held and what a restart costs are the board's
//! ([`crate::agent_runs::progress`]).
//!
//! OUTBOUND ONLY (Q3). The run sends its lines here and the browser reads
//! them here, so no path opens to the pod. The gateway routes the read
//! alone: a browser cannot send a line.
//!
//! WHO SENDS: the run's own agent, while its `building` step is active,
//! by the judgement the evidence receipt asks
//! ([`super::evidence_receipt::authorized_run`]). That proves what every
//! step write proves, a name behind the machine gate: a holder of the
//! estate token that signs as another agent is not told apart here.
//!
//! WHO READS: whoever may read the run's own packet, asked of policy as
//! its page and its closure are, and asked again while the stream is
//! open. An anonymous visitor is refused even where an install lets one
//! read packets: what an agent says is not a packet's record, and nobody
//! chose to publish it. Every refused reader gets the answer an unknown
//! run gets.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use boss_core::job::{Job, JobId, JobStatus, Step, StepStatus};
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, User};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::evidence_receipt::{OwnRun, SAYS_ITS_LINES, authorized_run, refusal};
use super::{JobsApiState, job_read_scope, packet_not_found, readable_job};
use crate::agent_runs::progress::{BATCH_MAX, LINE_MAX, Line, ProgressBoard, Refused};
use crate::car_release::BUILDING_SLUG;
use crate::port::JobsRepository;

/// The largest post read: a full batch of the longest lines, every
/// character spelled as a JSON escape.
pub(super) const MAX_BODY_BYTES: usize = BATCH_MAX * (LINE_MAX * 12 + 160);

/// How often an open stream asks again whether its reader may read the
/// run, and whether the run is still building.
const CHECK: Duration = Duration::from_secs(5);

/// How long a stream of a run or of a packet stays open. The gateway
/// checks a session when a request comes in and not again, so an open
/// stream outlived a sign-out (review 0faf5c06 A1). It ends here with no
/// closing event, and the browser asks again by itself: through the
/// gateway, from the last line it was sent.
pub(super) const LONGEST: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    lines: Vec<Line>,
}

/// Whether the run is still building: the span in which it may speak.
fn is_building(run: &Job, steps: &[Step]) -> bool {
    run.status == JobStatus::Open
        && steps.iter().any(|step| {
            step.spec_slug.as_deref() == Some(BUILDING_SLUG) && step.status == StepStatus::Active
        })
}

/// 200 with `held`, the last line this server has. 409 `lines-missing`
/// carries `held` too, and the run sends again from the one after it.
pub(super) async fn post<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Extension(board): Extension<ProgressBoard>,
    CurrentUser(user): CurrentUser,
    caller: Option<Extension<crate::field_writer::CredentialedCaller>>,
    Path(id): Path<Uuid>,
    Json(batch): Json<Batch>,
) -> Response {
    let run_id = JobId::from_uuid(id);
    let act = &SAYS_ITS_LINES;
    let OwnRun { run, steps, .. } =
        match authorized_run(&state, &user, caller.as_deref(), &run_id, act).await {
            Ok(own) => own,
            Err(refused) => return refused,
        };
    if !is_building(&run, &steps) {
        return refusal(
            StatusCode::CONFLICT,
            "run-not-building",
            format!("run {run_id} is not building, so it says no more lines"),
            "stop sending: what the run did is its report and its packet's record",
        );
    }
    if batch.lines.len() > BATCH_MAX {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            "too-many-lines",
            format!(
                "{} lines, over the {BATCH_MAX} one post may carry",
                batch.lines.len()
            ),
            "send them in order, in smaller posts",
        );
    }
    match board.post(id, batch.lines, Instant::now()) {
        Ok(held) => Json(json!({ "held": held })).into_response(),
        Err(Refused::Gap { held }) => (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "lines-missing",
                "error": format!("this server holds the run's lines up to {held}, and these start later"),
                "written": false,
                "held": held,
                "next": "send again from the line after `held`",
            })),
        )
            .into_response(),
        Err(Refused::Line { seq, why }) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "line-refused",
                "error": format!("line {seq}: {why}"),
                "written": false,
                "seq": seq,
                "next": "send that line as one line of plain text, cut to its limit, and the rest again",
            })),
        )
            .into_response(),
    }
}

/// The run as this reader may see it now, and whether it is building.
async fn watched<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &User,
    run_id: &JobId,
) -> Result<(Job, bool), Response> {
    let scope = job_read_scope(state, user).await?;
    if boss_core::roles::ANONYMOUS_VISITOR_IDS.contains(&user.id.as_str()) {
        return Err(packet_not_found());
    }
    let run = readable_job(state, user, &scope, run_id).await?;
    if run.kind != crate::agent_budget::RUN_KIND {
        return Err(packet_not_found());
    }
    let steps = state
        .jobs
        .list_steps(run_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())?;
    let building = is_building(&run, &steps);
    Ok((run, building))
}

fn say(event: &str, body: Value) -> Result<SseEvent, Infallible> {
    Ok(SseEvent::default().event(event).data(body.to_string()))
}

/// The run's lines after `Last-Event-ID`, then each new one. The events:
///
/// - `open`, first and once: `held`, the newest line this server has, and
///   `lines`, one word for what it can vouch for. `held` when it has
///   some; `none` when it has been listening since the run opened and
///   the run has said nothing; `unknown` when it restarted, or let the
///   run's lines go, since then.
/// - `line`, each with its number as the event's id.
/// - `missing`, with `from` and `to`: lines this server no longer holds.
/// - `unavailable`: the packet could not be read. No line is sent until
///   it can be.
/// - `available`: it can be again, said even when the run has no new line.
/// - `ended`: the run stopped building and every line it sent has been
///   sent on. The reader closes; one that does not is sent it all again.
/// - `gone`: this reader may no longer read the run.
pub(super) async fn stream<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Extension(board): Extension<ProgressBoard>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let run_id = JobId::from_uuid(id);
    let (run, building) = match watched(&state, &user, &run_id).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let Some(seat) = board.sit(&user.id) else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "too-many-streams",
            "as many streams of running agents are open as this server holds".into(),
            "close one, then open this again",
        );
    };
    let mut sent = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let stream = async_stream::stream! {
        // Its place goes back when the browser goes, or the stream ends.
        let _seat = seat;
        let began = tokio::time::Instant::now();
        // Subscribed before the first read, so no line falls between.
        let mut news = board.news();
        let first = board.after(id, sent, Instant::now());
        let known = match (first.held, run.opened_at) {
            (Some(_), _) => "held",
            (None, Some(opened)) if opened >= first.whole_since => "none",
            (None, _) => "unknown",
        };
        yield say("open", json!({
            "held": first.held.map_or(0, |(_, newest)| newest),
            "lines": known,
        }));

        let mut check = tokio::time::interval(CHECK);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is immediate, and the packet was just read.
        check.tick().await;
        let mut readable = true;
        // A post admitted as the run ended may still be on its way to the
        // board, so a stream that sees the end reads once more after it.
        let mut ending = !building;
        let mut ended = !building;
        while began.elapsed() < LONGEST {
            // One page a pass, and only when this reader is ready for it: a
            // slow reader holds back nobody, is asked about again however
            // far behind it is, and is told what it missed.
            let page = match readable {
                true => board.after(id, sent, Instant::now()).lines,
                false => Vec::new(),
            };
            let more = !page.is_empty();
            if let Some(next) = page.first().map(|l| l.seq)
                && next > sent + 1
            {
                yield say("missing", json!({ "from": sent + 1, "to": next - 1 }));
            }
            for line in page {
                sent = line.seq;
                yield Ok(SseEvent::default()
                    .event("line")
                    .id(sent.to_string())
                    .data(serde_json::to_string(&line).unwrap_or_default()));
            }
            if ended && !more {
                yield say("ended", json!({ "held": sent }));
                return;
            }
            tokio::select! {
                biased;
                _ = check.tick() => match watched(&state, &user, &run_id).await {
                    Ok((_, building)) => {
                        if !readable {
                            yield say("available", json!({}));
                        }
                        readable = true;
                        ended = ending && !building;
                        ending = !building;
                    }
                    Err(refused) if refused.status().is_server_error() => {
                        readable = false;
                        yield say("unavailable", json!({}));
                    }
                    Err(_) => {
                        yield say("gone", json!({}));
                        return;
                    }
                },
                _ = std::future::ready(()), if more => {}
                moved = news.changed() => {
                    if moved.is_err() {
                        return;
                    }
                }
            }
        }
    };
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
