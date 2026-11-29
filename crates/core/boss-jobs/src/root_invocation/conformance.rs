//! Reusable qualification for RootOwnershipRepository adapters (N1).
//! Enabled only for tests/test-support. This admits no root or production
//! adapter. A harness must inspect its REAL isolated row, receipt and outbox
//! stores; deriving a snapshot from the returned receipt proves nothing.

use super::*;
use std::sync::Arc;

/// Faults belong at the adapter's actual transaction boundary, never in a
/// wrapper that invents a receipt or substitutes a different repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Ordinary,
    /// Both calls meet at the adapter's entry before taking the owning lock.
    ConcurrentStarts,
    RejectBeforeCommit,
    UnknownBeforeCommit,
    UnknownAfterCommit,
    PauseBeforeCommit,
    PauseAfterCommit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub change: OwnershipChange,
    pub actor: ActorId,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub states: Vec<OwnershipState>,
    pub receipts: Vec<OwnershipReceipt>,
    pub facts: Vec<Fact>,
}

/// Inspection and deterministic boundary controls for one fresh isolated store.
/// `reached_boundary` observes the requested pause AFTER the adapter has
/// actually reached it. Cancellation must then abandon that same future.
#[async_trait]
pub trait Harness: Send + Sync {
    fn repository(&self) -> Arc<dyn RootOwnershipRepository>;
    async fn snapshot(&self) -> Result<Snapshot, OwnershipError>;
    async fn reached_boundary(&self) -> Result<(), OwnershipError>;
}

#[async_trait]
pub trait Factory: Send + Sync {
    /// Every call uses a new empty namespace. Controls are one-shot and may
    /// neither change ownership rules nor affect the original-receipt reader.
    async fn fresh(&self, control: Control) -> Result<Arc<dyn Harness>, OwnershipError>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("root ownership conformance {case}: {detail}")]
pub struct Failure {
    pub case: &'static str,
    pub detail: &'static str,
}

fn require(ok: bool, case: &'static str, detail: &'static str) -> Result<(), Failure> {
    if ok {
        Ok(())
    } else {
        Err(Failure { case, detail })
    }
}

fn failed(case: &'static str, detail: &'static str) -> Failure {
    Failure { case, detail }
}

fn sample(id: u128, invocation: u128, generation: u64) -> OwnershipChange {
    let at = DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(1_700_000_000);
    let binding = RootBinding {
        actor: ActorId::RegisteredAgent("agent-conformance".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(invocation),
        adapter: "conformance-fixture".into(),
    };
    OwnershipChange {
        request: OwnershipRequest {
            id: Uuid::from_u128(id),
            expected_generation: generation,
            binding: binding.clone(),
            renew_before: at + Duration::seconds(60),
        },
        observation: LifecycleObservation {
            binding,
            state: Lifecycle::Running,
            observed_at: at,
            evidence: Uuid::from_u128(20),
        },
        recorded_at: at,
        window: ObservationWindow {
            max_age_seconds: 30,
            max_lease_seconds: 120,
        },
    }
}

fn stamp(change: &OwnershipChange) -> EventStamp {
    EventStamp::new(
        "root-ownership-conformance",
        change.request.binding.actor.clone(),
    )
    .with_timestamp(change.recorded_at)
}

fn expected(changes: &[OwnershipChange]) -> Result<Snapshot, Failure> {
    let mut snapshot = Snapshot::default();
    let mut current = None;
    for change in changes {
        let state = apply(current.as_ref(), change)
            .map_err(|_| failed("fixture", "invalid expected transition"))?;
        snapshot.receipts.push(OwnershipReceipt {
            change: change.clone(),
            state: state.clone(),
        });
        snapshot.facts.push(Fact {
            change: change.clone(),
            actor: change.request.binding.actor.clone(),
            at: change.recorded_at,
        });
        current = Some(state);
    }
    snapshot.states.extend(current);
    Ok(snapshot)
}

fn equal(mut actual: Snapshot, mut expected: Snapshot) -> bool {
    actual
        .states
        .sort_by_key(|s| s.latest.request.binding.actor.to_string());
    expected
        .states
        .sort_by_key(|s| s.latest.request.binding.actor.to_string());
    actual.receipts.sort_by_key(|r| r.change.request.id);
    expected.receipts.sort_by_key(|r| r.change.request.id);
    actual.facts.sort_by_key(|f| f.change.request.id);
    expected.facts.sort_by_key(|f| f.change.request.id);
    actual == expected
}

async fn snapshot(
    harness: &dyn Harness,
    wanted: Snapshot,
    case: &'static str,
) -> Result<(), Failure> {
    let actual = harness
        .snapshot()
        .await
        .map_err(|_| failed(case, "atomic store inspection unavailable"))?;
    require(
        equal(actual, wanted),
        case,
        "row, original receipts and audit facts disagree",
    )
}

async fn fresh(
    factory: &dyn Factory,
    control: Control,
    case: &'static str,
) -> Result<Arc<dyn Harness>, Failure> {
    let harness = factory
        .fresh(control)
        .await
        .map_err(|_| failed(case, "fresh isolated adapter unavailable"))?;
    snapshot(harness.as_ref(), Snapshot::default(), case).await?;
    Ok(harness)
}

/// Run the same contract against every adapter, including a broken adapter as
/// the suite's negative control. Success qualifies ONLY these fixture cases.
pub async fn check(factory: &dyn Factory) -> Result<(), Failure> {
    let case = "concurrent";
    let harness = fresh(factory, Control::ConcurrentStarts, case).await?;
    let repository = harness.repository();
    let (a, b) = (sample(100, 1, 0), sample(101, 2, 0));
    let (sa, sb) = (stamp(&a), stamp(&b));
    let (one, two) = tokio::join!(
        repository.compare_and_record(&a, &sa),
        repository.compare_and_record(&b, &sb)
    );
    let (winner, loser, change) = match (one, two) {
        (Ok(winner), Err(loser)) => (winner, loser, a),
        (Err(loser), Ok(winner)) => (winner, loser, b),
        _ => {
            return Err(failed(
                case,
                "concurrent roots did not have exactly one winner",
            ));
        }
    };
    require(
        matches!(winner, RecordOutcome::Recorded(_)) && loser == OwnershipError::GenerationChanged,
        case,
        "winner/loser outcomes do not preserve the CAS generation fence",
    )?;
    let wanted = expected(std::slice::from_ref(&change))?;
    require(
        winner.receipt() == &wanted.receipts[0],
        case,
        "winner receipt differs from its actual input",
    )?;
    snapshot(harness.as_ref(), wanted, case).await?;

    let case = "duplicate";
    let harness = fresh(factory, Control::Ordinary, case).await?;
    let repository = harness.repository();
    let first = sample(100, 1, 0);
    let original = repository
        .compare_and_record(&first, &stamp(&first))
        .await
        .map_err(|_| failed(case, "initial record failed"))?;
    let mut duplicate = first.clone();
    duplicate.observation.evidence = Uuid::from_u128(99);
    duplicate.recorded_at += Duration::seconds(1);
    let replay = repository
        .compare_and_record(&duplicate, &stamp(&duplicate))
        .await
        .map_err(|_| {
            failed(
                case,
                "same request with different observation did not reconcile",
            )
        })?;
    require(
        matches!(original, RecordOutcome::Recorded(_))
            && replay == RecordOutcome::Reconciled(original.receipt().clone()),
        case,
        "duplicate did not copy the exact retained original",
    )?;
    let mut changed = duplicate.clone();
    changed.request.renew_before += Duration::seconds(1);
    require(
        repository
            .compare_and_record(&changed, &stamp(&changed))
            .await
            == Err(OwnershipError::RequestChanged),
        case,
        "changed input reused an idempotency identity",
    )?;
    snapshot(
        harness.as_ref(),
        expected(std::slice::from_ref(&first))?,
        case,
    )
    .await?;
    let mut renewal = sample(101, 1, 1);
    renewal.recorded_at += Duration::seconds(2);
    renewal.observation.observed_at = renewal.recorded_at;
    renewal.request.renew_before += Duration::seconds(2);
    repository
        .compare_and_record(&renewal, &stamp(&renewal))
        .await
        .map_err(|_| failed(case, "valid later renewal failed"))?;
    require(
        repository.receipt(first.request.id).await == Ok(Some(original.receipt().clone())),
        case,
        "later renewal changed the original receipt",
    )?;
    snapshot(harness.as_ref(), expected(&[first, renewal])?, case).await?;

    // N5: the owner's observed stop is recorded like any other change, and
    // only after it can another root take the actor. The stale admission
    // before the release must write nothing.
    let case = "release";
    let harness = fresh(factory, Control::Ordinary, case).await?;
    let repository = harness.repository();
    let at = |mut change: OwnershipChange, seconds: i64| {
        change.recorded_at += Duration::seconds(seconds);
        change.observation.observed_at = change.recorded_at;
        change.request.renew_before += Duration::seconds(seconds);
        change
    };
    let owner = sample(100, 1, 0);
    let mut release = at(sample(101, 1, 1), 2);
    release.observation.state = Lifecycle::Stopped;
    let successor = at(sample(102, 2, 2), 3);
    let mut written = Vec::new();
    for change in [&owner, &release] {
        let outcome = repository
            .compare_and_record(change, &stamp(change))
            .await
            .map_err(|_| failed(case, "owner or its observed stop was not recorded"))?;
        require(
            matches!(outcome, RecordOutcome::Recorded(_)),
            case,
            "a fresh change was not labelled recorded",
        )?;
        written.push(change.clone());
        if change == &owner {
            let early = at(sample(103, 2, 1), 1);
            require(
                repository.compare_and_record(&early, &stamp(&early)).await
                    == Err(OwnershipError::Occupied {
                        work_session: owner.request.binding.work_session,
                        invocation: owner.request.binding.invocation,
                        generation: 1,
                    }),
                case,
                "another root took a held actor",
            )?;
        }
    }
    let outcome = repository
        .compare_and_record(&successor, &stamp(&successor))
        .await
        .map_err(|_| failed(case, "a fresh root could not take the released actor"))?;
    require(
        matches!(outcome, RecordOutcome::Recorded(_)),
        case,
        "the successor was not labelled recorded",
    )?;
    written.push(successor);
    snapshot(harness.as_ref(), expected(&written)?, case).await?;

    // Review 798ff595 of car c4ceb7a8: the actor row keeps only its latest
    // change, so once a second owner has come and stopped it no longer names
    // the first released invocation. The adapter must refuse that return
    // from the RETAINED stop it judges inside its owning transaction, not
    // from the row alone, and write nothing; a fresh root still admits.
    let case = "no return";
    let harness = fresh(factory, Control::Ordinary, case).await?;
    let repository = harness.repository();
    let stop = |change: OwnershipChange| OwnershipChange {
        observation: LifecycleObservation {
            state: Lifecycle::Stopped,
            ..change.observation.clone()
        },
        ..change
    };
    let written = [
        sample(100, 1, 0),
        stop(at(sample(101, 1, 1), 2)),
        at(sample(102, 2, 2), 3),
        stop(at(sample(103, 2, 3), 4)),
    ];
    for change in &written {
        repository
            .compare_and_record(change, &stamp(change))
            .await
            .map_err(|_| failed(case, "successive owners and their stops were not recorded"))?;
    }
    let returning = at(sample(104, 1, 4), 5);
    require(
        repository
            .compare_and_record(&returning, &stamp(&returning))
            .await
            == Err(OwnershipError::LifecycleUnproved),
        case,
        "a released invocation returned after a later owner stopped",
    )?;
    snapshot(harness.as_ref(), expected(&written)?, case).await?;
    let fresh_root = at(sample(105, 3, 4), 6);
    repository
        .compare_and_record(&fresh_root, &stamp(&fresh_root))
        .await
        .map_err(|_| failed(case, "a fresh root could not take the released actor"))?;
    let mut written = written.to_vec();
    written.push(fresh_root);
    snapshot(harness.as_ref(), expected(&written)?, case).await?;

    let case = "ordinary rejection";
    let harness = fresh(factory, Control::RejectBeforeCommit, case).await?;
    let change = sample(100, 1, 0);
    require(
        harness
            .repository()
            .compare_and_record(&change, &stamp(&change))
            .await
            == Err(OwnershipError::Unavailable),
        case,
        "ordinary precommit failure was not its declared no-write error",
    )?;
    snapshot(harness.as_ref(), Snapshot::default(), case).await?;

    for (control, committed) in [
        (Control::UnknownBeforeCommit, false),
        (Control::UnknownAfterCommit, true),
    ] {
        let case = "unknown commit";
        let harness = fresh(factory, control, case).await?;
        let repository = harness.repository();
        let change = sample(100, 1, 0);
        require(
            repository
                .compare_and_record(&change, &stamp(&change))
                .await
                == Err(OwnershipError::CommitUnknown(change.request.id)),
            case,
            "unknown acknowledgment did not preserve the original request identity",
        )?;
        snapshot(
            harness.as_ref(),
            if committed {
                expected(std::slice::from_ref(&change))?
            } else {
                Snapshot::default()
            },
            case,
        )
        .await?;
        let retry = repository
            .compare_and_record(&change, &stamp(&change))
            .await
            .map_err(|_| {
                failed(
                    case,
                    "same-request retry could not resolve the original outcome",
                )
            })?;
        require(
            if committed {
                matches!(retry, RecordOutcome::Reconciled(_))
            } else {
                matches!(retry, RecordOutcome::Recorded(_))
            },
            case,
            "retry mislabeled recording versus historical reconciliation",
        )?;
        require(
            retry.receipt() == &expected(std::slice::from_ref(&change))?.receipts[0],
            case,
            "retry changed the original receipt",
        )?;
        snapshot(harness.as_ref(), expected(&[change])?, case).await?;
    }

    for (control, committed) in [
        (Control::PauseBeforeCommit, false),
        (Control::PauseAfterCommit, true),
    ] {
        let case = "cancellation";
        let harness = fresh(factory, control, case).await?;
        let repository = harness.repository();
        let change = sample(100, 1, 0);
        let writing = change.clone();
        let mut task = tokio::spawn(async move {
            repository
                .compare_and_record(&writing, &stamp(&writing))
                .await
        });
        tokio::select! {
            boundary = tokio::time::timeout(std::time::Duration::from_secs(10), harness.reached_boundary()) => {
                if !matches!(boundary, Ok(Ok(()))) {
                    task.abort();
                    let _ = task.await;
                    return Err(failed(case, "actual adapter commit boundary was not observed"));
                }
            },
            _ = &mut task => return Err(failed(case, "writer ended before its controlled commit boundary")),
        }
        task.abort();
        require(
            task.await.is_err_and(|error| error.is_cancelled()),
            case,
            "write future was not cancelled at its observed boundary",
        )?;
        snapshot(
            harness.as_ref(),
            if committed {
                expected(std::slice::from_ref(&change))?
            } else {
                Snapshot::default()
            },
            case,
        )
        .await?;
        require(
            harness.repository().receipt(change.request.id).await
                == Ok(if committed {
                    Some(expected(&[change])?.receipts.remove(0))
                } else {
                    None
                }),
            case,
            "cancelled write's original receipt disagrees with its durable state",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
