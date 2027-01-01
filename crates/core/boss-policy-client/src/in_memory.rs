//! In-memory adapter — for tests and the `FakePolicyClient` backbone.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::port::{
    Judge, JudgedWrite, PolicyError, PolicyRepository, PolicySelectionRows, ReconcileStats,
    RestsOn, Written, id_taken,
};
use crate::types::{PolicyRule, Resource, UserOverride};

#[derive(Default)]
pub struct InMemoryPolicy {
    inner: Mutex<State>,
}

#[derive(Default)]
struct State {
    rules: HashMap<String, PolicyRule>,
    /// Tracks which rules came from a bootstrap seed. Mirrors the
    /// `updated_by = 'bootstrap'` discriminator the postgres adapter
    /// uses, so reconcile semantics match across adapters in tests.
    bootstrap_owned: std::collections::HashSet<String>,
    overrides: HashMap<String, UserOverride>,
    /// What each packet's one write left, by packet id.
    for_packets: HashMap<String, Written>,
}

struct LockedPolicySelectionRows<'a> {
    _guard: MutexGuard<'a, State>,
    rules: Vec<PolicyRule>,
    overrides: Vec<UserOverride>,
}

impl PolicySelectionRows for LockedPolicySelectionRows<'_> {
    fn rules(&self) -> &[PolicyRule] {
        &self.rules
    }
    fn overrides(&self) -> &[UserOverride] {
        &self.overrides
    }
}

impl InMemoryPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed with a fixed set of rules. Useful for tests that want a
    /// specific matrix without going through upsert_rule.
    pub fn with_rules(rules: impl IntoIterator<Item = PolicyRule>) -> Self {
        let me = Self::new();
        {
            let mut state = me.inner.lock().expect("poisoned lock");
            for r in rules {
                state.rules.insert(r.id.clone(), r);
            }
        }
        me
    }
}

#[async_trait]
impl PolicyRepository for InMemoryPolicy {
    fn try_lock_selection_rows(
        &self,
    ) -> Result<Option<Box<dyn PolicySelectionRows + '_>>, PolicyError> {
        let guard = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(PolicyError::Storage("policy writer lock poisoned".into()));
            }
        };
        let rules = guard.rules.values().cloned().collect();
        let overrides = guard.overrides.values().cloned().collect();
        Ok(Some(Box::new(LockedPolicySelectionRows {
            _guard: guard,
            rules,
            overrides,
        })))
    }
    fn lock_selection_rows(&self) -> Result<Box<dyn PolicySelectionRows + '_>, PolicyError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| PolicyError::Storage("policy writer lock poisoned".into()))?;
        let rules = guard.rules.values().cloned().collect();
        // Preserve the actual repository iteration order; no separate clock
        // filters expired rows before the consumer's expiry linearization.
        let overrides = guard.overrides.values().cloned().collect();
        Ok(Box::new(LockedPolicySelectionRows {
            _guard: guard,
            rules,
            overrides,
        }))
    }

    async fn list_rules(&self) -> Result<Vec<PolicyRule>, PolicyError> {
        // Active rules only, as the port says and postgres answers
        // (`WHERE active = TRUE`). Until the adapters-agree suite
        // (backlog be459ab9) this answered retired rules too, so every
        // listing read through this double — the coverage report, the
        // /rules door's tests — measured grants production no longer
        // lists.
        let state = self.inner.lock().expect("poisoned lock");
        Ok(state.rules.values().filter(|r| r.active).cloned().collect())
    }

    async fn rule_for(&self, id: &str) -> Result<Option<PolicyRule>, PolicyError> {
        let state = self.inner.lock().expect("poisoned lock");
        Ok(state.rules.get(id).cloned())
    }

    async fn upsert_rule_judged(
        &self,
        rule: &PolicyRule,
        changed_by: &str,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<(), PolicyError> {
        // One lock across the read, the judgement and the write — this
        // adapter's transaction.
        let mut state = self.inner.lock().expect("poisoned lock");
        judge(state.rules.get(&rule.id)).map_err(PolicyError::Refused)?;
        state.rules.insert(rule.id.clone(), rule.clone());
        if changed_by == "bootstrap" {
            state.bootstrap_owned.insert(rule.id.clone());
        } else {
            state.bootstrap_owned.remove(&rule.id);
        }
        Ok(())
    }

    async fn deactivate_rule_judged(
        &self,
        id: &str,
        changed_by: &str,
        judge: Judge<'_, PolicyRule>,
    ) -> Result<(), PolicyError> {
        let mut state = self.inner.lock().expect("poisoned lock");
        match state.rules.get_mut(id) {
            Some(r) => {
                judge(Some(&*r)).map_err(PolicyError::Refused)?;
                r.active = false;
                // A retirement is an edit: postgres stamps `updated_by`
                // with its author, so an operator's retirement of a
                // bootstrap rule makes the row theirs and the next
                // reconcile preserves it. This double kept the bootstrap
                // mark, so its reconcile revived the retired grant
                // (backlog be459ab9, found by the adapters-agree suite).
                if changed_by == "bootstrap" {
                    state.bootstrap_owned.insert(id.to_string());
                } else {
                    state.bootstrap_owned.remove(id);
                }
                Ok(())
            }
            None => Err(PolicyError::NotFound(id.to_string())),
        }
    }

    async fn list_user_overrides(&self, user_id: &str) -> Result<Vec<UserOverride>, PolicyError> {
        // Live rows only, as the port says and the postgres adapter
        // answers. Returning expired rows too hid F5 of backlog b8e75382
        // from every in-memory test: the write door read this list to
        // tell a Create from an Update, and here it saw the expired row
        // postgres never showed it.
        let now = chrono::Utc::now();
        let state = self.inner.lock().expect("poisoned lock");
        Ok(state
            .overrides
            .values()
            .filter(|o| o.user_id == user_id && o.is_active_at(now))
            .cloned()
            .collect())
    }

    async fn user_override(&self, id: &str) -> Result<Option<UserOverride>, PolicyError> {
        let state = self.inner.lock().expect("poisoned lock");
        Ok(state.overrides.get(id).cloned())
    }

    async fn upsert_user_override_judged(
        &self,
        ov: &UserOverride,
        _changed_by: &str,
        judge: Judge<'_, UserOverride>,
    ) -> Result<(), PolicyError> {
        let mut state = self.inner.lock().expect("poisoned lock");
        // The postgres conflict key is (user_id, resource, action), and a
        // conflict rewrites scope, reason and expiry on the row already
        // there, keeping its id. Mirrored, so a test through this
        // adapter rewrites the row postgres would.
        let existing = state
            .overrides
            .values()
            .find(|o| o.user_id == ov.user_id && o.resource == ov.resource && o.action == ov.action)
            .cloned();
        judge(existing.as_ref()).map_err(PolicyError::Refused)?;
        let row = match existing {
            Some(old) => UserOverride {
                scope: ov.scope.clone(),
                reason: ov.reason.clone(),
                expires_at: ov.expires_at,
                ..old
            },
            // A new row under an id another key already owns: postgres
            // refuses it on the primary key, and inserting it here would
            // silently replace that other row (S2 of the hold review of
            // car a8becd52).
            None => match state.overrides.get(&ov.id) {
                Some(other) => return Err(id_taken(ov, other)),
                None => ov.clone(),
            },
        };
        state.overrides.insert(row.id.clone(), row);
        Ok(())
    }

    async fn deactivate_user_override_judged(
        &self,
        id: &str,
        _changed_by: &str,
        judge: Judge<'_, UserOverride>,
    ) -> Result<(), PolicyError> {
        let mut state = self.inner.lock().expect("poisoned lock");
        match state.overrides.get_mut(id) {
            Some(o) => {
                judge(Some(&*o)).map_err(PolicyError::Refused)?;
                o.expires_at = Some(chrono::Utc::now());
                Ok(())
            }
            None => Err(PolicyError::NotFound(id.to_string())),
        }
    }

    /// The write, its record and what it rests on take the lock one after
    /// the other here, so a race is told apart only by the postgres store.
    async fn write_for_packet(
        &self,
        packet: &str,
        changed_by: &str,
        rests_on: &[RestsOn],
        write: JudgedWrite<'_>,
    ) -> Result<Written, PolicyError> {
        if let Some(done) = self.written_for_packet(packet).await? {
            return Ok(done);
        }
        for fact in rests_on {
            let holds = match fact {
                RestsOn::Rule { id, row } => &self.rule_for(id).await? == row,
                RestsOn::EveryKind {
                    user_id,
                    action,
                    row,
                } => {
                    let own = self.list_user_overrides(user_id).await?;
                    let every_kind =
                        |o: &&UserOverride| o.resource == Resource::job() && o.action == *action;
                    own.iter().find(every_kind) == row.as_ref()
                }
            };
            if !holds {
                return Err(fact.moved());
            }
        }
        let seen = Mutex::new(serde_json::Value::Null);
        let see = |row: Option<serde_json::Value>| {
            *seen.lock().expect("poisoned lock") = row.unwrap_or_default();
        };
        let after = match write {
            JudgedWrite::Rule(rule, judge) => {
                let judge = |row: Option<&PolicyRule>| {
                    see(row.map(|r| serde_json::json!(r)));
                    judge(row)
                };
                self.upsert_rule_judged(rule, changed_by, &judge).await?;
                serde_json::json!(rule)
            }
            JudgedWrite::RetireRule(id, judge) => {
                let judge = |row: Option<&PolicyRule>| {
                    see(row.map(|r| serde_json::json!(r)));
                    judge(row)
                };
                self.deactivate_rule_judged(id, changed_by, &judge).await?;
                serde_json::Value::Null
            }
            JudgedWrite::Override(ov, judge) => {
                let judge = |row: Option<&UserOverride>| {
                    see(row.map(|o| serde_json::json!(o)));
                    judge(row)
                };
                self.upsert_user_override_judged(ov, changed_by, &judge)
                    .await?;
                serde_json::json!(ov)
            }
            JudgedWrite::RetireOverride(id, judge) => {
                let judge = |row: Option<&UserOverride>| {
                    see(row.map(|o| serde_json::json!(o)));
                    judge(row)
                };
                self.deactivate_user_override_judged(id, changed_by, &judge)
                    .await?;
                serde_json::Value::Null
            }
        };
        let before = seen.lock().expect("poisoned lock").clone();
        let mut state = self.inner.lock().expect("poisoned lock");
        let written = Written {
            audit_row: state.for_packets.len() as i64 + 1,
            changed_by: changed_by.to_string(),
            before,
            after,
        };
        state.for_packets.insert(packet.into(), written.clone());
        Ok(written)
    }

    async fn written_for_packet(&self, packet: &str) -> Result<Option<Written>, PolicyError> {
        let state = self.inner.lock().expect("poisoned lock");
        Ok(state.for_packets.get(packet).cloned())
    }

    async fn bootstrap_reconcile(
        &self,
        defaults: &[PolicyRule],
    ) -> Result<ReconcileStats, PolicyError> {
        let mut stats = ReconcileStats::default();
        let mut state = self.inner.lock().expect("poisoned lock");
        for rule in defaults {
            match state.rules.get(&rule.id) {
                None => {
                    state.rules.insert(rule.id.clone(), rule.clone());
                    state.bootstrap_owned.insert(rule.id.clone());
                    stats.inserted += 1;
                }
                Some(existing) => {
                    if state.bootstrap_owned.contains(&rule.id) {
                        if existing.scope != rule.scope || existing.active != rule.active {
                            state.rules.insert(rule.id.clone(), rule.clone());
                            stats.refreshed += 1;
                        } else {
                            stats.unchanged += 1;
                        }
                    } else {
                        stats.preserved += 1;
                    }
                }
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Action, Resource, Scope, UserOverride};

    #[tokio::test]
    async fn a_native_selection_guard_holds_the_actual_policy_writer_until_consumed() {
        let repo = std::sync::Arc::new(InMemoryPolicy::with_rules([PolicyRule::new(
            "cto",
            Resource::step(),
            Action::Update,
            Scope::All,
        )]));
        let guard = repo.lock_selection_rows().unwrap();
        assert!(
            repo.inner.try_lock().is_err(),
            "the actual writer mutex is held"
        );
        assert_eq!(guard.rules().len(), 1);
        assert!(guard.rules()[0].active);
        let writer_repo = repo.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            started_tx.send(()).unwrap();
            runtime
                .block_on(writer_repo.deactivate_rule("cto:step:update", "test"))
                .unwrap();
            done_tx.send(()).unwrap();
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(
            done_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(
            guard.rules()[0].active,
            "no policy change can cross the held owner"
        );
        drop(guard);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        writer.join().unwrap();
        assert!(
            !repo
                .rule_for("cto:step:update")
                .await
                .unwrap()
                .unwrap()
                .active
        );
    }

    #[tokio::test]
    async fn a_native_owner_retains_expired_inputs_for_its_consumption_instant() {
        let repo = InMemoryPolicy::new();
        let user = crate::types::User {
            id: "emp-owner".into(),
            ..crate::types::User::anonymous()
        };
        let expiry = crate::engine::expiry_now() - chrono::Duration::seconds(1);
        let override_row = UserOverride {
            id: "selection-expired".into(),
            user_id: user.id.clone(),
            resource: Resource::step(),
            action: Action::Update,
            scope: Scope::All,
            reason: "bounded native grant".into(),
            expires_at: Some(expiry),
        };
        repo.upsert_user_override(&override_row, "test")
            .await
            .unwrap();
        assert!(repo.list_user_overrides(&user.id).await.unwrap().is_empty());
        let guard = repo.lock_selection_rows().unwrap();
        assert_eq!(guard.overrides(), &[override_row]);
        let before = crate::engine::evaluate_snapshot(
            &user,
            Action::Update,
            &Resource::step(),
            guard.overrides(),
            None,
            expiry - chrono::Duration::nanoseconds(1),
        );
        assert!(matches!(before.0, crate::types::Decision::Allow { .. }));
        let consumed = crate::engine::evaluate_snapshot(
            &user,
            Action::Update,
            &Resource::step(),
            guard.overrides(),
            None,
            crate::engine::expiry_now(),
        );
        assert!(matches!(consumed.0, crate::types::Decision::Deny { .. }));
    }

    #[tokio::test]
    async fn bootstrap_reconcile_inserts_missing_rules() {
        let repo = InMemoryPolicy::new();
        let defaults = vec![PolicyRule::new(
            "guest",
            Resource::workflow(),
            Action::Read,
            Scope::All,
        )];
        let stats = repo.bootstrap_reconcile(&defaults).await.unwrap();
        assert_eq!(stats.inserted, 1);
        assert_eq!(stats.refreshed, 0);
        assert_eq!(stats.preserved, 0);
        assert!(
            repo.rule_for("guest:workflow:read")
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn bootstrap_reconcile_refreshes_drifted_bootstrap_rows() {
        let repo = InMemoryPolicy::new();
        // Seed an old bootstrap rule with the wrong scope.
        let stale = PolicyRule::new("cto", Resource::workflow(), Action::Read, Scope::Self_);
        repo.upsert_rule(&stale, "bootstrap").await.unwrap();

        // Defaults now say Scope::All — reconcile should refresh.
        let defaults = vec![PolicyRule::new(
            "cto",
            Resource::workflow(),
            Action::Read,
            Scope::All,
        )];
        let stats = repo.bootstrap_reconcile(&defaults).await.unwrap();
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.refreshed, 1);
        assert_eq!(stats.preserved, 0);
        let live = repo.rule_for("cto:workflow:read").await.unwrap().unwrap();
        assert_eq!(live.scope, Scope::All);
    }

    #[tokio::test]
    async fn bootstrap_reconcile_preserves_operator_edits() {
        let repo = InMemoryPolicy::new();
        // Operator-tuned rule (changed_by != "bootstrap").
        let custom = PolicyRule::new("cto", Resource::workflow(), Action::Read, Scope::Self_);
        repo.upsert_rule(&custom, "emp-cto").await.unwrap();

        let defaults = vec![PolicyRule::new(
            "cto",
            Resource::workflow(),
            Action::Read,
            Scope::All,
        )];
        let stats = repo.bootstrap_reconcile(&defaults).await.unwrap();
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.refreshed, 0);
        assert_eq!(stats.preserved, 1);
        let live = repo.rule_for("cto:workflow:read").await.unwrap().unwrap();
        assert_eq!(live.scope, Scope::Self_, "operator edit must survive");
    }

    /// The port promises live overrides only; the postgres adapter
    /// filters `expires_at > NOW()`, and this stand-in must answer the
    /// same or a test through it measures a different system.
    #[tokio::test]
    async fn listing_overrides_leaves_out_the_expired() {
        let repo = InMemoryPolicy::new();
        let lapsed = UserOverride {
            id: "ov-lapsed".to_string(),
            user_id: "emp-1".to_string(),
            resource: Resource::job(),
            action: Action::Close,
            scope: Scope::All,
            reason: "last quarter".to_string(),
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
        };
        repo.upsert_user_override(&lapsed, "t").await.unwrap();
        assert_eq!(repo.list_user_overrides("emp-1").await.unwrap(), vec![]);
    }

    /// S2 of the hold review of car a8becd52 (backlog b8e75382): a new
    /// override was stored under the body's id, so an id another
    /// (user, resource, action) already owned silently replaced that
    /// row — the other user's grant or deny vanished with no audit of
    /// it. Postgres refuses the same write (the id is its primary key),
    /// and so does this stand-in, as a Conflict, leaving both rows.
    #[tokio::test]
    async fn an_override_id_owned_by_another_key_is_a_conflict() {
        let repo = InMemoryPolicy::new();
        let deny = UserOverride {
            id: "ov-1".to_string(),
            user_id: "emp-1".to_string(),
            resource: Resource::ledger(),
            action: Action::Read,
            scope: Scope::None,
            reason: "suspended".to_string(),
            expires_at: None,
        };
        repo.upsert_user_override(&deny, "t").await.unwrap();

        let squatter = UserOverride {
            user_id: "emp-2".to_string(),
            scope: Scope::All,
            reason: "same id, another user".to_string(),
            ..deny.clone()
        };
        let err = repo
            .upsert_user_override(&squatter, "t")
            .await
            .expect_err("the id is taken");
        assert!(matches!(err, PolicyError::Conflict(_)), "{err:?}");
        assert_eq!(
            repo.list_user_overrides("emp-1").await.unwrap(),
            vec![deny],
            "the first row stands"
        );
        assert_eq!(repo.list_user_overrides("emp-2").await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn bootstrap_reconcile_no_op_when_already_matching() {
        let repo = InMemoryPolicy::new();
        let rule = PolicyRule::new("cto", Resource::workflow(), Action::Read, Scope::All);
        repo.upsert_rule(&rule, "bootstrap").await.unwrap();

        let stats = repo.bootstrap_reconcile(&[rule]).await.unwrap();
        assert_eq!(stats.inserted, 0);
        assert_eq!(stats.refreshed, 0);
        assert_eq!(stats.preserved, 0);
        assert_eq!(stats.unchanged, 1);
    }
}
