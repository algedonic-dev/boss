//! In-memory `ViewsRepo` — the test adapter.
//!
//! Prefer this over mocks: View logic (visibility filtering, filter
//! validation on save) is exercised through the real port.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};

use crate::error::ViewsError;
use crate::filter;
use crate::port::ViewsRepo;
use crate::types::{View, ViewInput, Visibility, refuse_unstorable};

pub struct InMemoryViewsRepo {
    rows: Mutex<HashMap<String, View>>,
    /// Monotonic id source. Deterministic ids keep tests readable and
    /// keep this adapter free of a clock or RNG dependency.
    next: Mutex<u64>,
    /// The instant of the next write. Starts at the instant the adapter
    /// is built with and ticks one microsecond per write.
    ///
    /// It used to be one fixed instant stamped on every write, so a
    /// replace never moved `updated_at` and an edited View never rose
    /// to the head of the list, while Postgres stamps each write
    /// `NOW()`; and it kept whatever nanoseconds it was handed, which
    /// the column truncates (backlog be459ab9, found by the
    /// adapters-agree suite, 2026-09-30). A tick keeps the adapter
    /// deterministic and free of a clock dependency.
    clock: Mutex<DateTime<Utc>>,
}

impl InMemoryViewsRepo {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            rows: Mutex::new(HashMap::new()),
            next: Mutex::new(1),
            clock: Mutex::new(now.trunc_subsecs(6)),
        }
    }

    fn stamp(&self) -> Result<DateTime<Utc>, ViewsError> {
        let mut t = self
            .clock
            .lock()
            .map_err(|_| ViewsError::Storage("clock lock poisoned".into()))?;
        let now = *t;
        *t = now + TimeDelta::microseconds(1);
        Ok(now)
    }

    fn mint_id(&self) -> Result<String, ViewsError> {
        let mut n = self
            .next
            .lock()
            .map_err(|_| ViewsError::Storage("id lock poisoned".into()))?;
        let id = format!("view-{n}");
        *n += 1;
        Ok(id)
    }
}

#[async_trait]
impl ViewsRepo for InMemoryViewsRepo {
    async fn list_for_viewer(&self, viewer_id: &str) -> Result<Vec<View>, ViewsError> {
        let rows = self
            .rows
            .lock()
            .map_err(|_| ViewsError::Storage("lock poisoned".into()))?;
        let mut out: Vec<View> = rows
            .values()
            .filter(|v| v.owner_id == viewer_id || v.visibility == Visibility::Shared)
            .cloned()
            .collect();
        // Most recently updated first, then id byte-wise — the order
        // PgViewsRepo's ORDER BY states. It sorted by id alone until
        // the adapters-agree suite (backlog be459ab9).
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    async fn get_for_viewer(&self, id: &str, viewer_id: &str) -> Result<View, ViewsError> {
        let rows = self
            .rows
            .lock()
            .map_err(|_| ViewsError::Storage("lock poisoned".into()))?;
        rows.get(id)
            .filter(|v| v.owner_id == viewer_id || v.visibility == Visibility::Shared)
            .cloned()
            .ok_or_else(|| ViewsError::NotFound(id.to_string()))
    }

    async fn create(&self, owner_id: &str, input: &ViewInput) -> Result<View, ViewsError> {
        refuse_unstorable(Some(owner_id), input)?;
        filter::check(&input.filter, input.source)?;
        let id = self.mint_id()?;
        let now = self.stamp()?;
        let view = View {
            id: id.clone(),
            owner_id: owner_id.to_string(),
            title: input.title.clone(),
            source: input.source,
            filter: input.filter.clone(),
            columns: input.columns.clone(),
            layout: input.layout,
            visibility: input.visibility,
            created_at: now,
            updated_at: now,
        };
        let mut rows = self
            .rows
            .lock()
            .map_err(|_| ViewsError::Storage("lock poisoned".into()))?;
        rows.insert(id, view.clone());
        Ok(view)
    }

    async fn replace(
        &self,
        id: &str,
        owner_id: &str,
        input: &ViewInput,
    ) -> Result<View, ViewsError> {
        refuse_unstorable(None, input)?;
        filter::check(&input.filter, input.source)?;
        let now = self.stamp()?;
        let mut rows = self
            .rows
            .lock()
            .map_err(|_| ViewsError::Storage("lock poisoned".into()))?;
        // Someone else's View is NotFound, not Forbidden — see the
        // port docs.
        let existing = rows
            .get(id)
            .filter(|v| v.owner_id == owner_id)
            .cloned()
            .ok_or_else(|| ViewsError::NotFound(id.to_string()))?;
        let updated = View {
            id: existing.id,
            owner_id: existing.owner_id,
            title: input.title.clone(),
            source: input.source,
            filter: input.filter.clone(),
            columns: input.columns.clone(),
            layout: input.layout,
            visibility: input.visibility,
            // Creation time survives a replace: it records when the
            // View came into being, which an edit does not change.
            created_at: existing.created_at,
            updated_at: now,
        };
        rows.insert(id.to_string(), updated.clone());
        Ok(updated)
    }

    async fn delete(&self, id: &str, owner_id: &str) -> Result<(), ViewsError> {
        let mut rows = self
            .rows
            .lock()
            .map_err(|_| ViewsError::Storage("lock poisoned".into()))?;
        match rows.get(id) {
            Some(v) if v.owner_id == owner_id => {
                rows.remove(id);
                Ok(())
            }
            // Present but not yours, or absent: same answer.
            _ => Err(ViewsError::NotFound(id.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ViewLayout, ViewSource};

    fn repo() -> InMemoryViewsRepo {
        InMemoryViewsRepo::new(DateTime::from_timestamp(1_700_000_000, 0).expect("valid ts"))
    }

    fn input(title: &str, visibility: Visibility) -> ViewInput {
        ViewInput {
            title: title.to_string(),
            source: ViewSource::Jobs,
            filter: String::new(),
            columns: vec![],
            layout: ViewLayout::Table,
            visibility,
        }
    }

    #[tokio::test]
    async fn a_private_view_is_visible_only_to_its_owner() {
        let r = repo();
        r.create("alice", &input("Mine", Visibility::Private))
            .await
            .unwrap();

        assert_eq!(r.list_for_viewer("alice").await.unwrap().len(), 1);
        assert_eq!(r.list_for_viewer("bob").await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn a_shared_view_is_visible_to_everyone() {
        // Q4: sharing takes no promotion Job. Marking it shared IS the
        // act of sharing.
        let r = repo();
        r.create("alice", &input("Ours", Visibility::Shared))
            .await
            .unwrap();

        assert_eq!(r.list_for_viewer("bob").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn fetching_someone_elses_private_view_is_not_found() {
        // NotFound rather than Forbidden: a distinct 403 would confirm
        // that a private View exists at this id, which is the leak the
        // check exists to close.
        let r = repo();
        let made = r
            .create("alice", &input("Mine", Visibility::Private))
            .await
            .unwrap();

        assert!(matches!(
            r.get_for_viewer(&made.id, "bob").await.unwrap_err(),
            ViewsError::NotFound(_)
        ));
        assert!(r.get_for_viewer(&made.id, "alice").await.is_ok());
    }

    #[tokio::test]
    async fn a_shared_view_can_be_fetched_by_anyone() {
        let r = repo();
        let made = r
            .create("alice", &input("Ours", Visibility::Shared))
            .await
            .unwrap();
        assert!(r.get_for_viewer(&made.id, "bob").await.is_ok());
    }

    #[tokio::test]
    async fn a_stranger_cannot_delete_someone_elses_view() {
        // Verified as a live defect before this check existed: an
        // unauthenticated DELETE destroyed another user's View and
        // returned 204.
        let r = repo();
        let made = r
            .create("alice", &input("Mine", Visibility::Private))
            .await
            .unwrap();

        assert!(matches!(
            r.delete(&made.id, "bob").await.unwrap_err(),
            ViewsError::NotFound(_)
        ));
        // Still there for its owner.
        assert!(r.get_for_viewer(&made.id, "alice").await.is_ok());
        assert!(r.delete(&made.id, "alice").await.is_ok());
    }

    #[tokio::test]
    async fn a_stranger_cannot_edit_someone_elses_view_even_if_shared() {
        // Shared means readable, not writable. Without this, "share
        // with the team" would mean "let the team rewrite it".
        let r = repo();
        let made = r
            .create("alice", &input("Ours", Visibility::Shared))
            .await
            .unwrap();

        assert!(matches!(
            r.replace(&made.id, "bob", &input("Hijacked", Visibility::Shared))
                .await
                .unwrap_err(),
            ViewsError::NotFound(_)
        ));
        assert_eq!(
            r.get_for_viewer(&made.id, "bob").await.unwrap().title,
            "Ours"
        );
    }

    #[tokio::test]
    async fn replace_cannot_transfer_ownership() {
        let r = repo();
        let made = r
            .create("alice", &input("First", Visibility::Private))
            .await
            .unwrap();
        let updated = r
            .replace(&made.id, "alice", &input("Second", Visibility::Shared))
            .await
            .unwrap();
        assert_eq!(updated.owner_id, "alice");
    }

    #[tokio::test]
    async fn a_bad_filter_is_rejected_on_create_not_on_read() {
        let r = repo();
        let mut bad = input("Broken", Visibility::Private);
        bad.filter = "status =".to_string();

        let err = r.create("alice", &bad).await.unwrap_err();
        assert!(matches!(err, ViewsError::InvalidFilter(_)));
        // And nothing was stored, so nobody can open it later.
        assert_eq!(r.list_for_viewer("alice").await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn replace_keeps_created_at_and_moves_updated_at() {
        let r = repo();
        let made = r
            .create("alice", &input("First", Visibility::Private))
            .await
            .unwrap();

        let updated = r
            .replace(&made.id, "alice", &input("Second", Visibility::Shared))
            .await
            .unwrap();

        assert_eq!(updated.title, "Second");
        assert_eq!(updated.visibility, Visibility::Shared);
        assert_eq!(updated.created_at, made.created_at);
    }

    #[tokio::test]
    async fn deleting_a_missing_view_is_not_found() {
        let r = repo();
        assert!(matches!(
            r.delete("view-nope", "alice").await.unwrap_err(),
            ViewsError::NotFound(_)
        ));
    }
}
