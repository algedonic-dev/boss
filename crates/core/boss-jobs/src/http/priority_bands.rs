//! The priority bands on the wire — `priority_band` beside every job
//! read's `priority` word, and `GET /api/priority-bands` (backlog
//! 9ca42fe5, design 67f17da0 D5; car 2a, readers first, 2026-12-06).
//!
//! WHY READERS FIRST. Car 2b makes the stored value a number, refuses
//! the old words at the door and deletes the enum. A reader still
//! spelling a word when that lands is stranded, so the band rides every
//! read first, computed from the stored word through the one reader
//! (`boss_core::priority::band_of`: the word's migrated number, then
//! the band that number falls in) — never a table of words here. The
//! word itself is unchanged, so a reader that knows only the word sees
//! nothing move.
//!
//! A REGISTRY THAT DOES NOT VALIDATE FAILS THE READ. `parse` refuses at
//! compile-in a set in which any word fails to migrate, and
//! `the_tree_registry_parses` pins the tree's set, so on a shipped
//! binary this cannot fail; if it ever did, a read naming no band, or a
//! default one, would be a confident wrong answer, so it is a 500 that
//! names the registry's own error instead.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::job::Priority;
use boss_core::port::EventBus;
use boss_core::priority::{MAX, band_of, bands};
use boss_policy_client::{CurrentUser, Decision, controls};
use serde::{Serialize, Serializer};

use super::JobsApiState;
use crate::port::JobsRepository;

/// `priority_band` on a serialised read: the band the stored word falls
/// in, or a serialisation error naming why the registry could not say.
pub(super) struct BandOfWord(pub(super) Priority);

impl Serialize for BandOfWord {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        band_of(self.0)
            .map_err(serde::ser::Error::custom)?
            .on_read()
            .serialize(s)
    }
}

/// The same, as a JSON value for a read built row by row — or the
/// sentence naming the registry's failure, which [`unreadable_band`]
/// answers as a 500.
pub(super) fn band_value(p: Priority) -> Result<serde_json::Value, String> {
    serde_json::to_value(BandOfWord(p)).map_err(|e| format!("priority_band: {e}"))
}

/// The 500 a read answers when its band cannot be named.
pub(super) fn unreadable_band(why: String) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
}

/// `GET /api/priority-bands` — the registry, lowest floor first, for the
/// surfaces that explain a priority (triage, the dispatch guard's
/// refusal; design 67f17da0 D5). Read under the workflow read, like
/// `/api/workflows`, because a band is protocol data; a trusted caller
/// reads it by tier, as it reads the kinds. Each row is the band as
/// declared plus the `ceiling` its neighbour gives it, so a reader never
/// derives a range.
pub(super) async fn list_priority_bands<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if !crate::trust::is_trusted(&user) {
        match state.policy.ask(&user, controls::READ_WORKFLOW).await {
            Ok(Decision::Allow { .. }) => {}
            Ok(Decision::Deny { reason }) => {
                return (StatusCode::FORBIDDEN, reason).into_response();
            }
            Err(e) => return e.into_response(),
        }
    }
    let unreadable = |e: &dyn std::fmt::Display| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("priority bands: {e}"),
        )
            .into_response()
    };
    let registry = match bands() {
        Ok(registry) => registry,
        Err(e) => return unreadable(e),
    };
    let rows = registry
        .all()
        .iter()
        .map(|band| {
            let mut row = serde_json::to_value(band)?;
            if let Some(o) = row.as_object_mut() {
                o.insert("ceiling".into(), registry.ceiling(band).into());
            }
            Ok(row)
        })
        .collect::<Result<Vec<serde_json::Value>, serde_json::Error>>();
    match rows {
        Ok(rows) => Json(serde_json::json!({ "max": MAX, "bands": rows })).into_response(),
        Err(e) => unreadable(&e),
    }
}
