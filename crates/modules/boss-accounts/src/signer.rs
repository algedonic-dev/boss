//! Who an account write is recorded as: the caller that SIGNED the
//! request, never one its body or query names (backlog af409641).
//!
//! WHY. Measured 2026-12-01 at origin/main a66f93e3: a note's author
//! (create), who removed it (delete) and the author of the note a team
//! assignment or removal posts were the request's own `actor_id`, so any
//! caller granted `update` on `account` could write as anyone else —
//! while the log's `_actor` named the true signer beside the false row.
//! The doors that take no `actor_id` ignored one in silence.
//!
//! THE RULE is the ledger's (boss-ledger `http::author`), asked of every
//! write this service serves: the row, the fact and the log's stamp name
//! the signed caller, in the one spelling `User::ambient_actor` gives. A
//! request naming anyone else in `actor_id`, in its query or its body, is
//! refused 422 — it claims an authorship it does not hold; naming the
//! signer (in the log's spelling or the id it signed with) or no one is
//! admitted. A request no one signed is refused 401, whatever role it
//! presents: there is no one to record (the ledger's hole, 0f9f8f64).
//!
//! THE SIM IS NO EXCEPTION. It writes for a simulated employee by SIGNING
//! as one — that employee's id under role `system-sim`, the identity
//! `boss_policy_client::is_sim_identity` already reads and the
//! workforce's step claim is signed with. So no body here is trusted to
//! say who acted.

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequest, Query, Request};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, RequestExt};
use boss_core::actor::ActorId;
use boss_policy_client::{Pair, PolicyClient, User};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::gate::require;

/// The one key a request names an actor under, at every door here.
const KEY: &str = "actor_id";

/// Who a request says wrote it: each `actor_id` in its query, and the
/// one its JSON body, or each element of an array body, carries. A null
/// names no one. As an extractor it is for a write that takes no body:
/// nothing else reads one there, so a body that is not JSON says nothing.
#[derive(Debug)]
pub(crate) struct Claims(Vec<Value>);

impl Claims {
    fn in_query(uri: &Uri) -> Result<Self, QueryRejection> {
        let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(uri)?;
        Ok(Self(
            pairs
                .into_iter()
                .filter(|(key, _)| key == KEY)
                .map(|(_, said)| Value::String(said))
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
                .filter_map(|element| element.get(KEY))
                .filter(|said| !said.is_null())
                .cloned(),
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
/// the `control`, and who it is then recorded as — or the response that
/// refuses.
pub(crate) async fn signed_write(
    policy: &dyn PolicyClient,
    user: &User,
    control: Pair,
    claims: &Claims,
) -> Result<ActorId, Response> {
    require(policy, user, control).await?;
    signer(user, claims).map_err(IntoResponse::into_response)
}

/// Why a write has no actor to be recorded as.
enum Refused {
    Unsigned,
    NamesAnother { said: Value, signed_as: String },
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Unsigned => (
                StatusCode::UNAUTHORIZED,
                "an account write is recorded as the actor that signs it, and no one signed \
                 this one",
            )
                .into_response(),
            Self::NamesAnother { said, signed_as } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": "an account write is recorded as the actor that signs it",
                    "refused_keys": [KEY],
                    KEY: said,
                    "signed_as": signed_as,
                    "hint": format!(
                        "drop `{KEY}`: the accounts service records the signed caller"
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
        .find(|said| said.as_str() != Some(&spelled) && said.as_str() != Some(&user.id))
    {
        None => Ok(signed),
        Some(another) => Err(Refused::NamesAnother {
            said: another.clone(),
            signed_as: spelled,
        }),
    }
}
