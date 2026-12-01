//! The one policy question every account data door asks, before
//! anything else: the caller's verb on `account`, at scope `all`.
//!
//! THE READS (backlog cda177ef, 2026-11-30). The directory, one account
//! with its contacts, the existence check, the facts, the account team,
//! the notes and the support cases each answered any caller, so a Basic
//! guest — the `visitor` role, granted nothing on `account` — read every
//! customer's contacts and every note written about them, while the OSS
//! README said it read only what policy grants it. All seven are records
//! ABOUT an account (every row carries its `account_id`) and none has a
//! resource of its own, so they ask the shipped one.
//!
//! THE WRITES (backlog 00c4d687, 2026-12-01). The eleven writes beside
//! them asked nobody: any signed-in session that was not read-only could
//! write or delete every account, whatever its role was granted. Only
//! the account itself is created or deleted, so `create` and `delete`
//! are its own two doors; a contact, a team seat, a note or a case is
//! part of the account's record, and writing or removing one is `update`
//! on the account — what a file attached to it already asks
//! (boss-content files). A refused caller is answered before the Class
//! registry, the assets service or the store is asked anything.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_policy_client::{Decision, Pair, PolicyClient, Scope, User, controls};

/// Whether `user` may read the accounts, or the response that refuses.
pub(crate) async fn read_accounts(policy: &dyn PolicyClient, user: &User) -> Result<(), Response> {
    require(policy, user, controls::READ_ACCOUNT).await
}

/// Whether `user` holds `control`, or the response that refuses.
///
/// Only a grant at scope `all` is admitted: none of the doors carries a
/// row predicate — `?account_id=` and a path id are the caller's
/// request, not a limit on them — so a narrower grant is refused saying
/// so rather than widened to every row, or answered with an empty list
/// that reads as "no accounts". A policy service that cannot answer
/// refuses — a gate that cannot be asked is not a gate that passed.
pub(crate) async fn require(
    policy: &dyn PolicyClient,
    user: &User,
    control: Pair,
) -> Result<(), Response> {
    match policy.ask(user, control).await {
        Ok(Decision::Allow { scope: Scope::All }) => Ok(()),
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
