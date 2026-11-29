use super::super::conformance::{self, Control, Fact, Factory, Harness, Snapshot};
use super::*;
use crate::agents::{AgentInput, AgentsRegistry, PgAgents};
use boss_core::publish::PublishMode;
use boss_testing::TestDb;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Barrier, Notify};

pub(super) struct Boundary {
    control: Control,
    first: AtomicBool,
    entries: AtomicUsize,
    barrier: Barrier,
    reached: Notify,
}

impl Boundary {
    fn new(control: Control) -> Self {
        Self {
            control,
            first: AtomicBool::new(true),
            entries: AtomicUsize::new(0),
            barrier: Barrier::new(2),
            reached: Notify::new(),
        }
    }

    pub(super) async fn enter(&self) -> Control {
        if self.control == Control::ConcurrentStarts
            && self.entries.fetch_add(1, Ordering::SeqCst) < 2
        {
            self.barrier.wait().await;
        }
        if self.first.swap(false, Ordering::SeqCst) {
            self.control
        } else {
            Control::Ordinary
        }
    }

    pub(super) async fn pause(&self) {
        self.reached.notify_one();
        std::future::pending::<()>().await;
    }
}

struct PgHarness {
    db: TestDb,
    repository: Arc<PgRootOwnershipRepository>,
    boundary: Arc<Boundary>,
}

#[async_trait]
impl Harness for PgHarness {
    fn repository(&self) -> Arc<dyn RootOwnershipRepository> {
        self.repository.clone()
    }

    async fn snapshot(&self) -> Result<Snapshot, OwnershipError> {
        // Three independent durable stores in ONE database snapshot. In
        // particular, the fact is never synthesized from the returned receipt.
        let mut tx = self.db.pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let states: Vec<sqlx::types::Json<OwnershipState>> =
            sqlx::query_scalar("SELECT state FROM root_invocation_ownership ORDER BY actor")
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?;
        let receipts: Vec<sqlx::types::Json<OwnershipReceipt>> =
            sqlx::query_scalar("SELECT receipt FROM root_invocation_receipts ORDER BY request_id")
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?;
        let rows: Vec<(DateTime<Utc>, serde_json::Value)> = sqlx::query_as(
            "SELECT timestamp, payload FROM event_outbox WHERE kind = $1 ORDER BY id",
        )
        .bind(RECORDED_KIND)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let facts = rows
            .into_iter()
            .map(|(at, payload)| {
                let receipt: OwnershipReceipt = serde_json::from_value(payload["receipt"].clone())
                    .map_err(|_| OwnershipError::Invalid)?;
                let actor: ActorId = serde_json::from_value(payload["_actor"].clone())
                    .map_err(|_| OwnershipError::Invalid)?;
                if at.timestamp_micros() != receipt.change.recorded_at.timestamp_micros() {
                    return Err(OwnershipError::Invalid);
                }
                // PostgreSQL's envelope has microsecond precision; the complete
                // original instant lives in the independently read JSONB fact.
                Ok(Fact {
                    at: receipt.change.recorded_at,
                    actor,
                    change: receipt.change,
                })
            })
            .collect::<Result<Vec<_>, OwnershipError>>()?;
        tx.commit().await.map_err(storage)?;
        Ok(Snapshot {
            states: states.into_iter().map(|s| s.0).collect(),
            receipts: receipts.into_iter().map(|r| r.0).collect(),
            facts,
        })
    }

    async fn reached_boundary(&self) -> Result<(), OwnershipError> {
        self.boundary.reached.notified().await;
        Ok(())
    }
}

struct PgFactory {
    suppress_fact: bool,
}

#[async_trait]
impl Factory for PgFactory {
    async fn fresh(&self, control: Control) -> Result<Arc<dyn Harness>, OwnershipError> {
        let db = TestDb::new().await;
        if self.suppress_fact {
            // A causal fault in the REAL outbox INSERT, on this private
            // database only. The snapshot still reads what PostgreSQL holds.
            sqlx::raw_sql("CREATE FUNCTION omit_root_fact() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind = 'jobs.root_invocation.recorded' THEN RETURN NULL; END IF; RETURN NEW; END $$; CREATE TRIGGER omit_root_fact BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION omit_root_fact();").execute(&db.pool).await.map_err(storage)?;
        }
        let boundary = Arc::new(Boundary::new(control));
        let mut repository = PgRootOwnershipRepository::new(db.pool.clone());
        repository.boundary = Some(boundary.clone());
        Ok(Arc::new(PgHarness {
            db,
            repository: Arc::new(repository),
            boundary,
        }))
    }
}

#[tokio::test]
async fn postgres_passes_the_reusable_contract_at_real_transaction_boundaries() {
    conformance::check(&PgFactory {
        suppress_fact: false,
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn qualification_detects_an_actual_missing_postgres_outbox_fact() {
    let failure = conformance::check(&PgFactory {
        suppress_fact: true,
    })
    .await
    .unwrap_err();
    assert_eq!(failure.case, "concurrent");
    assert_eq!(
        failure.detail,
        "row, original receipts and audit facts disagree"
    );
}

#[tokio::test]
async fn concurrent_duplicate_requests_copy_one_original_observation_and_fact() {
    let harness = PgFactory {
        suppress_fact: false,
    }
    .fresh(Control::ConcurrentStarts)
    .await
    .unwrap();
    let repository = harness.repository();
    let first = change();
    let mut duplicate = first.clone();
    duplicate.observation.evidence = Uuid::from_u128(77);
    duplicate.recorded_at += Duration::nanoseconds(42);
    let (first_stamp, duplicate_stamp) = (stamp(&first), stamp(&duplicate));
    let (a, b) = tokio::join!(
        repository.compare_and_record(&first, &first_stamp),
        repository.compare_and_record(&duplicate, &duplicate_stamp)
    );
    let (original, reconciled) = match (a.unwrap(), b.unwrap()) {
        (RecordOutcome::Recorded(original), RecordOutcome::Reconciled(reconciled))
        | (RecordOutcome::Reconciled(reconciled), RecordOutcome::Recorded(original)) => {
            (original, reconciled)
        }
        outcomes => panic!("one recording and one original reconciliation required: {outcomes:?}"),
    };
    assert_eq!(original, reconciled);
    assert_eq!(
        repository.receipt(first.request.id).await.unwrap(),
        Some(original.clone())
    );
    let snapshot = harness.snapshot().await.unwrap();
    assert_eq!(snapshot.states, vec![original.state.clone()]);
    assert_eq!(snapshot.receipts, vec![original.clone()]);
    assert_eq!(snapshot.facts.len(), 1);
    assert_eq!(snapshot.facts[0].change, original.change);
}

fn change() -> OwnershipChange {
    let at = DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(1_700_000_000);
    let binding = RootBinding {
        actor: ActorId::RegisteredAgent("agent-pg-root".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(11),
        adapter: "test-native".into(),
    };
    OwnershipChange {
        request: OwnershipRequest {
            id: Uuid::from_u128(12),
            expected_generation: 0,
            binding: binding.clone(),
            renew_before: at + Duration::seconds(60),
        },
        observation: LifecycleObservation {
            binding,
            state: Lifecycle::Running,
            observed_at: at,
            evidence: Uuid::from_u128(13),
        },
        recorded_at: at,
        window: ObservationWindow {
            max_age_seconds: 30,
            max_lease_seconds: 120,
        },
    }
}

fn stamp(change: &OwnershipChange) -> EventStamp {
    EventStamp::new("jobs", change.request.binding.actor.clone()).with_timestamp(change.recorded_at)
}

const ROOT_ALIAS: &str = "root-fixture@example.test";

fn root_fixture(id: &str, aliases: &[&str]) -> AgentInput {
    AgentInput {
        id: id.into(),
        display_name: id.into(),
        default_model: "opus-5[1m]".into(),
        aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
        factory_rotation: None,
        model_class: None,
        role: None,
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        stations: None,
    }
}

async fn register_root_fixtures(roster: &PgAgents) {
    roster
        .publish(
            &[
                root_fixture("agent-pg-root", &[ROOT_ALIAS]),
                root_fixture("agent-pg-other", &[]),
            ],
            PublishMode::InsertIfAbsent,
            &stamp(&change()),
        )
        .await
        .unwrap();
}

fn bound_repository(db: &TestDb) -> PgRootOwnershipRepository {
    PgRootOwnershipRepository::with_ingress_actor(db.pool.clone(), ROOT_ALIAS)
}

#[tokio::test]
async fn a_reassigned_ingress_alias_cannot_record_its_old_actor() {
    let db = TestDb::new().await;
    let roster = PgAgents::new(db.pool.clone());
    register_root_fixtures(&roster).await;
    let original =
        CanonicalRootActor::from_registry(&roster.list().await.unwrap(), ROOT_ALIAS).unwrap();
    let repository = bound_repository(&db);
    let requested = change();
    assert_eq!(original.actor_id(), &requested.request.binding.actor);

    // A publisher moves the login and introduces a competing alias after
    // the caller read the roster, but before the ownership transaction.
    roster
        .publish(
            &[root_fixture(
                "agent-pg-other",
                &[ROOT_ALIAS, "agent-pg-root"],
            )],
            PublishMode::Take,
            &stamp(&change()),
        )
        .await
        .unwrap();
    assert_eq!(
        repository
            .compare_and_record(&requested, &stamp(&requested))
            .await,
        Err(OwnershipError::ActorMismatch)
    );

    let direct = PgRootOwnershipRepository::with_ingress_actor(db.pool.clone(), "agent-pg-root");
    assert_eq!(
        direct
            .compare_and_record(&requested, &stamp(&requested))
            .await,
        Err(OwnershipError::AmbiguousActor)
    );

    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM root_invocation_ownership),
                (SELECT count(*) FROM root_invocation_receipts),
                (SELECT count(*) FROM event_outbox WHERE kind = $1)",
    )
    .bind(RECORDED_KIND)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0));

    let mut reassigned = requested;
    reassigned.request.binding.actor = ActorId::RegisteredAgent("agent-pg-other".into());
    reassigned.observation.binding = reassigned.request.binding.clone();
    assert!(matches!(
        repository
            .compare_and_record(&reassigned, &stamp(&reassigned))
            .await
            .unwrap(),
        RecordOutcome::Recorded(_)
    ));
}

#[tokio::test]
async fn registry_writes_cannot_overtake_a_judged_root_before_commit() {
    let db = TestDb::new().await;
    register_root_fixtures(&PgAgents::new(db.pool.clone())).await;
    let boundary = Arc::new(Boundary::new(Control::PauseBeforeCommit));
    let mut repository = bound_repository(&db);
    repository.boundary = Some(boundary.clone());
    let requested = change();
    let stamp = stamp(&requested);
    let write = repository.compare_and_record(&requested, &stamp);
    tokio::pin!(write);
    tokio::select! {
        result = &mut write => panic!("ownership transaction returned before its pause: {result:?}"),
        _ = boundary.reached.notified() => {}
    }

    for sql in [
        "LOCK TABLE agents IN ROW EXCLUSIVE MODE NOWAIT",
        "LOCK TABLE actor_aliases IN ROW EXCLUSIVE MODE NOWAIT",
    ] {
        let mut publisher = db.pool.begin().await.unwrap();
        let error = sqlx::query(sql).execute(&mut *publisher).await.unwrap_err();
        assert_eq!(
            error
                .as_database_error()
                .and_then(|err| err.code())
                .as_deref(),
            Some("55P03"),
            "{error}"
        );
        publisher.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn postgres_retains_the_real_row_and_original_receipt() {
    let db = TestDb::new().await;
    let repository = PgRootOwnershipRepository::new(db.pool.clone());
    let change = change();
    let outcome = repository
        .compare_and_record(&change, &stamp(&change))
        .await
        .unwrap();
    assert!(matches!(outcome, RecordOutcome::Recorded(_)));
    assert_eq!(
        repository
            .read(&change.request.binding.actor)
            .await
            .unwrap(),
        Some(outcome.receipt().state.clone())
    );
    assert_eq!(
        repository.receipt(change.request.id).await.unwrap(),
        Some(outcome.receipt().clone())
    );
}

#[tokio::test]
async fn stale_generation_and_changed_identity_write_nothing_while_another_actor_can_record() {
    let harness = PgFactory {
        suppress_fact: false,
    }
    .fresh(Control::Ordinary)
    .await
    .unwrap();
    let repository = harness.repository();
    let first = change();
    repository
        .compare_and_record(&first, &stamp(&first))
        .await
        .unwrap();
    let before = harness.snapshot().await.unwrap();
    let mut stale = first.clone();
    stale.request.id = Uuid::from_u128(21);
    assert_eq!(
        repository.compare_and_record(&stale, &stamp(&stale)).await,
        Err(OwnershipError::GenerationChanged)
    );
    let mut changed = first.clone();
    changed.request.binding.invocation = Uuid::from_u128(22);
    changed.observation.binding = changed.request.binding.clone();
    assert_eq!(
        repository
            .compare_and_record(&changed, &stamp(&changed))
            .await,
        Err(OwnershipError::RequestChanged)
    );
    assert_eq!(harness.snapshot().await.unwrap(), before);
    let mut other = stale;
    other.request.binding.actor = ActorId::RegisteredAgent("agent-other-root".into());
    other.observation.binding = other.request.binding.clone();
    repository
        .compare_and_record(&other, &stamp(&other))
        .await
        .unwrap();
    assert_eq!(harness.snapshot().await.unwrap().states.len(), 2);
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        Some(before.states[0].clone())
    );
}

#[tokio::test]
async fn an_actual_outbox_error_rolls_back_the_row_and_receipt_too() {
    let db = TestDb::new().await;
    sqlx::raw_sql("CREATE FUNCTION fail_root_fact() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind = 'jobs.root_invocation.recorded' THEN RAISE EXCEPTION 'causal private outbox failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER fail_root_fact BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION fail_root_fact();").execute(&db.pool).await.unwrap();
    let repository = PgRootOwnershipRepository::new(db.pool.clone());
    let change = change();
    assert_eq!(
        repository
            .compare_and_record(&change, &stamp(&change))
            .await,
        Err(OwnershipError::Unavailable)
    );
    assert_eq!(
        repository
            .read(&change.request.binding.actor)
            .await
            .unwrap(),
        None
    );
    assert_eq!(repository.receipt(change.request.id).await.unwrap(), None);
    let counts: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM root_invocation_ownership), (SELECT count(*) FROM root_invocation_receipts), (SELECT count(*) FROM event_outbox WHERE kind = 'jobs.root_invocation.recorded')").fetch_one(&db.pool).await.unwrap();
    assert_eq!(counts, (0, 0, 0));
}

#[tokio::test]
async fn jsonb_preserves_nanoseconds_and_the_generation_has_no_second_copy() {
    let db = TestDb::new().await;
    let repository = PgRootOwnershipRepository::new(db.pool.clone());
    let mut first = change();
    first.recorded_at += Duration::nanoseconds(123_456_789);
    first.observation.observed_at = first.recorded_at;
    let original = repository
        .compare_and_record(&first, &stamp(&first))
        .await
        .unwrap()
        .into_receipt();
    assert_eq!(
        repository.receipt(first.request.id).await.unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        Some(original.state.clone())
    );
    let mut high = original.state;
    high.generation = u64::MAX;
    high.latest.request.expected_generation = u64::MAX - 1;
    sqlx::query("UPDATE root_invocation_ownership SET state = $1 WHERE actor = $2")
        .bind(sqlx::types::Json(&high))
        .bind(first.request.binding.actor.to_string())
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        Some(high.clone())
    );
    let mut overflow = first;
    overflow.request.id = Uuid::from_u128(99);
    overflow.request.expected_generation = u64::MAX;
    assert_eq!(
        repository
            .compare_and_record(&overflow, &stamp(&overflow))
            .await,
        Err(OwnershipError::Invalid)
    );
    assert_eq!(
        repository
            .read(&overflow.request.binding.actor)
            .await
            .unwrap(),
        Some(high)
    );
    // The actor index cannot silently name another binding; generation is
    // derived from the exact JSON that typed reads validate and CAS judges.
    assert!(
        sqlx::query("UPDATE root_invocation_ownership SET actor = 'agent-wrong-index'")
            .execute(&db.pool)
            .await
            .is_err()
    );
    assert!(sqlx::query("UPDATE root_invocation_ownership SET state = jsonb_set(state, '{generation}', '18446744073709551616')").execute(&db.pool).await.is_err());
}

struct DarkBus;

#[async_trait]
impl boss_core::port::EventBus for DarkBus {
    async fn publish(
        &self,
        _event: boss_core::event::Event,
    ) -> Result<(), boss_core::port::EventBusError> {
        Err(boss_core::port::EventBusError::ConnectionLost(
            "private fixture".into(),
        ))
    }
    async fn subscribe(
        &self,
        _pattern: &str,
    ) -> Result<Box<dyn boss_core::port::EventStream>, boss_core::port::EventBusError> {
        Err(boss_core::port::EventBusError::SubscribeFailed(
            "unused".into(),
        ))
    }
}

#[tokio::test]
async fn replay_from_actual_audit_facts_reproduces_both_projections_and_detects_drift() {
    let db = TestDb::new().await;
    let repository = PgRootOwnershipRepository::new(db.pool.clone());
    let first = change();
    repository
        .compare_and_record(&first, &stamp(&first))
        .await
        .unwrap();
    let mut second = first.clone();
    second.request.id = Uuid::from_u128(23);
    second.request.expected_generation = 1;
    second.recorded_at += Duration::seconds(1);
    second.observation.observed_at = second.recorded_at;
    second.request.renew_before += Duration::seconds(1);
    repository
        .compare_and_record(&second, &stamp(&second))
        .await
        .unwrap();
    let bus: Arc<dyn boss_core::port::EventBus> = Arc::new(DarkBus);
    let drained = boss_events::outbox::drain_outbox_once(&db.pool, &bus, 100)
        .await
        .unwrap();
    assert_eq!(drained.audit_inserted, 2);
    let rows: Vec<(DateTime<Utc>, serde_json::Value)> =
        sqlx::query_as("SELECT timestamp, payload FROM audit_log WHERE kind = $1 ORDER BY id")
            .bind(RECORDED_KIND)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    let mut state = None;
    let mut receipts = Vec::new();
    for (at, payload) in rows {
        let receipt: OwnershipReceipt = serde_json::from_value(payload["receipt"].clone()).unwrap();
        assert_eq!(
            payload["_actor"],
            serde_json::to_value(&receipt.change.request.binding.actor).unwrap()
        );
        assert_eq!(
            at.timestamp_micros(),
            receipt.change.recorded_at.timestamp_micros()
        );
        let rebuilt = apply(state.as_ref(), &receipt.change).unwrap();
        assert_eq!(rebuilt, receipt.state);
        state = Some(rebuilt);
        receipts.push(receipt);
    }
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        state
    );
    for receipt in receipts {
        assert_eq!(
            repository.receipt(receipt.change.request.id).await.unwrap(),
            Some(receipt)
        );
    }
    // A corrupt live projection must disagree with the independent audit
    // fold. Comparing the live adapter against itself would miss this.
    sqlx::query("UPDATE root_invocation_ownership SET state = jsonb_set(state, '{latest,observation,evidence}', to_jsonb($1::text))").bind(Uuid::from_u128(999).to_string()).execute(&db.pool).await.unwrap();
    assert_ne!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        state
    );
}

/// f2c69139 / review bc5216ed: independent actor locks cannot order one request id.
#[tokio::test]
async fn regression_same_request_id_across_actors_returns_request_changed() {
    for _ in 0..5 {
        let harness = PgFactory {
            suppress_fact: false,
        }
        .fresh(Control::ConcurrentStarts)
        .await
        .unwrap();
        let repository = harness.repository();
        let first = change();
        let mut other = first.clone();
        other.request.binding.actor = ActorId::RegisteredAgent("agent-other-root".into());
        other.observation.binding = other.request.binding.clone();
        let (first_stamp, other_stamp) = (stamp(&first), stamp(&other));
        // Both calls meet at the entry barrier; the request lock, rather
        // than either independent actor lock, orders this shared identity.
        let (a, b) = tokio::join!(
            repository.compare_and_record(&first, &first_stamp),
            repository.compare_and_record(&other, &other_stamp)
        );
        let winner = match (a, b) {
            (Ok(RecordOutcome::Recorded(winner)), Err(OwnershipError::RequestChanged))
            | (Err(OwnershipError::RequestChanged), Ok(RecordOutcome::Recorded(winner))) => winner,
            outcomes => panic!("same-id cross-actor race misnamed: {outcomes:?}"),
        };
        assert!(winner.change == first || winner.change == other);
        let snapshot = harness.snapshot().await.unwrap();
        assert_eq!(snapshot.states, vec![winner.state.clone()]);
        assert_eq!(snapshot.receipts, vec![winner.clone()]);
        assert_eq!(snapshot.facts.len(), 1);
        assert_eq!(snapshot.facts[0].change, winner.change);
    }
}

/// The declared unknown hooks do not exercise the adapter's real COMMIT error.
#[tokio::test]
async fn regression_real_commit_failure_is_unknown_and_same_request_retry_records() {
    let db = TestDb::new().await;
    sqlx::raw_sql("CREATE FUNCTION fail_root_at_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'private deferred failure at COMMIT'; END $$; CREATE CONSTRAINT TRIGGER fail_root_at_commit AFTER INSERT ON root_invocation_receipts DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_root_at_commit();").execute(&db.pool).await.unwrap();
    let repository: Arc<dyn RootOwnershipRepository> =
        Arc::new(PgRootOwnershipRepository::new(db.pool.clone()));
    let first = change();
    assert_eq!(
        repository.compare_and_record(&first, &stamp(&first)).await,
        Err(OwnershipError::CommitUnknown(first.request.id))
    );
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        None
    );
    assert_eq!(repository.receipt(first.request.id).await.unwrap(), None);
    let counts = "SELECT (SELECT count(*) FROM root_invocation_ownership), (SELECT count(*) FROM root_invocation_receipts), (SELECT count(*) FROM event_outbox WHERE kind = $1)";
    let before: (i64, i64, i64) = sqlx::query_as(counts)
        .bind(RECORDED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(before, (0, 0, 0));
    sqlx::raw_sql("DROP TRIGGER fail_root_at_commit ON root_invocation_receipts;")
        .execute(&db.pool)
        .await
        .unwrap();
    let retry = repository
        .compare_and_record(&first, &stamp(&first))
        .await
        .unwrap();
    assert!(matches!(retry, RecordOutcome::Recorded(_)));
    assert_eq!(retry.receipt().change, first);
    assert_eq!(
        repository.read(&first.request.binding.actor).await.unwrap(),
        Some(retry.receipt().state.clone())
    );
    assert_eq!(
        repository.receipt(first.request.id).await.unwrap(),
        Some(retry.into_receipt())
    );
    let after: (i64, i64, i64) = sqlx::query_as(counts)
        .bind(RECORDED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, (1, 1, 1));
}
