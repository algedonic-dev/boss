//! Who may write the inventory service, and who a write is recorded as:
//! the caller that SIGNED the request, never one its body or query names
//! (backlogs bfc23f84, the vendor CRM; 134b88e6, the rest).
//!
//! WHY. Measured 2026-12-01 at origin/main a5f57b29: the seven writes of
//! [`super::http`] took no caller, so any session that reached the
//! service could write or remove a vendor's contacts, interactions,
//! account team and contracts. An interaction's author and who removed
//! one were the body's own `actor_id` and `deleted_by`, so either could
//! be anyone; and with no publisher wired every fact here was
//! `automation:platform`'s. The thirteen writes of `crate::http` took the
//! caller and asked nothing of it, and an unsigned one was recorded as
//! `automation:platform`. Twelve ask here now; `PUT orders/{id}/status`
//! does not, because the Finance approvals tab offers its button to roles
//! that hold no grant on the pair it would ask (134b88e6).
//!
//! POLICY IS ASKED FIRST, for the pair the door names, all of them on
//! resources the platform ships:
//!
//! - `create`, `update`, `delete` on `purchase-order`, what a company
//!   buys. A vendor and its bills have no resource of their own. In the
//!   CRM a contact, an interaction, a seat on the account team or a
//!   contract is part of a vendor's record, so writing or removing one is
//!   the one `update` — the answer boss-accounts gave the same records of
//!   an account (00c4d687). Posting a bill is `create` though the same
//!   POST also approves and pays one it names again; settling the
//!   approved ones is `update`.
//! - `update` on `part`, for stock: the batch upsert, consume, receive.
//! - `create` on `ledger`, for absorbing overhead, which posts a journal
//!   entry of the caller's own accounts and amount, as the ledger's own
//!   entry doors ask.
//!
//! Only a grant at scope `all` is admitted: no door here has a row
//! predicate, so a narrower one is refused saying so.
//!
//! THEN THE SIGNER. The row, the fact and its stamp name the signed
//! caller, in the one spelling `User::ambient_actor` gives. A request
//! naming anyone else under [`KEYS`], in its query or its body, is
//! refused 422; naming the signer (in the log's spelling or the id it
//! signed with) or no one is admitted. A request no one signed is refused
//! 401, whatever role it presents. The sim is no exception: it writes for
//! an employee by signing as one.
//!
//! The rule is the ledger's (`http::author`), and boss-accounts holds the
//! same one (af409641). Each module holds its own copy; one shared rule is
//! a follow-up, not this module's to move.

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequest, Query, Request};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, RequestExt};
use boss_core::actor::ActorId;
use boss_policy_client::{Decision, Pair, PolicyClient, Scope, User};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The keys these doors were told an actor under: an interaction's
/// author, and who removed one. Both are judged at every door.
const KEYS: [&str; 2] = ["actor_id", "deleted_by"];

/// Who a request says wrote it: each of [`KEYS`] its query, or its JSON
/// body or an element of an array body, carries. A null names no one. As
/// an extractor it is for a write that takes no body: nothing else reads
/// one there, so a body that is not JSON says nothing.
#[derive(Debug)]
pub(crate) struct Claims(Vec<(&'static str, Value)>);

impl Claims {
    fn in_query(uri: &Uri) -> Result<Self, QueryRejection> {
        let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(uri)?;
        Ok(Self(
            pairs
                .into_iter()
                .filter_map(|(key, said)| {
                    let key = KEYS.into_iter().find(|k| *k == key)?;
                    Some((key, Value::String(said)))
                })
                .collect(),
        ))
    }

    fn and_in_body(mut self, body: &Value) -> Self {
        let elements = match body {
            Value::Array(elements) => elements.as_slice(),
            one => std::slice::from_ref(one),
        };
        self.0.extend(
            elements
                .iter()
                .flat_map(|element| KEYS.into_iter().map(move |key| (key, element.get(key))))
                .filter_map(|(key, said)| Some((key, said?.clone())))
                .filter(|(_, said)| !said.is_null()),
        );
        self
    }
}

impl<S: Send + Sync> FromRequest<S> for Claims {
    type Rejection = Response;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Response> {
        let claims = Self::in_query(req.uri()).map_err(IntoResponse::into_response)?;
        let body: Bytes = req.extract().await.map_err(IntoResponse::into_response)?;
        Ok(match serde_json::from_slice(&body) {
            Ok(body) => claims.and_in_body(&body),
            Err(_) => claims,
        })
    }
}

/// A write's JSON body, and who the request says wrote it.
#[derive(Debug)]
pub(crate) struct Claimed<T>(pub T, pub Claims);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Claimed<T> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        let claims = Claims::in_query(req.uri()).map_err(IntoResponse::into_response)?;
        let Json(body) = Json::<Value>::from_request(req, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let claims = claims.and_in_body(&body);
        match serde_json::from_value(body) {
            Ok(body) => Ok(Self(body, claims)),
            Err(e) => Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("Failed to deserialize the JSON body into the target type: {e}"),
            )
                .into_response()),
        }
    }
}

/// What every write asks before anything else: that policy grants `user`
/// `control`, and who it is then recorded as — or the response that
/// refuses. A policy service that cannot answer refuses.
pub(crate) async fn signed_write(
    policy: &dyn PolicyClient,
    user: &User,
    control: Pair,
    claims: &Claims,
) -> Result<ActorId, Response> {
    match policy.ask(user, control).await {
        Ok(Decision::Allow { scope: Scope::All }) => {
            signer(user, claims).map_err(IntoResponse::into_response)
        }
        Ok(Decision::Allow { scope }) => Err((
            StatusCode::FORBIDDEN,
            format!(
                "{} on {} is granted to role {} only at scope {}; this door has no row \
                 predicate, so only scope all admits it",
                control.action().as_str(),
                control.resource_name(),
                user.role,
                scope.to_db_string()
            ),
        )
            .into_response()),
        Ok(Decision::Deny { reason }) => Err((StatusCode::FORBIDDEN, reason).into_response()),
        Err(e) => Err(e.into_response()),
    }
}

/// Why a write has no actor to be recorded as.
enum Refused {
    Unsigned,
    NamesAnother {
        key: &'static str,
        said: Value,
        signed_as: String,
    },
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Unsigned => (
                StatusCode::UNAUTHORIZED,
                "an inventory write is recorded as the actor that signs it, and no one \
                 signed this one",
            )
                .into_response(),
            Self::NamesAnother {
                key,
                said,
                signed_as,
            } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": "an inventory write is recorded as the actor that signs it",
                    "refused_keys": [key],
                    key: said,
                    "signed_as": signed_as,
                    "hint": format!(
                        "drop `{key}`: the inventory service records the signed caller"
                    ),
                })),
            )
                .into_response(),
        }
    }
}

fn signer(user: &User, Claims(said): &Claims) -> Result<ActorId, Refused> {
    let signed = user
        .ambient_actor()
        .filter(|_| !user.id.trim().is_empty())
        .ok_or(Refused::Unsigned)?;
    let spelled = signed.to_string();
    match said
        .iter()
        .find(|(_, said)| said.as_str() != Some(&spelled) && said.as_str() != Some(&user.id))
    {
        None => Ok(signed),
        Some((key, another)) => Err(Refused::NamesAnother {
            key,
            said: another.clone(),
            signed_as: spelled,
        }),
    }
}
