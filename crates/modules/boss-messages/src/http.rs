//! Axum HTTP handlers for the messages API.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use boss_classes_client::ClassesClient;
use boss_core::primitives::ClassRef;
use boss_core::publisher::DomainPublisher;
use boss_policy::{AccessTier, User};
use boss_policy_client::CurrentUser;

use crate::port::{MessageError, MessageRepository, SendOutcome};
use crate::types::{EntityRef, Message, MessageKind};

/// Gate used by the scoped message endpoints: **operator-tier callers**
/// — explicit elevation (an operator inspecting someone else's inbox,
/// the dispatcher's rule actor, a sibling service's automation) —
/// bypass the match. Everyone else has to match the `employee_id` /
/// `sender_id` they claim.
///
/// A request with no `x-boss-user` header is NOT trusted (backlog
/// e84de48e; David, 2026-09-25). It was, as "a sibling over loopback
/// or a test harness", until the same allowance in the jobs API was
/// found reachable from outside: the gateway sets the header only
/// inside a session, so a sessionless route arrives headerless. The
/// siblings that relied on it — the jobs API's escalation router and
/// inventory's low-stock alert — now sign as their own automation.
fn is_trusted(user: &User) -> bool {
    user.access_tier == AccessTier::Operator
}

const UNREAD_ROUTE: &str = "/api/messages/unread/{employee_id}";

pub struct MessageApiState<R: MessageRepository> {
    pub messages: Arc<R>,
    pub publisher: Option<DomainPublisher>,
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
    /// Class registry for `MessageKind` validation. When configured,
    /// `send` checks an explicitly-supplied kind against the active
    /// Class set under `(subject_kind='message')`; an omitted kind
    /// defaults to `direct` and skips the gate. When `None`, the API
    /// is permissive (test path) — matching the marketing-asset kind
    /// gate in boss-catalog. The production binary always wires `Some`
    /// from the required `classes_api_url`.
    pub classes_client: Option<Arc<dyn ClassesClient>>,
}

pub fn latency_classify(
    method: &str,
    matched_path: &str,
) -> Option<boss_core::request_latency::Class> {
    (method == "GET" && matched_path == UNREAD_ROUTE)
        .then_some(boss_core::request_latency::Class::SmallRead)
}

pub fn router<R: MessageRepository + 'static>(state: MessageApiState<R>) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/messages/health", get(health))
        .route("/api/messages/inbox/{employee_id}", get(inbox::<R>))
        .route(UNREAD_ROUTE, get(unread::<R>))
        .route(
            "/api/messages/{id}",
            get(get_message::<R>).delete(delete_message::<R>),
        )
        .route("/api/messages/{id}/read", post(mark_read::<R>))
        .route("/api/messages/{id}/archive", post(archive_message::<R>))
        .route("/api/messages/{id}/thread", get(thread::<R>))
        .route("/api/messages/expire", post(expire_signals::<R>))
        .route("/api/messages/send", post(send_message::<R>))
        .route("/api/messages/batch", post(batch_messages::<R>))
        .with_state(shared)
}

async fn batch_messages<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<Vec<Message>>,
) -> Response {
    // Each row names its own sender and recipient, so this door writes
    // as anybody to anybody: a bulk-import and sim-seed door, gated like
    // expire — trusted callers only (backlog 4dd10336).
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // OUTBOX (phase 2): the adapter records MESSAGE_SENT per row in
    // the domain transaction, so the messages rebuilder can reproduce
    // the projection from audit_log alone — otherwise sim-seeded
    // chatter and bulk imports would be wiped on the next
    // boss-rebuild-all cycle.
    let stamp = event_stamp(&state).await;
    let mut inserted = 0usize;
    for msg in &body {
        match state.messages.send(msg, &stamp).await {
            Ok(SendOutcome::Inserted) => inserted += 1,
            Ok(SendOutcome::AlreadyHeld) => {}
            Err(e) => return send_refused(e),
        }
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "inserted": inserted})),
    )
        .into_response()
}

#[cfg(feature = "postgres")]
const STORAGE: &str = "postgres";
#[cfg(not(feature = "postgres"))]
const STORAGE: &str = "in-memory";

async fn health() -> Json<boss_core::startup::HealthResponse> {
    Json(boss_core::startup::health_response(
        "boss-messages-api",
        env!("CARGO_PKG_VERSION"),
        STORAGE,
    ))
}

/// Resolve the outbox event stamp for this request. The stamp does not
/// read the handler's CurrentUser (which only gates the door); the publisher's
/// `default_actor` resolves the request identity from the task-local
/// context (else `automation:messages`), and its clock probe settles
/// `_simulated` — the same envelope the retired post-commit emits
/// carried (outbox phase 2).
async fn event_stamp<R: MessageRepository>(
    state: &MessageApiState<R>,
) -> boss_core::publisher::EventStamp {
    match &state.publisher {
        Some(p) => p.stamp_with_actor(p.default_actor()).await,
        None => boss_core::publisher::EventStamp::new(
            "messages",
            boss_core::actor::ActorId::Automation("messages".into()),
        ),
    }
}

#[derive(Serialize)]
struct UnreadResponse {
    count: u32,
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
}

/// An inbox page holds this many rows unless the caller asks for a
/// different number, and never more than `INBOX_MAX_LIMIT` — the
/// `{data, total, limit, offset}` list convention's figures
/// (boss-accounts' `DEFAULT_LIST_LIMIT` / `MAX_LIST_LIMIT`).
pub const INBOX_DEFAULT_LIMIT: u32 = 100;
pub const INBOX_MAX_LIMIT: u32 = 1000;

#[derive(Deserialize)]
struct InboxParams {
    include_archived: Option<String>,
    kind: Option<String>,
    unread: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

/// What `GET /api/messages/inbox/{employee_id}` answers (backlog
/// 74da899d, page audit 5477d9eb GAP 3): one page of the narrowed
/// inbox, the `{data, total, limit, offset}` envelope every boss-* list
/// answers, and `kinds` — the whole inbox counted per kind, all and
/// unread, so a page showing one filtered page can still head it with
/// the inbox's numbers. Until 2026-10-01 it was every row as a bare
/// array — 5,129 to one recipient in the audit window — and the page
/// filtered them in the browser.
#[derive(Serialize)]
struct InboxEnvelope {
    data: Vec<Message>,
    total: u64,
    limit: u32,
    offset: u32,
    kinds: Vec<crate::port::KindCount>,
}

async fn inbox<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(employee_id): Path<String>,
    Query(params): Query<InboxParams>,
) -> Response {
    // Security gate: a real session may only read its own inbox;
    // operator-tier callers may read any.
    if !is_trusted(&user) && user.id != employee_id {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Archived rows have left the inbox (backlog 8578b91e); a reader
    // that needs them anyway says `?include_archived=true`. `kind` and
    // `unread=true` narrow the rows (74da899d): the page's filters,
    // answered by the store rather than over every row in the browser.
    let flag = |v: &Option<String>| v.as_deref() == Some("true");
    let query = crate::port::InboxQuery {
        include_archived: flag(&params.include_archived),
        kind: params.kind.filter(|k| !k.is_empty()),
        unread_only: flag(&params.unread),
        limit: params
            .limit
            .unwrap_or(INBOX_DEFAULT_LIMIT)
            .clamp(1, INBOX_MAX_LIMIT),
        offset: params.offset.unwrap_or(0),
    };
    let page = state.messages.inbox(&employee_id, &query).await;
    let kinds = state
        .messages
        .inbox_counts(&employee_id, query.include_archived)
        .await;
    match (page, kinds) {
        (Ok(page), Ok(kinds)) => Json(InboxEnvelope {
            data: page.rows,
            total: page.total,
            limit: query.limit,
            offset: query.offset,
            kinds,
        })
        .into_response(),
        (Err(e), _) | (_, Err(e)) => {
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

async fn unread<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(employee_id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if !is_trusted(&user) && user.id != employee_id {
        return StatusCode::FORBIDDEN.into_response();
    }
    // `?kind=direct` narrows the count to messages addressed to a
    // person. The chrome badge asks for that specifically: an inbox
    // holding 1,980 unread `signal` rows against 3 unread `direct`
    // ones would otherwise render the noise as a number, which is the
    // opposite of a signal. Absent, every kind counts, so existing
    // callers are unchanged.
    let kind = params.get("kind").map(String::as_str);
    match state.messages.unread_count(&employee_id, kind).await {
        Ok(count) => Json(UnreadResponse { count }).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct ExpireRequest {
    /// Entity path prefix whose unread signals are past relevancy —
    /// `/jobs/{id}` expires both the job-level notifications and the
    /// `/jobs/{id}/steps/{step}` ones beneath it.
    entity_path_prefix: String,
    /// When present, retire the unread NOTICES under the path whose id
    /// starts with this, of any kind — a step's `direct` notice
    /// included — instead of the unread signals (backlog 0b2bac00).
    /// Absent, the door is what it was, and the job-close rule relies
    /// on that.
    #[serde(default)]
    id_prefix: Option<String>,
}

#[derive(Serialize)]
struct ExpiredResponse {
    expired: u32,
}

/// Archive the unread signals about something that has finished
/// (David, 2026-08-14: "a way to automatically expire inbox messages
/// for jobs that have moved past relevancy").
///
/// Deliberately NOT gated on the caller matching a recipient: this
/// expires across every recipient of a finished thing, which is the
/// point — the dispatcher calls it once per closed job rather than
/// once per person. `is_trusted` still keeps it to operator-tier
/// callers.
async fn expire_signals<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<ExpireRequest>,
) -> Response {
    if !is_trusted(&user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // A prefix has to name something. An empty one would match every
    // entity_path in the table and quietly archive the whole inbox.
    if body.entity_path_prefix.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "entity_path_prefix must not be empty",
        )
            .into_response();
    }
    // An empty id prefix matches every id under the path — a person's
    // direct included — which is the one thing the prefix exists to
    // leave alone. 422 rather than 400: the dispatcher's POST reads 422
    // as permanent, and this body fails the same way on every retry.
    if body
        .id_prefix
        .as_deref()
        .is_some_and(|p| p.trim().is_empty())
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "id_prefix, when given, must not be empty",
        )
            .into_response();
    }
    let now = boss_clock_client::now_from(&state.clock).await;
    let stamp = event_stamp(&state).await;
    let expired = match body.id_prefix.as_deref() {
        Some(id_prefix) => {
            state
                .messages
                .expire_notices_under(&body.entity_path_prefix, id_prefix, now, &stamp)
                .await
        }
        None => {
            state
                .messages
                .expire_signals_under(&body.entity_path_prefix, now, &stamp)
                .await
        }
    };
    match expired {
        Ok(expired) => Json(ExpiredResponse { expired }).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The gate on the doors that act on ONE message by id (backlog
/// 4dd10336, which subsumes 1bfb0a4f). Until 2026-09-25 they checked no
/// caller at all: any session could read, mark read, archive or delete
/// anyone's message. Now they apply the rule inbox, unread and send
/// already apply in this file — the message's owner, as `is_owner`
/// defines it for the door, or a trusted caller.
///
/// An untrusted caller asking about an id that does not exist is
/// refused, not told 404: it cannot own what is not there, and a 403
/// for a foreign id beside a 404 for a missing one would tell a stranger
/// which ids exist. A trusted caller is not looked up here at all, so
/// its answers — 404 included — are the ones the door always gave.
async fn owner_or_trusted<R: MessageRepository>(
    state: &MessageApiState<R>,
    user: &User,
    id: &str,
    is_owner: fn(&Message, &str) -> bool,
) -> Result<(), Response> {
    if is_trusted(user) {
        return Ok(());
    }
    match state.messages.message_by_id(id).await {
        Ok(Some(msg)) if is_owner(&msg, &user.id) => Ok(()),
        Ok(_) => Err(StatusCode::FORBIDDEN.into_response()),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()),
    }
}

/// A message is READ by the two people it passes between.
fn sender_or_recipient(msg: &Message, user_id: &str) -> bool {
    msg.recipient_id == user_id || msg.sender_id == user_id
}

/// Marking read, archiving and deleting change the recipient's inbox,
/// so only the recipient does them — not the sender.
fn recipient(msg: &Message, user_id: &str) -> bool {
    msg.recipient_id == user_id
}

async fn get_message<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = owner_or_trusted(&state, &user, &id, sender_or_recipient).await {
        return refused;
    }
    match state.messages.message_by_id(&id).await {
        Ok(Some(msg)) => Json(msg).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, format!("no message with ID {id}")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn thread<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = owner_or_trusted(&state, &user, &id, sender_or_recipient).await {
        return refused;
    }
    // The gate above is on the root alone, and a reply can pass between
    // two other people: the read is narrowed to the messages this caller
    // sent or received. A trusted caller reads the whole thread.
    let party = (!is_trusted(&user)).then_some(user.id.as_str());
    match state.messages.thread(&id, party).await {
        Ok(msgs) => Json(msgs).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn mark_read<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = owner_or_trusted(&state, &user, &id, recipient).await {
        return refused;
    }
    // Generate the timestamp once and use it for both the projection
    // write and the event payload, so a rebuild from audit_log
    // produces an identical `read_at` value.
    let read_at = boss_clock_client::now_from(&state.clock).await;
    let stamp = event_stamp(&state).await;
    match state.messages.mark_read(&id, read_at, &stamp).await {
        Ok(()) => Json(OkResponse { ok: true }).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn delete_message<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = owner_or_trusted(&state, &user, &id, recipient).await {
        return refused;
    }
    let now = boss_clock_client::now_from(&state.clock).await;
    let stamp = event_stamp(&state).await;
    match state.messages.delete_message(&id, now, &stamp).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(MessageError::NotFound(msg)) => (StatusCode::NOT_FOUND, msg).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn archive_message<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = owner_or_trusted(&state, &user, &id, recipient).await {
        return refused;
    }
    let now = boss_clock_client::now_from(&state.clock).await;
    let stamp = event_stamp(&state).await;
    match state.messages.archive_message(&id, now, &stamp).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(MessageError::NotFound(msg)) => (StatusCode::NOT_FOUND, msg).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct ComposeRequest {
    /// Optional caller-supplied message id. Deterministic callers (the
    /// dispatcher's `messages.notify` handler) pass a stable id like
    /// `notify:{step_id}:{recipient}` so a redelivered notification
    /// (JetStream at-least-once) collapses on the messages `ON CONFLICT
    /// (id) DO NOTHING` insert instead of minting a duplicate inbox row.
    /// Absent for direct/human callers → a random `msg-{uuid}` (never
    /// time-based, so same-instant sends don't collide). Only a trusted
    /// caller may supply one (backlog 0d4851d1).
    #[serde(default)]
    id: Option<String>,
    sender_id: String,
    recipient_id: String,
    subject: String,
    body: String,
    entity_ref: Option<EntityRef>,
    kind: Option<MessageKind>,
    reply_to: Option<String>,
}

/// Validate an explicitly-supplied `MessageKind` against the Class
/// registry under `(subject_kind='message')`.
///
/// `MessageKind` is a free-text wrapper (the closed enum was lifted to a
/// String-newtype in v1.1.0). Identity-first: an omitted kind defaults
/// to `direct` and skips the gate — it only fires once a value is
/// supplied. Same contract as `check_marketing_kind` in boss-catalog:
/// permissive when no registry is wired (test path), fail-closed 503
/// when unreachable, 400 on an unregistered code.
async fn check_kind(
    classes_client: Option<&Arc<dyn ClassesClient>>,
    kind: Option<&MessageKind>,
) -> Result<(), Response> {
    let Some(kind) = kind else {
        return Ok(());
    };
    let Some(client) = classes_client else {
        return Ok(());
    };
    let class_ref = ClassRef::new("message", kind.as_str());
    match client.class_exists(&class_ref).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown message kind `{kind}` — register it as a Class \
                 first (subject_kind='message')"
            ),
        )
            .into_response()),
        Err(e) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("classes registry unreachable: {e}"),
        )
            .into_response()),
    }
}

async fn send_message<R: MessageRepository + 'static>(
    State(state): State<Arc<MessageApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<ComposeRequest>,
) -> Response {
    // Security gate: a real session may only send as itself;
    // operator-tier callers may spoof any sender (e.g.,
    // system-authored escalation signals).
    if !is_trusted(&user) && user.id != body.sender_id {
        return (
            StatusCode::FORBIDDEN,
            "sender_id does not match authenticated user",
        )
            .into_response();
    }
    // Only a trusted caller chooses a message's id (backlog 0d4851d1,
    // 2026-12-01). An id anyone may choose tells its sender whether it
    // is held, and the machine's are predictable: a session could take
    // `notify:{step}:{recipient}` first and the notice would collapse
    // into it. Refused before any read, so the answer is the same
    // whether the id is held or free.
    if !is_trusted(&user) && body.id.is_some() {
        return (
            StatusCode::FORBIDDEN,
            "id may be supplied only by an operator-tier caller",
        )
            .into_response();
    }
    // A reply joins its parent's thread, so an untrusted sender must be
    // party to that parent (0d4851d1). One answer for a foreign parent
    // and a missing one, as at every door that acts on one message.
    if let Some(parent) = body.reply_to.as_deref()
        && let Err(refused) = owner_or_trusted(&state, &user, parent, sender_or_recipient).await
    {
        return match refused.status() {
            StatusCode::FORBIDDEN => (
                StatusCode::FORBIDDEN,
                "reply_to names no message you sent or received",
            )
                .into_response(),
            _ => refused,
        };
    }
    // Class-registry gate: a *present* kind must be a registered Class
    // under (subject_kind='message'). An absent kind defaults to
    // `direct` below and is not gated.
    if let Err(resp) = check_kind(state.classes_client.as_ref(), body.kind.as_ref()).await {
        return resp;
    }
    let msg = Message {
        // Caller-supplied deterministic id wins (lets a redelivered
        // notification collapse on ON CONFLICT (id)); otherwise a random
        // id. The fallback is RANDOM, never time-based — two sends in the
        // same instant must get distinct ids.
        id: body
            .id
            .unwrap_or_else(|| format!("msg-{}", uuid::Uuid::new_v4().as_simple())),
        sender_id: body.sender_id,
        recipient_id: body.recipient_id,
        subject: body.subject,
        body: body.body,
        entity_ref: body.entity_ref,
        kind: body.kind.unwrap_or_else(MessageKind::direct),
        sent_at: boss_clock_client::now_from(&state.clock).await,
        read_at: None,
        reply_to: body.reply_to,
        archived_at: None,
    };

    // OUTBOX (phase 2): the adapter records MESSAGE_SENT (full row
    // state, so the rebuilder can reconstruct the projection from
    // this event alone) inside the domain transaction.
    let stamp = event_stamp(&state).await;
    match state.messages.send(&msg, &stamp).await {
        Ok(outcome) => {
            // 201 says a message was created; an id already held created
            // none (0d4851d1). That is a 200, not a 409: a redelivered
            // notice must settle, and its senders read any 2xx as sent.
            let inserted = outcome == SendOutcome::Inserted;
            let status = if inserted {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let said = serde_json::json!({"ok": true, "id": msg.id, "inserted": inserted});
            (status, Json(said)).into_response()
        }
        Err(e) => send_refused(e),
    }
}

/// A send the store refused. A message it cannot hold (a NUL byte, a
/// reply to a message nobody sent) is the caller's 400, not a 500
/// (backlog be459ab9). Every caller of the send and batch doors — the
/// dispatcher's notifiers, the escalation sweep, the inventory restock
/// alert — treats any non-2xx alike, so none changes with it.
fn send_refused(e: MessageError) -> Response {
    match e {
        MessageError::BadRequest(m) => (StatusCode::BAD_REQUEST, m).into_response(),
        e => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn unread_timing_is_recorded_at_its_backend_once_without_changing_authorization() {
        use boss_core::request_latency::{Recorder, RecorderError, Sample, Timing, mount};
        struct Sink(std::sync::Mutex<Vec<Sample>>);
        #[async_trait::async_trait]
        impl Recorder for Sink {
            async fn record(&self, samples: &[Sample]) -> Result<(), RecorderError> {
                self.0.lock().unwrap().extend_from_slice(samples);
                Ok(())
            }
        }
        let sink = std::sync::Arc::new(Sink(std::sync::Mutex::new(Vec::new())));
        let (timing, worker) = Timing::start(
            sink.clone(),
            "messages".into(),
            "fixture".into(),
            std::sync::Arc::new(boss_clock_client::wall_now),
            super::latency_classify,
        );
        let app = mount(test_app(), timing);
        for (actor, expected) in [
            ("emp-001", StatusCode::OK),
            ("other", StatusCode::FORBIDDEN),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/messages/unread/emp-001")
                        .header("x-boss-user", as_user(actor, AccessTier::User))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        worker.shutdown().await;
        let rows = sink.0.lock().unwrap();
        let rows = rows
            .iter()
            .filter(|s| s.class != boss_core::request_latency::Class::Recording)
            .collect::<Vec<_>>();
        assert_eq!(
            rows.len(),
            2,
            "one backend sample per unread request, including refusal; none for health"
        );
        assert!(
            rows.iter().all(|r| r.service == "messages"
                && r.class == boss_core::request_latency::Class::SmallRead)
        );
    }
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use crate::in_memory::InMemoryMessages;
    use crate::types::*;
    use chrono::Utc;

    fn test_message(id: &str, recipient: &str, read: bool) -> Message {
        Message {
            id: id.to_string(),
            sender_id: "sender-001".to_string(),
            recipient_id: recipient.to_string(),
            subject: format!("Subject {id}"),
            body: format!("Body {id}"),
            entity_ref: None,
            kind: MessageKind::DIRECT.into(),
            sent_at: Utc::now(),
            read_at: if read { Some(Utc::now()) } else { None },
            reply_to: None,
            archived_at: None,
        }
    }

    fn test_app() -> Router {
        let messages = Arc::new(InMemoryMessages::new(vec![
            test_message("msg-001", "emp-001", false),
            test_message("msg-002", "emp-001", true),
            test_message("msg-003", "emp-002", false),
        ]));
        router(MessageApiState {
            messages,
            publisher: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
            classes_client: None,
        })
    }

    fn app_with_classes(classes: Arc<dyn ClassesClient>) -> Router {
        let messages = Arc::new(InMemoryMessages::new(vec![]));
        router(MessageApiState {
            messages,
            publisher: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
            classes_client: Some(classes),
        })
    }

    /// The `x-boss-user` a caller presents: `id` at `tier`.
    fn as_user(id: &str, tier: AccessTier) -> String {
        serde_json::to_string(&User {
            id: id.into(),
            role: "platform-admin".into(),
            access_tier: tier,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        })
        .unwrap()
    }

    /// A send as an operator-tier automation — the shape every sibling
    /// that sends on another's behalf now signs with (e84de48e).
    async fn post_send(app: Router, body: serde_json::Value) -> axum::http::Response<Body> {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/messages/send")
                .header("content-type", "application/json")
                .header(
                    "x-boss-user",
                    as_user("automation:escalation-router", AccessTier::Operator),
                )
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    /// A REQUEST WITH NO IDENTITY IS NOT TRUSTED (backlog e84de48e;
    /// David, 2026-09-25). Every scoped door refuses it: reading
    /// someone's inbox or unread count, expiring signals across every
    /// recipient, and sending as anybody. Until this it was taken for a
    /// loopback sibling and admitted to all four.
    #[tokio::test]
    async fn a_request_without_the_identity_header_is_refused() {
        let send = serde_json::json!({
            "sender_id": "automation:escalation-router",
            "recipient_id": "emp-001",
            "subject": "s",
            "body": "b",
        });
        let expire = serde_json::json!({ "entity_path_prefix": "/jobs/j1" });
        for (method, uri, body) in [
            ("GET", "/api/messages/inbox/emp-001", None),
            ("GET", "/api/messages/unread/emp-001", None),
            ("POST", "/api/messages/send", Some(send)),
            ("POST", "/api/messages/expire", Some(expire)),
        ] {
            let mut req = Request::builder().method(method).uri(uri);
            if body.is_some() {
                req = req.header("content-type", "application/json");
            }
            let body = body.map(|b| Body::from(b.to_string())).unwrap_or_default();
            let resp = test_app().oneshot(req.body(body).unwrap()).await.unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        }
    }

    /// The machinery that does sign reads anyone's inbox and sends as a
    /// named automation; a session reads only its own.
    #[tokio::test]
    async fn an_operator_reads_any_inbox_and_a_session_only_its_own() {
        for (user, want) in [
            (
                as_user("automation:dispatcher", AccessTier::Operator),
                StatusCode::OK,
            ),
            (as_user("emp-001", AccessTier::User), StatusCode::OK),
            (as_user("emp-002", AccessTier::User), StatusCode::FORBIDDEN),
        ] {
            let resp = test_app()
                .oneshot(
                    Request::builder()
                        .uri("/api/messages/inbox/emp-001")
                        .header("x-boss-user", user.clone())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), want, "{user}");
        }
    }

    #[tokio::test]
    async fn send_rejected_when_kind_unknown() {
        use boss_classes_client::FakeClassesClient;
        // Registry knows only `signal`; the request asks for `urgent`
        // → 400 with the actionable error message.
        let classes = Arc::new(FakeClassesClient::with(vec![ClassRef::new(
            "message", "signal",
        )])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(classes);
        let resp = post_send(
            app,
            serde_json::json!({
                "sender_id": "emp-1",
                "recipient_id": "emp-2",
                "subject": "hi",
                "body": "there",
                "kind": "urgent",
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(
            body.contains("urgent") && body.contains("subject_kind='message'"),
            "error must name the rejected kind and the registry shape, got: {body}"
        );
    }

    #[tokio::test]
    async fn send_accepts_registered_kind() {
        use boss_classes_client::FakeClassesClient;
        let classes = Arc::new(FakeClassesClient::with(vec![ClassRef::new(
            "message", "signal",
        )])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(classes);
        let resp = post_send(
            app,
            serde_json::json!({
                "sender_id": "emp-1",
                "recipient_id": "emp-2",
                "subject": "hi",
                "body": "there",
                "kind": "signal",
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn send_skips_kind_gate_when_absent() {
        use boss_classes_client::FakeClassesClient;
        // Identity-first: a send with no kind defaults to `direct` and
        // is not gated even with a strict registry wired.
        let classes = Arc::new(FakeClassesClient::with(vec![ClassRef::new(
            "message", "signal",
        )])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(classes);
        let resp = post_send(
            app,
            serde_json::json!({
                "sender_id": "emp-1",
                "recipient_id": "emp-2",
                "subject": "hi",
                "body": "there",
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    /// A message the store cannot hold is the caller's 400 naming the
    /// field, not a 500 (backlog be459ab9): a reply to a message nobody
    /// sent, and a NUL byte in any field.
    #[tokio::test]
    async fn a_send_the_store_refuses_is_a_400_naming_the_field() {
        for (body, field) in [
            (
                serde_json::json!({
                    "sender_id": "emp-1", "recipient_id": "emp-2",
                    "subject": "re", "body": "b", "reply_to": "msg-nobody",
                }),
                "reply_to",
            ),
            (
                serde_json::json!({
                    "sender_id": "emp-1", "recipient_id": "emp-2",
                    "subject": "s\u{0}", "body": "b",
                }),
                "subject",
            ),
        ] {
            let resp = post_send(test_app(), body).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{field}");
            let text = http_body_util::BodyExt::collect(resp.into_body())
                .await
                .unwrap()
                .to_bytes();
            assert!(
                String::from_utf8_lossy(&text).contains(field),
                "{field}: {text:?}"
            );
        }
    }

    #[tokio::test]
    async fn health_ok() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn inbox_returns_messages() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/inbox/emp-001")
                    .header("x-boss-user", as_user("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let msgs: Vec<Message> = serde_json::from_value(page["data"].clone()).unwrap();
        assert_eq!(msgs.len(), 2);
    }

    /// emp-001's own inbox read at `query`: the status and the body.
    async fn own_inbox(query: &str) -> (StatusCode, serde_json::Value) {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/messages/inbox/emp-001{query}"))
                    .header("x-boss-user", as_user("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    /// THE INBOX READ IS BOUNDED (backlog 74da899d, page audit 5477d9eb
    /// GAP 3). It answered every row as a bare array, and the page
    /// filtered them in the browser. Now it is one page of the narrowed
    /// inbox in the `{data, total, limit, offset}` envelope, the total
    /// the narrowing's, and `kinds` counting the WHOLE inbox whatever
    /// the narrowing — the page's header and filter counts. A limit is
    /// clamped to 1..=1000 and defaults to 100; one that is not a
    /// number is the caller's 400, not a silent default.
    #[tokio::test]
    async fn the_inbox_read_is_one_narrowed_page_with_its_total_and_the_kinds() {
        let ids = |v: &serde_json::Value| -> Vec<String> {
            v["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        let whole = serde_json::json!([{"kind": "direct", "all": 2, "unread": 1}]);

        let (status, v) = own_inbox("?limit=1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&v).len(), 1);
        assert_eq!(
            (&v["total"], &v["limit"], &v["offset"]),
            (&2.into(), &1.into(), &0.into())
        );
        assert_eq!(v["kinds"], whole);

        let (_, v) = own_inbox("?limit=1&offset=1").await;
        assert_eq!((ids(&v).len(), &v["total"]), (1, &2.into()));

        let (_, v) = own_inbox("?unread=true").await;
        assert_eq!((ids(&v), &v["total"]), (vec!["msg-001".into()], &1.into()));

        let (_, v) = own_inbox("?kind=direct&unread=true").await;
        assert_eq!((ids(&v), &v["total"]), (vec!["msg-001".into()], &1.into()));

        let (_, v) = own_inbox("?kind=signal").await;
        assert_eq!((ids(&v).len(), &v["total"]), (0, &0.into()));
        assert_eq!(v["kinds"], whole, "the kinds count the whole inbox");

        for (query, limit) in [("", 100), ("?limit=0", 1), ("?limit=5000", 1000)] {
            let (_, v) = own_inbox(query).await;
            assert_eq!(v["limit"], limit, "{query:?}");
        }
        let (status, _) = own_inbox("?limit=lots").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unread_count_ok() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/unread/emp-001")
                    .header("x-boss-user", as_user("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["count"], 1);
    }

    #[tokio::test]
    async fn get_message_found() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/msg-001")
                    .header("x-boss-user", caller("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn get_message_not_found() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .uri("/api/messages/msg-999")
                    .header(
                        "x-boss-user",
                        caller("automation:test", AccessTier::Operator),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn mark_read_ok() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/messages/msg-001/read")
                    .header("x-boss-user", caller("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["ok"], true);
    }

    #[tokio::test]
    async fn delete_message_ok() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/messages/msg-001")
                    .header("x-boss-user", caller("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn delete_message_not_found() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/messages/msg-999")
                    .header(
                        "x-boss-user",
                        caller("automation:test", AccessTier::Operator),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn archive_message_ok() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/messages/msg-001/archive")
                    .header("x-boss-user", caller("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn archive_message_not_found() {
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/messages/msg-999/archive")
                    .header(
                        "x-boss-user",
                        caller("automation:test", AccessTier::Operator),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    // -----------------------------------------------------------------
    // Backlog 4dd10336 (and 1bfb0a4f): the six doors that act on ONE
    // message, or on a batch, checked no caller at all — any session
    // could read, mark, archive or delete anyone's message by id. They
    // now take the rule inbox, unread and send already apply here.
    // -----------------------------------------------------------------

    /// The `x-boss-user` a caller presents: `id` at `tier`. The role is
    /// deliberately NOT `guest`, which this file's `is_trusted` still
    /// admits until e84de48e lands — these tests hold under both.
    fn caller(id: &str, tier: AccessTier) -> String {
        serde_json::to_string(&User {
            id: id.into(),
            role: "employee".into(),
            access_tier: tier,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        })
        .unwrap()
    }

    async fn call(app: Router, method: &str, uri: &str, user: &str) -> StatusCode {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-boss-user", user);
        let body = if uri.ends_with("/batch") {
            req = req.header("content-type", "application/json");
            let batch = vec![test_message("msg-batch", "emp-001", false)];
            Body::from(serde_json::to_string(&batch).unwrap())
        } else {
            Body::empty()
        };
        app.oneshot(req.body(body).unwrap()).await.unwrap().status()
    }

    /// msg-001 is from sender-001 to emp-001; emp-002 is neither.
    const FOREIGN: &str = "emp-002";

    /// A message is read by the two people it passes between: its
    /// recipient or its sender. Anyone else is refused.
    #[tokio::test]
    async fn a_message_and_its_thread_are_read_only_by_its_sender_or_recipient() {
        for uri in ["/api/messages/msg-001", "/api/messages/msg-001/thread"] {
            for (who, tier, want) in [
                (FOREIGN, AccessTier::User, StatusCode::FORBIDDEN),
                ("emp-001", AccessTier::User, StatusCode::OK),
                ("sender-001", AccessTier::User, StatusCode::OK),
                ("automation:test", AccessTier::Operator, StatusCode::OK),
            ] {
                let got = call(test_app(), "GET", uri, &caller(who, tier)).await;
                assert_eq!(got, want, "GET {uri} as {who}");
            }
        }
    }

    /// Marking read, archiving and deleting change the RECIPIENT's
    /// inbox, so only the recipient may — the sender may not, and
    /// neither may anyone else.
    #[tokio::test]
    async fn only_the_recipient_marks_read_archives_or_deletes_a_message() {
        for (method, uri, ok) in [
            ("POST", "/api/messages/msg-001/read", StatusCode::OK),
            (
                "POST",
                "/api/messages/msg-001/archive",
                StatusCode::NO_CONTENT,
            ),
            ("DELETE", "/api/messages/msg-001", StatusCode::NO_CONTENT),
        ] {
            for (who, tier, want) in [
                (FOREIGN, AccessTier::User, StatusCode::FORBIDDEN),
                ("sender-001", AccessTier::User, StatusCode::FORBIDDEN),
                ("emp-001", AccessTier::User, ok),
                ("automation:test", AccessTier::Operator, ok),
            ] {
                let got = call(test_app(), method, uri, &caller(who, tier)).await;
                assert_eq!(got, want, "{method} {uri} as {who}");
            }
        }
    }

    /// A refusal comes before the write: the message a foreign caller
    /// tried to mark, archive and delete is still there, unread and
    /// unarchived, when its owner looks.
    #[tokio::test]
    async fn a_refused_write_leaves_the_message_as_it_was() {
        let app = test_app();
        let foreign = caller(FOREIGN, AccessTier::User);
        for (method, uri) in [
            ("POST", "/api/messages/msg-001/read"),
            ("POST", "/api/messages/msg-001/archive"),
            ("DELETE", "/api/messages/msg-001"),
        ] {
            let got = call(app.clone(), method, uri, &foreign).await;
            assert_eq!(got, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/messages/msg-001")
                    .header("x-boss-user", caller("emp-001", AccessTier::User))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let msg: Message = serde_json::from_slice(&body).unwrap();
        assert!(msg.read_at.is_none(), "a refused mark-read marked it");
        assert!(msg.archived_at.is_none(), "a refused archive archived it");
    }

    /// A caller that is not trusted cannot show it owns a message that
    /// is not there, so it is refused rather than told whether the id
    /// exists; a trusted caller still gets the 404.
    #[tokio::test]
    async fn an_untrusted_caller_is_refused_a_message_that_does_not_exist() {
        for (method, uri) in [
            ("GET", "/api/messages/msg-999"),
            ("GET", "/api/messages/msg-999/thread"),
            ("POST", "/api/messages/msg-999/read"),
            ("POST", "/api/messages/msg-999/archive"),
            ("DELETE", "/api/messages/msg-999"),
        ] {
            let got = call(test_app(), method, uri, &caller(FOREIGN, AccessTier::User)).await;
            assert_eq!(got, StatusCode::FORBIDDEN, "{method} {uri}");
        }
    }

    // -----------------------------------------------------------------
    // Backlog 0d4851d1: the thread door gated on the root alone and
    // returned every reply; send never asked whose message a reply_to
    // named, and took a message id from anyone.
    // -----------------------------------------------------------------

    /// The root, and a reply to it that went from its sender to a third
    /// person.
    fn app_with_an_aside() -> (Router, Arc<InMemoryMessages>) {
        let aside = Message {
            reply_to: Some("msg-001".into()),
            ..test_message("msg-aside", "emp-003", false)
        };
        let repo = Arc::new(InMemoryMessages::new(vec![
            test_message("msg-001", "emp-001", false),
            aside,
        ]));
        let app = router(MessageApiState {
            messages: repo.clone(),
            publisher: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
            classes_client: None,
        });
        (app, repo)
    }

    /// POST `body` to the send door as `user`: the status and the text.
    async fn send_as(app: &Router, user: &str, body: &serde_json::Value) -> (StatusCode, String) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/messages/send")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let text = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    /// The thread door answers the messages the caller sent or received;
    /// a trusted caller reads the whole thread.
    #[tokio::test]
    async fn a_thread_shows_a_caller_only_the_messages_it_sent_or_received() {
        for (who, tier, want) in [
            ("emp-001", AccessTier::User, vec!["msg-001"]),
            ("sender-001", AccessTier::User, vec!["msg-001", "msg-aside"]),
            (
                "automation:test",
                AccessTier::Operator,
                vec!["msg-001", "msg-aside"],
            ),
        ] {
            let (app, _) = app_with_an_aside();
            let resp = app
                .oneshot(
                    Request::builder()
                        .uri("/api/messages/msg-001/thread")
                        .header("x-boss-user", caller(who, tier))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{who}");
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let mut got: Vec<String> = serde_json::from_slice::<Vec<Message>>(&body)
                .unwrap()
                .into_iter()
                .map(|m| m.id)
                .collect();
            got.sort();
            assert_eq!(got, want, "{who}");
        }
        // The third person holds the reply, not the thread it answers.
        let (app, _) = app_with_an_aside();
        let third = caller("emp-003", AccessTier::User);
        let got = call(app, "GET", "/api/messages/msg-001/thread", &third).await;
        assert_eq!(got, StatusCode::FORBIDDEN);
    }

    /// A reply goes onto a message its sender sent or received. A foreign
    /// one and a missing one get ONE answer, so the refusal tells no one
    /// which ids exist; a trusted caller is not asked.
    #[tokio::test]
    async fn a_reply_is_refused_onto_a_message_its_sender_is_not_party_to() {
        let reply = |from: &str, to: &str, parent: &str| {
            serde_json::json!({
                "sender_id": from, "recipient_id": to,
                "subject": "re", "body": "b", "reply_to": parent,
            })
        };
        let mut refusals = std::collections::BTreeSet::new();
        for parent in ["msg-001", "msg-nobody", "", "msg-001\u{0}"] {
            let (app, repo) = app_with_an_aside();
            let body = reply(FOREIGN, "emp-001", parent);
            let (status, text) = send_as(&app, &caller(FOREIGN, AccessTier::User), &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{parent:?}");
            assert!(text.contains("reply_to"), "{parent:?}: {text}");
            assert!(repo.recorded_events().is_empty(), "{parent:?}");
            refusals.insert(text);
        }
        assert_eq!(refusals.len(), 1, "one answer: {refusals:?}");

        // Party to the reply is not party to the message it answers.
        let (app, _) = app_with_an_aside();
        let third = caller("emp-003", AccessTier::User);
        let (status, _) = send_as(&app, &third, &reply("emp-003", "emp-001", "msg-001")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for (who, to, parent) in [
            ("emp-001", "sender-001", "msg-001"),
            ("sender-001", "emp-001", "msg-001"),
            ("emp-003", "sender-001", "msg-aside"),
        ] {
            let user = caller(who, AccessTier::User);
            let (status, text) = send_as(&app, &user, &reply(who, to, parent)).await;
            assert_eq!(status, StatusCode::CREATED, "{who} onto {parent}: {text}");
        }
        let machine = caller("automation:test", AccessTier::Operator);
        let (status, _) = send_as(&app, &machine, &reply("emp-9", "emp-001", "msg-001")).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    /// Only a trusted caller chooses a message's id. Anyone else naming
    /// one is refused the same whether it is held or free, and the id the
    /// dispatcher will use stays free for its notice. An absent or null
    /// id is minted, as ever.
    #[tokio::test]
    async fn only_a_trusted_caller_chooses_a_message_id() {
        let notice = "notify:step-1:emp-001";
        let body = |from: &str, id: serde_json::Value| {
            serde_json::json!({
                "id": id, "sender_id": from, "recipient_id": "emp-001",
                "subject": "s", "body": "b",
            })
        };
        let (app, repo) = app_with_an_aside();
        let user = caller(FOREIGN, AccessTier::User);
        let mut refusals = std::collections::BTreeSet::new();
        for id in ["msg-001", notice, ""] {
            let (status, text) = send_as(&app, &user, &body(FOREIGN, id.into())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{id:?}: {text}");
            refusals.insert(text);
        }
        assert_eq!(refusals.len(), 1, "one answer: {refusals:?}");
        assert!(repo.recorded_events().is_empty());

        let machine = caller("rule:notify-on-step-ready", AccessTier::Operator);
        let sent = body("automation:dispatcher", notice.into());
        assert_eq!(send_as(&app, &machine, &sent).await.0, StatusCode::CREATED);
        let held = repo.message_by_id(notice).await.unwrap().expect("held");
        assert_eq!(held.sender_id, "automation:dispatcher");

        let minted = body(FOREIGN, serde_json::Value::Null);
        assert_eq!(send_as(&app, &user, &minted).await.0, StatusCode::CREATED);
    }

    /// A send on an id already held answers 200 and says it inserted
    /// nothing — it answered the 201 a new message gets. Still a 2xx: a
    /// redelivered notice must settle, and every sender reads any 2xx as
    /// sent.
    #[tokio::test]
    async fn a_send_on_a_held_id_is_not_answered_created() {
        let (app, repo) = app_with_an_aside();
        let machine = caller("rule:notify-on-step-ready", AccessTier::Operator);
        let body = serde_json::json!({
            "id": "notify:step-1:emp-001", "sender_id": "automation:dispatcher",
            "recipient_id": "emp-001", "subject": "s", "body": "b",
        });
        for (status, inserted) in [
            (StatusCode::CREATED, true),
            (StatusCode::OK, false),
            (StatusCode::OK, false),
        ] {
            let (got, text) = send_as(&app, &machine, &body).await;
            assert_eq!(got, status, "{text}");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                serde_json::json!({
                    "ok": true, "id": "notify:step-1:emp-001", "inserted": inserted,
                }),
            );
        }
        assert_eq!(repo.recorded_events().len(), 1);
    }

    /// A batch counts the rows it inserted, not the ones it was handed.
    #[tokio::test]
    async fn a_batch_counts_the_messages_it_inserted() {
        let machine = caller("automation:test", AccessTier::Operator);
        let batch = vec![
            test_message("msg-001", "emp-001", false),
            test_message("msg-new", "emp-001", false),
        ];
        let resp = test_app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/messages/batch")
                    .header("content-type", "application/json")
                    .header("x-boss-user", machine)
                    .body(Body::from(serde_json::to_string(&batch).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let said: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(said["inserted"], 1);
    }

    /// The batch door writes messages as anybody to anybody — a bulk
    /// import and sim-seed door, like expire — so it is trusted-only.
    #[tokio::test]
    async fn only_a_trusted_caller_posts_a_batch() {
        for (who, tier, want) in [
            ("emp-001", AccessTier::User, StatusCode::FORBIDDEN),
            ("automation:test", AccessTier::Operator, StatusCode::OK),
        ] {
            let got = call(
                test_app(),
                "POST",
                "/api/messages/batch",
                &caller(who, tier),
            )
            .await;
            assert_eq!(got, want, "batch as {who}");
        }
    }
}
