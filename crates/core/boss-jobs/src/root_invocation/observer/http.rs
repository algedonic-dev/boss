//! The observer grant door: `POST /api/jobs/observer-grants`, the jobs-API
//! write behind the `grant-lifecycle-observer` ops verb (design 38d4db5b
//! Q2, answered as proposed by David 2026-12-08 14:47Z; backlog 7bfa8db1).
//!
//! MOUNTED IN boss-jobs-api SINCE ITS INGRESS LANDED (2026-12-10). It was
//! unmounted on review 29f9265c F1 (2026-12-09): the caller is the
//! request's `CurrentUser`, the identity in `x-boss-user`, asserted by any
//! holder of the shared machine token, which every agent door holds, and
//! Q2 asks the write for more than an asserted name — a verified grantor
//! isolated from the executors it grants for, and the first grants bound
//! to the request David approved with his passkey. Both are now judged
//! at the write: the body names that request (an `ops-request` for verb
//! `grant-lifecycle-observer`, [`super::grant_approval`]), and the writer
//! reads it under lock, judges it, judges its approvers as the grantor
//! and spends it once in the grant's own transaction
//! ([`PgObserverGrantWriter::grant`]). And the verb is in the ops
//! allowlist (`infra/ops/verbs/grant-lifecycle-observer.json`): its plan
//! is what the passkey signs, and its argv is the runner's one call to
//! this door, naming the request it runs. The pin
//! `the_observer_grant_door_waits_for_its_ingress` (boss-testing) holds
//! the door to that one mount, and only beside that verb.
//!
//! WHY. Car 08b9d676 landed the grant's rule (`judge_grant`) and its evented
//! write (`PgObserverGrantWriter`), and nothing called them: 38d4db5b Q2
//! owes a door a platform-admin seat writes through, refused for any actor
//! that is itself a registered executor of the adapter it grants. This is
//! that door, and it owns the two reads the writer leaves to its caller:
//! who is asking, and who the adapter's executors are.
//!
//! WHO MAY. An operator-tier caller holding `platform-admin`, the role the
//! design names — and the request's actor, read from `x-boss-user` after
//! the login door has rewritten an alias to its agent, is the grantor the
//! judgement refuses and the actor the fact records. The executors are read
//! afresh from [`AdapterExecutors`] (every registered agent, see
//! [`super::EveryRegisteredAgent`]), never from the body, so a registered
//! agent is refused here even when its row holds platform-admin: the first
//! grants ride the ops runner on a request David approves with his passkey
//! (38d4db5b Q2), which is a platform-admin seat and no agent.
//!
//! WHAT A REQUEST CHOOSES: the adapter and the approval, and nothing else.
//! The body is `{"adapter": "<name>", "approval": "<ops-request id>"}`
//! under `deny_unknown_fields`; the observer it grants is the adapter's own
//! credential actor (`automation:observer:<adapter>`), named by the
//! judgement, never the request, and the approval must sign exactly that
//! pair.
//!
//! WHAT IT DOES NOT CLOSE. The identity in `x-boss-user` is still asserted
//! by a machine-token holder, as on every operator door (see the login
//! door's own note, `crate::agents::door`), so it only narrows: the grantor
//! the write rests on is the approval's passkey. Whoever holds an unspent
//! approval may file it, once, for exactly the grant it signs — including
//! outside the runner's own approval window and plan re-render, which the
//! runner applies before it calls and this door does not repeat; what such
//! a filer can write is still only the grant the owner signed. A grant
//! moves no live executor: it lets its observer file at the attestation
//! intake (`super::intake`, mounted 2026-12-15), and as of that day no
//! observer runs and no admission reads an attestation.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use boss_core::actor::ActorId;
use boss_core::publisher::EventStamp;
use boss_core::roles::PLATFORM_ADMIN_ROLE;
use boss_policy_client::CurrentUser;
use serde::Deserialize;
use serde_json::json;

use super::AdapterExecutors;
use super::postgres::{GRANTED_KIND, GrantOutcome, PgObserverGrantWriter};
use crate::root_invocation::OwnershipError;
use crate::trust::is_trusted;

/// Under `/api/jobs/` so every door that routes the jobs API by path
/// already reaches it, as the observer credential's whoami does. The route
/// below spells it as a literal, because the request-latency inventory pin
/// reads owner write routes by their literal path; the tests post to this
/// constant, so the two cannot drift apart unnoticed.
pub const GRANTS_PATH: &str = "/api/jobs/observer-grants";

pub struct ObserverGrantsApiState {
    pub writer: PgObserverGrantWriter,
    pub executors: Arc<dyn AdapterExecutors>,
}

pub fn router(state: ObserverGrantsApiState) -> Router {
    Router::new()
        .route("/api/jobs/observer-grants", post(grant))
        .with_state(Arc::new(state))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantBody {
    adapter: String,
    /// The `ops-request` whose approve step the owner's passkey signed over
    /// this grant (the runner hands it as `OPS_REQUEST_ID`).
    approval: uuid::Uuid,
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "outcome": "refused", "why": why }))).into_response()
}

/// Every refusal before the writer writes nothing; the writer's own
/// errors say what they guarantee (`PgObserverGrantWriter::grant`).
async fn grant(
    State(state): State<Arc<ObserverGrantsApiState>>,
    CurrentUser(user): CurrentUser,
    body: Result<Json<GrantBody>, JsonRejection>,
) -> Response {
    if !is_trusted(&user) || user.role != PLATFORM_ADMIN_ROLE {
        return refused(
            StatusCode::FORBIDDEN,
            "an observer grant is written by a platform-admin seat at operator tier",
        );
    }
    let Some(grantor) = user.ambient_actor() else {
        return refused(StatusCode::FORBIDDEN, "the caller names no actor");
    };
    // The rejection's text quotes the body; nothing of it is echoed.
    let Ok(Json(body)) = body else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the body is {\"adapter\": \"<registered harness adapter>\", \"approval\": \
             \"<the approved grant-lifecycle-observer ops-request id>\"} and nothing else",
        );
    };
    let approval = body.approval;
    let executors = match state.executors.of(&body.adapter).await {
        Ok(executors) => executors,
        Err(_) => {
            return refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "the adapter's executors could not be read; nothing was granted",
            );
        }
    };
    let stamp = EventStamp::new("jobs", grantor);
    let observer = crate::observer_credential::actor_of(&body.adapter).to_string();
    let answer = |status: StatusCode, outcome: &str, approved_by: Option<&[ActorId]>| {
        (
            status,
            Json(json!({
                "outcome": outcome,
                "observer": observer,
                "adapters": [body.adapter],
                "approval": approval,
                "approved_by": approved_by,
                "kind": GRANTED_KIND,
            })),
        )
            .into_response()
    };
    // The approvers whose passkey may approve: the one list, read once
    // (`crate::publish_passkey::approvers()`, as the tier door reads it).
    let approvers = crate::publish_passkey::approvers();
    let written = state
        .writer
        .grant(&body.adapter, approval, &approvers, &executors, &stamp)
        .await;
    match written {
        Ok(GrantOutcome::Granted { approved_by }) => {
            answer(StatusCode::CREATED, "granted", Some(&approved_by))
        }
        Ok(GrantOutcome::AlreadyGranted) => answer(StatusCode::OK, "already-granted", None),
        Ok(GrantOutcome::NotApproved(why)) => refused(
            StatusCode::FORBIDDEN,
            &format!(
                "approval {approval} is not the platform owner's passkey approval of granting \
                 {observer} to observe {}: {why}. A grant stands on that approval (design \
                 38d4db5b Q2); nothing was written",
                body.adapter
            ),
        ),
        Ok(GrantOutcome::Spent { on }) => refused(
            StatusCode::FORBIDDEN,
            &format!(
                "approval {approval} was already spent granting {on}, and an approval grants \
                 once: a grant needs a new approval. Nothing was written"
            ),
        ),
        Err(OwnershipError::GrantorNotIsolated) => refused(
            StatusCode::FORBIDDEN,
            "a registered executor of the adapter, or a lifecycle observer, may not grant its \
             observer, as the filing seat or as the approval's signer",
        ),
        Err(OwnershipError::ObserverNotIsolated) => refused(
            StatusCode::CONFLICT,
            "the adapter's observer is itself a registered executor; nothing was granted",
        ),
        Err(OwnershipError::Invalid) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "refused, nothing written: an adapter no credential can present, an empty executor \
             registry, a standing row naming other adapters, or a registry at its bound",
        ),
        Err(OwnershipError::CommitUnknown(event)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "outcome": "unknown",
                "why": "the commit was not acknowledged; grant again: already-granted means it landed",
                "event": event,
            })),
        )
            .into_response(),
        Err(OwnershipError::Unavailable) => refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the grant registry could not be written; nothing was granted",
        ),
        Err(other) => {
            tracing::error!(error = %other, "an observer grant answered an error the door does not name");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "the grant was refused")
        }
    }
}

#[cfg(test)]
mod tests {
    // The observer grant door, against a private TestDb, never production.

    use super::*;
    use crate::agents::InMemoryAgents;
    use crate::root_invocation::OwnershipError;
    use crate::root_invocation::observer::grant_approval::APPROVAL_KIND;
    use crate::root_invocation::observer::postgres::tests::{
        approval_packet, approved, grant_request as request,
    };
    use crate::root_invocation::observer::postgres::{GRANTED_KIND, PgObserverGrants};
    use crate::root_invocation::observer::{EveryRegisteredAgent, ObserverGrant, ObserverGrants};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use boss_core::actor::ActorId;
    use boss_policy_client::{AccessTier, User};
    use boss_testing::TestDb;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use uuid::Uuid;

    const ADAPTER: &str = "fixture-factory-loop";
    const AGENT: &str = "agent-fixture-root";
    const ALIAS: &str = "fixture-root@agents.example";

    fn agents() -> Arc<InMemoryAgents> {
        Arc::new(InMemoryAgents::new().with_agent(AGENT, [ALIAS]))
    }

    fn app_with(db: &TestDb, executors: Arc<dyn AdapterExecutors>) -> Router {
        router(ObserverGrantsApiState {
            writer: PgObserverGrantWriter::new(db.pool.clone()),
            executors,
        })
    }

    fn app(db: &TestDb) -> Router {
        app_with(db, Arc::new(EveryRegisteredAgent::new(agents())))
    }

    fn header(id: &str, role: &str, tier: AccessTier) -> String {
        serde_json::to_string(&User {
            id: id.into(),
            role: role.into(),
            access_tier: tier,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            department: None,
        })
        .unwrap()
    }

    /// A platform-admin seat at operator tier that is no registered agent: the
    /// ops runner a passkey-approved request runs as.
    fn admin() -> String {
        header(
            "automation:ops-runner",
            "platform-admin",
            AccessTier::Operator,
        )
    }

    fn post_grant(user: Option<&str>, body: Value) -> Request<Body> {
        let mut req = Request::post(GRANTS_PATH).header("content-type", "application/json");
        if let Some(user) = user {
            req = req.header("x-boss-user", user);
        }
        req.body(Body::from(body.to_string())).unwrap()
    }

    async fn send(app: Router, req: Request<Body>) -> (StatusCode, Value) {
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, body)
    }

    /// (grant rows, grant facts) as PostgreSQL holds them.
    async fn written(db: &TestDb) -> (i64, i64) {
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_observer_grants")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
            .bind(GRANTED_KIND)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        (rows, facts)
    }

    fn observer() -> ActorId {
        crate::observer_credential::actor_of(ADAPTER)
    }

    fn body(adapter: &str, approval: Uuid) -> Value {
        json!({ "adapter": adapter, "approval": approval })
    }

    /// Spent approvals, as PostgreSQL holds them.
    async fn spent(db: &TestDb) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_observer_grant_approvals")
            .fetch_one(&db.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_platform_admin_seat_grants_one_adapter_as_one_row_and_one_fact() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let (status, answer) = send(
            app(&db),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        assert_eq!(answer["outcome"], "granted");
        assert_eq!(answer["observer"], json!(observer().to_string()));
        assert_eq!(answer["adapters"], json!([ADAPTER]));
        assert_eq!(answer["approved_by"], json!(["emp-david"]));
        assert_eq!(written(&db).await, (1, 1));
        assert_eq!(spent(&db).await, 1);
        assert_eq!(
            PgObserverGrants::new(db.pool.clone()).current().await,
            Ok(vec![ObserverGrant {
                observer: observer(),
                adapters: vec![ADAPTER.into()],
            }])
        );
        // The fact names the seat that filed it, the approval it spent and
        // the owner whose passkey is the grantor.
        let (actor, spent_on, by): (String, String, Value) = sqlx::query_as(
            "SELECT payload->>'_actor', payload->>'approval', payload->'approved_by' \
             FROM event_outbox WHERE kind = $1",
        )
        .bind(GRANTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(actor, "automation:ops-runner");
        assert_eq!(spent_on, approval.to_string());
        assert_eq!(by, json!(["emp-david"]));
    }

    #[tokio::test]
    async fn the_same_grant_again_answers_already_granted_and_writes_nothing() {
        // A retry after an unacknowledged commit carries the same approval.
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let first = send(
            app(&db),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
        let (status, answer) = send(
            app(&db),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["outcome"], "already-granted");
        assert_eq!(written(&db).await, (1, 1));
        assert_eq!(spent(&db).await, 1);
    }

    /// Q2: the grant stands on the owner's passkey approval of exactly it,
    /// judged from the record at the write; an asserted platform-admin seat
    /// alone writes nothing.
    #[tokio::test]
    async fn a_grant_without_the_owners_approval_of_it_writes_nothing() {
        let db = TestDb::new().await;
        let mut unsigned_request = request(ADAPTER);
        unsigned_request["plan"] = json!("edited after the ceremony\n");
        let cases = [
            ("no packet", Uuid::new_v4()),
            ("another adapter", approved(&db, "app-conversation").await),
            (
                "a tier approval",
                approval_packet(
                    &db,
                    crate::agents::tier_approval::TIER_APPROVAL_KIND,
                    request(ADAPTER),
                    "presence",
                )
                .await,
            ),
            (
                "no passkey",
                approval_packet(&db, APPROVAL_KIND, request(ADAPTER), "session").await,
            ),
        ];
        for (case, approval) in cases {
            let (status, answer) = send(
                app(&db),
                post_grant(Some(&admin()), body(ADAPTER, approval)),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {answer}");
            assert_eq!(answer["outcome"], "refused", "{case}: {answer}");
            assert!(
                answer["why"]
                    .as_str()
                    .is_some_and(|why| why.contains(&approval.to_string())),
                "{case}: {answer}"
            );
        }
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    /// Spent once: an approval that granted is spent in the grant's own
    /// transaction, so the same approval grants nothing again even once
    /// the row it wrote is gone (a revoke, when one exists).
    #[tokio::test]
    async fn an_approval_grants_once() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let first = send(
            app(&db),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
        sqlx::query("DELETE FROM root_lifecycle_observer_grants")
            .execute(&db.pool)
            .await
            .unwrap();
        let (status, answer) = send(
            app(&db),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert!(
            answer["why"]
                .as_str()
                .is_some_and(|why| why.contains("already spent")),
            "{answer}"
        );
        assert_eq!(written(&db).await, (0, 1));
        assert_eq!(spent(&db).await, 1);
    }

    struct Executes(Vec<ActorId>);

    #[async_trait]
    impl AdapterExecutors for Executes {
        async fn of(&self, _adapter: &str) -> Result<Vec<ActorId>, OwnershipError> {
            Ok(self.0.clone())
        }
    }

    /// The approvers are the verified grantor, so `judge_grant` refuses an
    /// approver who is a registered executor of the adapter, whoever files.
    #[tokio::test]
    async fn an_approver_who_executes_the_adapter_grants_nothing() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let executors = Arc::new(Executes(vec![
            AGENT.parse().unwrap(),
            "emp-david".parse().unwrap(),
        ]));
        let (status, answer) = send(
            app_with(&db, executors),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    #[tokio::test]
    async fn a_registered_agent_is_refused_by_id_and_by_alias_even_as_platform_admin() {
        // The pod's doors send platform-admin at operator tier for an agent
        // whose row holds that role; holding it does not make the agent isolated
        // from the roots an observer attests, even carrying a real approval.
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        for id in [AGENT, ALIAS] {
            let caller = header(id, "platform-admin", AccessTier::Operator);
            let (status, answer) =
                send(app(&db), post_grant(Some(&caller), body(ADAPTER, approval))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{id}: {answer}");
        }
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    #[tokio::test]
    async fn a_lifecycle_observer_cannot_grant() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let caller = header(
            &observer().to_string(),
            "platform-admin",
            AccessTier::Operator,
        );
        let (status, answer) =
            send(app(&db), post_grant(Some(&caller), body(ADAPTER, approval))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    #[tokio::test]
    async fn only_a_platform_admin_at_operator_tier_reaches_the_writer() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let below = [
            Some(header(
                "automation:ops-runner",
                "platform-admin",
                AccessTier::User,
            )),
            Some(header(
                "automation:ops-runner",
                "audit-readonly",
                AccessTier::Auditor,
            )),
            Some(header(
                "automation:ops-runner",
                "engineering-agent",
                AccessTier::Operator,
            )),
            None,
        ];
        for caller in below {
            let (status, answer) = send(
                app(&db),
                post_grant(caller.as_deref(), body(ADAPTER, approval)),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?}: {answer}");
        }
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    struct Unreadable;

    #[async_trait]
    impl AdapterExecutors for Unreadable {
        async fn of(&self, _adapter: &str) -> Result<Vec<ActorId>, OwnershipError> {
            Err(OwnershipError::Unavailable)
        }
    }

    #[tokio::test]
    async fn an_unread_or_empty_executor_registry_grants_nothing() {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        let (status, answer) = send(
            app_with(&db, Arc::new(Unreadable)),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
        // An empty registry is as likely an unread one as an estate with no
        // agents: judge_grant refuses it.
        let empty = Arc::new(EveryRegisteredAgent::new(Arc::new(InMemoryAgents::new())));
        let (status, answer) = send(
            app_with(&db, empty),
            post_grant(Some(&admin()), body(ADAPTER, approval)),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    #[tokio::test]
    async fn a_request_chooses_only_the_adapter_and_its_approval() {
        // The observer and the executors are the door's to read; a body naming
        // either, naming no approval, or an adapter no credential could
        // present, is refused.
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        for body in [
            json!({ "adapter": ADAPTER, "approval": approval, "observer": "automation:someone" }),
            json!({ "adapter": ADAPTER, "approval": approval, "executors": [] }),
            json!({}),
            json!({ "adapter": ADAPTER }),
            json!({ "adapter": ADAPTER, "approval": "not-a-packet-id" }),
            json!({ "adapter": "Not An Adapter", "approval": approval }),
            json!({ "adapter": "", "approval": approval }),
        ] {
            let (status, answer) = send(app(&db), post_grant(Some(&admin()), body.clone())).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        }
        assert_eq!(written(&db).await, (0, 0));
        assert_eq!(spent(&db).await, 0);
    }

    #[tokio::test]
    async fn every_registered_agent_is_an_executor_by_id_and_alias() {
        let registry = Arc::new(
            InMemoryAgents::new()
                .with_agent(AGENT, [ALIAS])
                .with_agent("agent-fixture-other", []),
        );
        let executors = EveryRegisteredAgent::new(registry)
            .of(ADAPTER)
            .await
            .unwrap();
        for actor in [AGENT, ALIAS, "agent-fixture-other"] {
            let actor: ActorId = actor.parse().unwrap();
            assert!(executors.contains(&actor), "{actor} missing: {executors:?}");
        }
    }
}
