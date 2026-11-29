use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Barrier, Mutex, Notify};

#[derive(Clone, Copy)]
enum Fault {
    None,
    BlindWrite,
    MissingFact,
    /// Judges the actor row alone, as every adapter did before review 798ff595.
    RowOnly,
}

struct Store {
    state: Mutex<Snapshot>,
    control: Control,
    first: AtomicBool,
    entered: Notify,
    start: Option<Barrier>,
    fault: Fault,
}

#[async_trait]
impl RootOwnershipRepository for Store {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        Ok(self
            .state
            .lock()
            .await
            .states
            .iter()
            .find(|state| state.latest.request.binding.actor == *actor)
            .cloned())
    }

    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        Ok(self
            .state
            .lock()
            .await
            .receipts
            .iter()
            .find(|receipt| receipt.change.request.id == id)
            .cloned())
    }

    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        if let Some(start) = &self.start {
            start.wait().await;
        }
        if stamp.actor() != &change.request.binding.actor || stamp.timestamp != change.recorded_at {
            return Err(OwnershipError::ActorMismatch);
        }
        let mut state = self.state.lock().await;
        if let Some(original) = state
            .receipts
            .iter()
            .find(|r| r.change.request.id == change.request.id)
        {
            return if original.change.request == change.request {
                Ok(RecordOutcome::Reconciled(original.clone()))
            } else {
                Err(OwnershipError::RequestChanged)
            };
        }
        let current = state
            .states
            .iter()
            .find(|s| s.latest.request.binding.actor == change.request.binding.actor);
        let binding = &change.request.binding;
        let released = state.receipts.iter().find(|r| {
            r.change.observation.state == Lifecycle::Stopped
                && r.change.request.binding.actor == binding.actor
                && r.change.request.binding.invocation == binding.invocation
        });
        let next = admit(
            if matches!(self.fault, Fault::BlindWrite) {
                None
            } else {
                current
            },
            if matches!(self.fault, Fault::RowOnly) {
                None
            } else {
                released
            },
            change,
        )?;
        let first = self.first.swap(false, Ordering::SeqCst);
        if first && self.control == Control::RejectBeforeCommit {
            return Err(OwnershipError::Unavailable);
        }
        if first && self.control == Control::UnknownBeforeCommit {
            return Err(OwnershipError::CommitUnknown(change.request.id));
        }
        if first && self.control == Control::PauseBeforeCommit {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        let receipt = OwnershipReceipt {
            change: change.clone(),
            state: next.clone(),
        };
        state
            .states
            .retain(|s| s.latest.request.binding.actor != change.request.binding.actor);
        state.states.push(next);
        state.receipts.push(receipt.clone());
        if !matches!(self.fault, Fault::MissingFact) {
            state.facts.push(Fact {
                change: change.clone(),
                actor: stamp.actor().clone(),
                at: stamp.timestamp,
            });
        }
        // This is the actual aggregate commit: no await separates row,
        // receipt or audit fact. Postcommit controls occur after unlocking.
        drop(state);
        if first && self.control == Control::UnknownAfterCommit {
            return Err(OwnershipError::CommitUnknown(change.request.id));
        }
        if first && self.control == Control::PauseAfterCommit {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(RecordOutcome::Recorded(receipt))
    }
}

struct StoreHarness {
    store: Arc<Store>,
}

#[async_trait]
impl Harness for StoreHarness {
    fn repository(&self) -> Arc<dyn RootOwnershipRepository> {
        self.store.clone()
    }
    async fn snapshot(&self) -> Result<Snapshot, OwnershipError> {
        Ok(self.store.state.lock().await.clone())
    }
    async fn reached_boundary(&self) -> Result<(), OwnershipError> {
        self.store.entered.notified().await;
        Ok(())
    }
}

struct StoreFactory {
    fault: Fault,
}

#[async_trait]
impl Factory for StoreFactory {
    async fn fresh(&self, control: Control) -> Result<Arc<dyn Harness>, OwnershipError> {
        Ok(Arc::new(StoreHarness {
            store: Arc::new(Store {
                state: Mutex::new(Snapshot::default()),
                control,
                first: AtomicBool::new(true),
                entered: Notify::new(),
                start: (control == Control::ConcurrentStarts).then(|| Barrier::new(2)),
                fault: self.fault,
            }),
        }))
    }
}

#[tokio::test]
async fn the_reusable_contract_checks_an_atomic_adapter_at_its_actual_commit_boundaries() {
    check(&StoreFactory { fault: Fault::None }).await.unwrap();
}

#[tokio::test]
async fn the_same_contract_rejects_an_adapter_that_blindly_overwrites_the_owner() {
    let error = check(&StoreFactory {
        fault: Fault::BlindWrite,
    })
    .await
    .unwrap_err();
    assert_eq!(error.case, "concurrent");
    assert_eq!(
        error.detail,
        "concurrent roots did not have exactly one winner"
    );
}

#[tokio::test]
async fn the_same_contract_rejects_a_receipt_and_row_without_their_atomic_audit_fact() {
    let error = check(&StoreFactory {
        fault: Fault::MissingFact,
    })
    .await
    .unwrap_err();
    assert_eq!(error.case, "concurrent");
    assert_eq!(
        error.detail,
        "row, original receipts and audit facts disagree"
    );
}

// Review 798ff595: an adapter that judges only the actor row passes every
// case that existed before it, so the suite must name the one it fails.
#[tokio::test]
async fn the_same_contract_rejects_an_adapter_that_forgets_an_earlier_release() {
    let error = check(&StoreFactory {
        fault: Fault::RowOnly,
    })
    .await
    .unwrap_err();
    assert_eq!(error.case, "no return");
    assert_eq!(
        error.detail,
        "a released invocation returned after a later owner stopped"
    );
}
