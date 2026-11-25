//! A code is consumed atomically before any verifier or expiry decision.
use async_trait::async_trait;
use boss_core::event::Event;

#[derive(Clone)]
pub(crate) struct CodeRow {
    pub digest: String,
    pub handoff: String,
    pub payload: String,
    pub retain_until: u64,
}

impl CodeRow {
    fn validate(&self, at: u64) -> Result<(), String> {
        if self.digest.len() != 64
            || !self
                .digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || self.handoff.is_empty()
            || self.handoff.len() > 128
            || self.payload.is_empty()
            || self.payload.len() > 32 * 1024
            || self.retain_until <= at
            || self.retain_until > i64::MAX as u64
        {
            return Err("invalid or oversized native code record".into());
        }
        Ok(())
    }
}

#[async_trait]
pub(crate) trait NativeCodes: Send + Sync {
    /// One handoff issues at most one code. The issued event and code
    /// commit together; duplicates neither overwrite nor emit again.
    async fn issue(&self, row: CodeRow, issued: Event, at: u64) -> Result<bool, String>;
    /// Returns the exact saved grant at most once. Used-code tombstones
    /// stay until the signed pending handoff has expired.
    async fn take(&self, digest: &str) -> Result<Option<String>, String>;
}

pub(crate) struct PgCodes {
    pool: sqlx::PgPool,
}
impl PgCodes {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}
#[async_trait]
impl NativeCodes for PgCodes {
    async fn issue(&self, row: CodeRow, issued: Event, at: u64) -> Result<bool, String> {
        row.validate(at)?;
        let at = i64::try_from(at).map_err(|_| "invalid native code clock".to_string())?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| "native code store unavailable".to_string())?;
        sqlx::query("DELETE FROM native_auth_codes WHERE retain_until <= $1")
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(|_| "native code expiry cleanup failed".to_string())?;
        let inserted = sqlx::query("INSERT INTO native_auth_codes(code_hash, handoff, grant_value, retain_until) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(&row.digest).bind(&row.handoff).bind(&row.payload).bind(row.retain_until as i64)
            .execute(&mut *tx).await.map_err(|_| "native code insert refused".to_string())?.rows_affected();
        if inserted == 0 {
            tx.rollback()
                .await
                .map_err(|_| "native code duplicate rollback unconfirmed".to_string())?;
            return Ok(false);
        }
        boss_events::outbox::record_event_in_tx(&mut tx, &issued).await?;
        tx.commit()
            .await
            .map_err(|_| "native code commit outcome unknown; restart sign-in".to_string())?;
        Ok(true)
    }
    async fn take(&self, digest: &str) -> Result<Option<String>, String> {
        sqlx::query_scalar("UPDATE native_auth_codes SET consumed = true WHERE code_hash = $1 AND NOT consumed RETURNING grant_value")
            .bind(digest).fetch_optional(&self.pool).await
            .map_err(|_| "native code consumption unconfirmed; restart sign-in".to_string())
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryCodes(tokio::sync::Mutex<MemoryState>);
#[cfg(test)]
#[derive(Default)]
struct MemoryState {
    rows: std::collections::BTreeMap<String, (CodeRow, bool)>,
    events: Vec<Event>,
}
#[cfg(test)]
#[async_trait]
impl NativeCodes for MemoryCodes {
    async fn issue(&self, row: CodeRow, issued: Event, at: u64) -> Result<bool, String> {
        row.validate(at)?;
        let mut state = self.0.lock().await;
        if boss_events::outbox::encoded_len(&issued)? > boss_events::outbox::MAX_STAGED_EVENT_BYTES
        {
            return Err("native issued event exceeds the outbox budget".into());
        }
        if state.events.iter().any(|old| old.id == issued.id) {
            return Err("duplicate native issued event identity".into());
        }
        let conflict = state.rows.values().any(|(old, _)| {
            old.retain_until > at && (old.handoff == row.handoff || old.digest == row.digest)
        });
        if conflict {
            return Ok(false);
        }
        state.rows.retain(|_, (old, _)| old.retain_until > at);
        state.rows.insert(row.digest.clone(), (row, false));
        state.events.push(issued);
        Ok(true)
    }
    async fn take(&self, digest: &str) -> Result<Option<String>, String> {
        let mut state = self.0.lock().await;
        Ok(state.rows.get_mut(digest).and_then(|(row, consumed)| {
            if *consumed {
                None
            } else {
                *consumed = true;
                Some(row.payload.clone())
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    fn row(digit: char, handoff: &str, until: u64) -> CodeRow {
        CodeRow {
            digest: digit.to_string().repeat(64),
            handoff: handoff.into(),
            payload: format!("opaque-grant-{digit}"),
            retain_until: until,
        }
    }
    fn event() -> Event {
        Event::new(
            "gateway",
            "auth.native.code_issued",
            serde_json::json!({"employee_id":"employee-fixture","client":"fixture"}),
            chrono::Utc::now(),
        )
    }
    async fn conformance(store: Arc<dyn NativeCodes>) {
        assert!(
            store
                .issue(row('a', "handoff-a", 300), event(), 0)
                .await
                .unwrap()
        );
        assert!(
            !store
                .issue(row('b', "handoff-a", 300), event(), 0)
                .await
                .unwrap(),
            "same handoff cannot issue another code"
        );
        assert!(
            !store
                .issue(row('a', "handoff-other", 300), event(), 0)
                .await
                .unwrap(),
            "same digest cannot overwrite its grant"
        );
        assert_eq!(
            store.take(&"a".repeat(64)).await.unwrap().as_deref(),
            Some("opaque-grant-a")
        );
        assert_eq!(store.take(&"a".repeat(64)).await.unwrap(), None);
        assert_eq!(store.take(&"f".repeat(64)).await.unwrap(), None);
        assert!(
            !store
                .issue(row('b', "handoff-a", 300), event(), 299)
                .await
                .unwrap(),
            "spent handoff cannot resurrect before expiry"
        );
        assert!(
            store
                .issue(row('b', "handoff-a", 600), event(), 300)
                .await
                .unwrap(),
            "only expired handoffs are pruned"
        );
        let digest = "b".repeat(64);
        let (left, right) = tokio::join!(store.take(&digest), store.take(&digest));
        assert_eq!(
            usize::from(left.unwrap().is_some()) + usize::from(right.unwrap().is_some()),
            1
        );
    }

    #[tokio::test]
    async fn native_code_memory_port_is_one_use_and_keeps_the_handoff_tombstone() {
        conformance(Arc::new(MemoryCodes::default())).await;
    }
    #[tokio::test]
    async fn native_code_postgres_port_is_one_use_and_keeps_the_handoff_tombstone() {
        let db = boss_testing::TestDb::new().await;
        conformance(Arc::new(PgCodes::new(db.pool.clone()))).await;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM event_outbox WHERE kind = 'auth.native.code_issued'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(count, 2, "only the two admitted grants emitted a fact");
    }

    #[tokio::test]
    async fn native_code_postgres_never_keeps_a_code_without_its_issued_fact() {
        let db = boss_testing::TestDb::new().await;
        let store = PgCodes::new(db.pool.clone());
        let mut invalid = event();
        invalid.payload["padding"] =
            serde_json::json!("x".repeat(boss_events::outbox::MAX_STAGED_EVENT_BYTES + 1));
        assert!(
            store
                .issue(row('c', "handoff-c", 300), invalid, 0)
                .await
                .is_err()
        );
        assert_eq!(store.take(&"c".repeat(64)).await.unwrap(), None);
        assert!(
            store
                .issue(row('c', "handoff-c", 300), event(), 0)
                .await
                .unwrap(),
            "the refused transaction kept no row or handoff reservation"
        );
    }

    #[tokio::test]
    async fn native_code_consumption_failure_is_unconfirmed_and_atomic() {
        let db = boss_testing::TestDb::new().await;
        let store = PgCodes::new(db.pool.clone());
        assert!(
            store
                .issue(row('d', "handoff-refused", 300), event(), 0)
                .await
                .unwrap()
        );
        sqlx::query("ALTER TABLE native_auth_codes ADD CONSTRAINT fixture_consumption_refused CHECK (NOT consumed)")
            .execute(&db.pool).await.unwrap();
        let digest = "d".repeat(64);
        let error = store.take(&digest).await.unwrap_err();
        assert!(
            error.contains("unconfirmed"),
            "no grant or no-write claim on a database refusal"
        );
        let consumed: bool =
            sqlx::query_scalar("SELECT consumed FROM native_auth_codes WHERE code_hash=$1")
                .bind(&digest)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(!consumed, "the refused UPDATE changed no part of the row");
        sqlx::query("ALTER TABLE native_auth_codes DROP CONSTRAINT fixture_consumption_refused")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            store.take(&digest).await.unwrap().as_deref(),
            Some("opaque-grant-d")
        );
        assert_eq!(store.take(&digest).await.unwrap(), None);
    }
}
