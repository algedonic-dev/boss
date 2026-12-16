//! Every case runs against a private TestDb, never production.

use super::*;
use crate::root_invocation::Lifecycle;
use boss_core::job::JobId;
use boss_testing::TestDb;

const ADAPTER: &str = "fixture-factory-loop";
const OBSERVER: &str = "agent-lifecycle-observer";
const MAX_AGE: i64 = 30;

fn time() -> DateTime<Utc> {
    "2026-12-07T00:00:00Z".parse().unwrap()
}

fn root() -> ActorId {
    ActorId::RegisteredAgent("agent-fixture".into())
}

fn observer() -> ActorId {
    ActorId::RegisteredAgent(OBSERVER.into())
}

fn binding_for(invocation: u128) -> RootBinding {
    RootBinding {
        actor: root(),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(invocation),
        adapter: ADAPTER.into(),
    }
}

fn binding() -> RootBinding {
    binding_for(20)
}

fn attest(
    binding: RootBinding,
    incarnation: u128,
    state: Lifecycle,
    evidence: u128,
    observed_at: DateTime<Utc>,
) -> Attestation {
    Attestation {
        observer: observer(),
        harness_incarnation: Uuid::from_u128(incarnation),
        observation: LifecycleObservation {
            binding,
            state,
            observed_at,
            evidence: Uuid::from_u128(evidence),
        },
    }
}

fn running() -> Attestation {
    attest(binding(), 30, Lifecycle::Running, 40, time())
}

/// The intake's clock: five seconds after the observation by default.
fn stamp_at(by: ActorId, at: DateTime<Utc>) -> EventStamp {
    EventStamp::new("jobs", by).with_timestamp(at)
}

fn stamp_for(attested: &Attestation) -> EventStamp {
    stamp_at(
        observer(),
        attested.observation.observed_at + Duration::seconds(5),
    )
}

/// Write one grant row directly, on TestDb, for the attestation cases and
/// for shapes `PgObserverGrantWriter` would never write itself.
///
/// `#[cfg(test)]` on the three fixture writers is redundant for the
/// compiler (this file is compiled only under the parent's
/// `#[cfg(test)] mod tests;`), and states it where the write-fact pin,
/// crates/core/boss-testing/tests/every_write_stages_a_fact.rs, which
/// reads one file at a time, can see it.
#[cfg(test)]
async fn grant(db: &TestDb, observer: &str, adapters: &[&str]) {
    sqlx::query("INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)")
        .bind(observer)
        .bind(adapters.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        .execute(&db.pool)
        .await
        .unwrap();
}

/// A private database whose registry grants the fixture observer the
/// fixture adapter.
async fn granted_db() -> TestDb {
    let db = TestDb::new().await;
    grant(&db, OBSERVER, &[ADAPTER]).await;
    db
}

#[cfg(test)]
async fn revoke(db: &TestDb) {
    sqlx::query("DELETE FROM root_lifecycle_observer_grants WHERE observer = $1")
        .bind(OBSERVER)
        .execute(&db.pool)
        .await
        .unwrap();
}

fn store(db: &TestDb) -> PgAttestationStore {
    PgAttestationStore::with_filer(db.pool.clone(), OBSERVER)
}

async fn retain(store: &PgAttestationStore, attested: &Attestation) -> Result<(), OwnershipError> {
    store
        .retain(attested, Duration::seconds(MAX_AGE), &stamp_for(attested))
        .await
}

/// (pins, attestations, facts) as PostgreSQL holds them, read independently
/// of anything the adapter returned.
async fn counts(db: &TestDb) -> (i64, i64, i64) {
    let pins: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestation_pins")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestations")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(ATTESTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (pins, rows, facts)
}

#[tokio::test]
async fn a_judged_attestation_is_retained_with_its_pin_and_one_fact() {
    let db = granted_db().await;
    let store = store(&db);
    let attested = running();
    assert_eq!(retain(&store, &attested).await, Ok(()));

    assert_eq!(store.latest(&binding()).await, Ok(Some(attested.clone())));
    assert_eq!(
        store.pinned_incarnation(&binding()).await,
        Ok(Some(Uuid::from_u128(30)))
    );
    assert_eq!(
        store.retained(Uuid::from_u128(40)).await,
        Ok(Some(attested.clone()))
    );
    assert_eq!(counts(&db).await, (1, 1, 1));

    // The fact carries the whole attestation and is signed by the observer
    // that filed it, at the intake's judgement time.
    let (at, payload): (DateTime<Utc>, serde_json::Value) =
        sqlx::query_as("SELECT timestamp, payload FROM event_outbox WHERE kind = $1")
            .bind(ATTESTED_KIND)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let carried: Attestation = serde_json::from_value(payload["attestation"].clone()).unwrap();
    assert_eq!(carried, attested);
    assert_eq!(payload["_actor"], serde_json::json!(OBSERVER));
    assert_eq!(
        at.timestamp_micros(),
        stamp_for(&attested).timestamp.timestamp_micros()
    );
}

#[tokio::test]
async fn a_replayed_evidence_id_is_refused_and_writes_nothing() {
    let db = granted_db().await;
    let store = store(&db);
    let attested = running();
    retain(&store, &attested).await.unwrap();

    // Identical, later, and under another binding: the evidence id is the
    // original native evidence, so each is the same observation again.
    let mut later = attested.clone();
    later.observation.observed_at += Duration::seconds(1);
    let mut elsewhere = attested.clone();
    elsewhere.observation.binding = binding_for(21);
    for replay in [&attested, &later, &elsewhere] {
        assert_eq!(
            retain(&store, replay).await,
            Err(OwnershipError::ObservationReplayed)
        );
    }
    assert_eq!(counts(&db).await, (1, 1, 1));
    assert_eq!(store.latest(&binding()).await, Ok(Some(attested)));
    assert_eq!(store.latest(&binding_for(21)).await, Ok(None));
}

#[tokio::test]
async fn a_later_harness_incarnation_cannot_speak_for_the_pinned_one() {
    let db = granted_db().await;
    let store = store(&db);
    let first = running();
    retain(&store, &first).await.unwrap();

    let restarted = attest(
        binding(),
        31,
        Lifecycle::Stopped,
        41,
        time() + Duration::seconds(1),
    );
    assert_eq!(
        retain(&store, &restarted).await,
        Err(OwnershipError::LifecycleUnproved)
    );
    assert_eq!(
        store.pinned_incarnation(&binding()).await,
        Ok(Some(Uuid::from_u128(30)))
    );
    assert_eq!(store.latest(&binding()).await, Ok(Some(first)));
    assert_eq!(counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn a_newer_observation_becomes_latest_and_an_older_one_is_refused() {
    let db = granted_db().await;
    let store = store(&db);
    retain(&store, &running()).await.unwrap();
    let stopped = attest(
        binding(),
        30,
        Lifecycle::Stopped,
        41,
        time() + Duration::seconds(2),
    );
    retain(&store, &stopped).await.unwrap();
    assert_eq!(store.latest(&binding()).await, Ok(Some(stopped.clone())));

    // Older news filed afterwards never masks the newer observation; an
    // equal instant is no later either, so it cannot reorder the two. A
    // Running is refused for the stop itself, whatever its date (design
    // 3c174524 D4).
    for at in [time() + Duration::seconds(1), time() + Duration::seconds(2)] {
        for (state, why) in [
            (Lifecycle::Stopped, OwnershipError::ObservationRegressed),
            (Lifecycle::Running, OwnershipError::StopAttested),
        ] {
            let stale = attest(binding(), 30, state, 42, at);
            assert_eq!(retain(&store, &stale).await, Err(why));
        }
    }
    assert_eq!(store.latest(&binding()).await, Ok(Some(stopped)));
    assert_eq!(counts(&db).await, (1, 1, 2));
}

/// Design 3c174524 D4: what a restarted observer, or a second one, files
/// after the stop is refused by name and keeps nothing. What was already
/// kept still answers as a replay, and a fresher stop still follows.
#[tokio::test]
async fn no_running_is_kept_after_a_stop_and_a_fresher_stop_still_is() {
    let db = granted_db().await;
    let store = store(&db);
    let ran = running();
    let later = |seconds, state, incarnation, evidence| {
        let at = time() + Duration::seconds(seconds);
        attest(binding(), incarnation, state, evidence, at)
    };
    let stopped = later(2, Lifecycle::Stopped, 30, 41);
    retain(&store, &ran).await.unwrap();
    retain(&store, &stopped).await.unwrap();

    let late = later(60, Lifecycle::Running, 30, 42);
    assert_eq!(
        retain(&store, &late).await,
        Err(OwnershipError::StopAttested)
    );
    assert_eq!(store.retained(Uuid::from_u128(42)).await, Ok(None));
    assert_eq!(store.latest(&binding()).await, Ok(Some(stopped.clone())));
    assert_eq!(counts(&db).await, (1, 1, 2));

    // Both kept attestations, filed again exactly, are replays as before.
    for kept in [&ran, &stopped] {
        assert_eq!(
            retain(&store, kept).await,
            Err(OwnershipError::ObservationReplayed)
        );
    }
    // Another pod under this binding is the pin's to refuse, also as before.
    let other_pod = later(61, Lifecycle::Running, 31, 43);
    assert_eq!(
        retain(&store, &other_pod).await,
        Err(OwnershipError::LifecycleUnproved)
    );
    assert_eq!(counts(&db).await, (1, 1, 2));

    // A real restart is a new invocation, and this stop says nothing of it.
    let restarted = attest(binding_for(21), 31, Lifecycle::Running, 44, time());
    assert_eq!(retain(&store, &restarted).await, Ok(()));
    let fresher = later(90, Lifecycle::Stopped, 30, 45);
    assert_eq!(retain(&store, &fresher).await, Ok(()));
    assert_eq!(store.latest(&binding()).await, Ok(Some(fresher)));
    assert_eq!(counts(&db).await, (2, 2, 4));
}

/// Two observers overlap: the first filing is held inside its transaction
/// until the second waits on it, in each order. The stop is what stands.
#[tokio::test]
async fn overlapping_observers_leave_the_stop_standing_in_either_order() {
    let db = granted_db().await;
    sqlx::raw_sql(
        "CREATE FUNCTION hold_the_filing() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN PERFORM pg_sleep(1); RETURN NEW; END $$; \
         CREATE TRIGGER hold_the_filing BEFORE INSERT ON root_lifecycle_attestations \
         FOR EACH ROW EXECUTE FUNCTION hold_the_filing();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    // Each order dates the second filing the later, so that its date alone
    // would have let it in.
    for (invocation, first, second, answer, facts) in [
        (
            20,
            Lifecycle::Stopped,
            Lifecycle::Running,
            Err(OwnershipError::StopAttested),
            1,
        ),
        (21, Lifecycle::Running, Lifecycle::Stopped, Ok(()), 3),
    ] {
        let filed = |state, evidence, seconds| {
            let at = time() + Duration::seconds(seconds);
            attest(
                binding_for(invocation),
                30,
                state,
                invocation * 100 + evidence,
                at,
            )
        };
        let (one, two) = (filed(first, 1, 0), filed(second, 2, 1));
        let stop = if first == Lifecycle::Stopped {
            one.clone()
        } else {
            two.clone()
        };
        let (a, b) = (store(&db), store(&db));
        let holding = tokio::spawn(async move { retain(&a, &one).await });
        waiting(&db, "wait_event = 'PgSleep'").await;
        let arriving = tokio::spawn(async move { retain(&b, &two).await });
        waiting(&db, "wait_event = 'advisory'").await;
        assert_eq!(holding.await.unwrap(), Ok(()));
        assert_eq!(arriving.await.unwrap(), answer, "{first:?} first");
        assert_eq!(
            store(&db).latest(&binding_for(invocation)).await,
            Ok(Some(stop))
        );
        assert_eq!(counts(&db).await.2, facts);
    }
}

/// Until some session of this private database is seen in `state`.
async fn waiting(db: &TestDb, state: &str) {
    let sql = format!(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND {state}"
    );
    for _ in 0..200 {
        let seen: i64 = sqlx::query_scalar(&sql).fetch_one(&db.pool).await.unwrap();
        if seen > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no session was ever seen with {state}");
}

/// The next `n` observations of `binding`, one second apart, each under its
/// own evidence id (`evidence`, `evidence + 1`, …), all retained.
async fn retain_series(
    store: &PgAttestationStore,
    binding: RootBinding,
    evidence: u128,
    n: u128,
) -> Vec<Attestation> {
    let mut filed = Vec::new();
    for i in 0..n {
        let at = time() + Duration::seconds(i as i64);
        let one = attest(binding.clone(), 30, Lifecycle::Running, evidence + i, at);
        assert_eq!(retain(store, &one).await, Ok(()), "observation {i}");
        filed.push(one);
    }
    filed
}

#[tokio::test]
async fn a_root_keeps_only_its_newest_attestation_and_its_pin() {
    // Backlog a4325899 part 1: the rows are bounded by the roots observed,
    // never by how often an observer files.
    let db = granted_db().await;
    let store = store(&db);
    let one = retain_series(&store, binding(), 100, 5).await;
    let other = retain_series(&store, binding_for(21), 200, 3).await;

    // One row and one pin per root, and one fact per filing.
    assert_eq!(counts(&db).await, (2, 2, 8));
    assert_eq!(store.latest(&binding()).await, Ok(one.last().cloned()));
    assert_eq!(
        store.latest(&binding_for(21)).await,
        Ok(other.last().cloned()),
        "another root's filing must not touch this root's row"
    );

    // The pin is the FIRST attestation's, whose row is gone: a restarted
    // harness still cannot speak for the old one.
    let restarted = attest(
        binding(),
        31,
        Lifecycle::Stopped,
        900,
        time() + Duration::seconds(60),
    );
    assert_eq!(
        retain(&store, &restarted).await,
        Err(OwnershipError::LifecycleUnproved)
    );
    assert_eq!(
        store.pinned_incarnation(&binding()).await,
        Ok(Some(Uuid::from_u128(30)))
    );
    assert_eq!(counts(&db).await, (2, 2, 8));
}

#[tokio::test]
async fn a_superseded_evidence_id_stays_a_replay_for_as_long_as_the_log_holds_it() {
    let db = granted_db().await;
    let store = store(&db);
    let filed = retain_series(&store, binding(), 100, 3).await;
    let first = filed[0].clone();
    let id = first.observation.evidence;
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestations WHERE evidence = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(rows, 0, "the superseded row is gone");

    // The same evidence verbatim, carried to a newer instant, and carried to
    // a root nobody has attested. The newest row alone calls the first a
    // regression and has nothing to say about the other two.
    let mut later = first.clone();
    later.observation.observed_at = time() + Duration::seconds(60);
    let mut elsewhere = first.clone();
    elsewhere.observation.binding = binding_for(21);

    // First while the facts wait in the outbox, then after the real relay and
    // the real outbox retention have left them in audit_log alone.
    for stage in ["outbox", "audit_log"] {
        for replay in [&first, &later, &elsewhere] {
            assert_eq!(
                retain(&store, replay).await,
                Err(OwnershipError::ObservationReplayed),
                "{stage}"
            );
        }
        // A filer whose COMMIT went unanswered still reconciles.
        assert_eq!(store.retained(id).await, Ok(Some(first.clone())), "{stage}");
        assert_eq!(store.retained(Uuid::from_u128(999)).await, Ok(None));
        assert_eq!(store.latest(&binding()).await, Ok(Some(filed[2].clone())));
        assert_eq!(store.latest(&binding_for(21)).await, Ok(None));
        if stage == "outbox" {
            let bus: std::sync::Arc<dyn boss_core::port::EventBus> =
                boss_testing::RecordingEventBus::new();
            let drained = boss_events::outbox::drain_outbox_once(&db.pool, &bus, 100)
                .await
                .unwrap();
            assert_eq!(drained.delivered, 3);
            let pruned = boss_events::outbox::prune_delivered_outbox(
                &db.pool,
                std::time::Duration::ZERO,
                100,
                100,
            )
            .await
            .unwrap();
            assert_eq!(pruned.deleted, 3);
        }
    }
    // Nothing above wrote: the three facts left the outbox, and no more came.
    assert_eq!(counts(&db).await, (1, 1, 0));
}

#[tokio::test]
async fn the_attestation_an_ownership_decision_cited_is_still_read_whole() {
    let db = granted_db().await;
    let store = store(&db);
    let cited = running();
    retain(&store, &cited).await.unwrap();
    let native = AttestedLifecycle::new(
        PgAttestationStore::with_filer(db.pool.clone(), OBSERVER),
        PgObserverGrants::new(db.pool.clone()),
    );
    let observation = native.observe(&binding()).await.unwrap();
    let recorded_at = time() + Duration::seconds(6);
    let owned = crate::root_invocation::apply(
        None,
        &crate::root_invocation::OwnershipChange {
            request: crate::root_invocation::OwnershipRequest {
                id: Uuid::from_u128(70),
                expected_generation: 0,
                binding: binding(),
                renew_before: recorded_at + Duration::seconds(60),
            },
            observation,
            recorded_at,
            window: crate::root_invocation::ObservationWindow {
                max_age_seconds: MAX_AGE as u32,
                max_lease_seconds: 60,
            },
        },
    )
    .unwrap();

    // Newer observations supersede the row the decision rests on.
    let stopped = attest(
        binding(),
        30,
        Lifecycle::Stopped,
        41,
        time() + Duration::seconds(9),
    );
    retain(&store, &stopped).await.unwrap();
    assert_eq!(counts(&db).await, (1, 1, 2));

    // The id the decision kept still answers the whole attestation: who
    // observed, which incarnation, and the observation it recorded.
    let evidence = owned.latest.observation.evidence;
    let read = store.retained(evidence).await.unwrap().unwrap();
    assert_eq!(read, cited);
    assert_eq!(read.observation, owned.latest.observation);
}

#[tokio::test]
async fn a_filing_that_does_not_commit_supersedes_nothing() {
    let db = granted_db().await;
    let store = store(&db);
    let first = running();
    retain(&store, &first).await.unwrap();
    // Refused at COMMIT, after every statement of the filing succeeded.
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_at_commit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'refused at commit'; END $$; \
         CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON root_lifecycle_attestations \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_at_commit();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let second = attest(
        binding(),
        30,
        Lifecycle::Stopped,
        41,
        time() + Duration::seconds(1),
    );
    assert_eq!(
        retain(&store, &second).await,
        Err(OwnershipError::CommitUnknown(Uuid::from_u128(41)))
    );
    assert_eq!(store.latest(&binding()).await, Ok(Some(first)));
    assert_eq!(store.retained(Uuid::from_u128(41)).await, Ok(None));
    assert_eq!(counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn the_filer_is_the_authenticated_ingress_never_the_attestation() {
    let db = granted_db().await;
    let attested = running();

    // Bound to another principal, the store cannot file the observer's
    // attestation, whatever the stamp says.
    let other = PgAttestationStore::with_filer(db.pool.clone(), "agent-someone-else");
    let as_other = stamp_at(
        ActorId::RegisteredAgent("agent-someone-else".into()),
        time() + Duration::seconds(5),
    );
    assert_eq!(
        other
            .retain(&attested, Duration::seconds(MAX_AGE), &as_other)
            .await,
        Err(OwnershipError::ObserverUnauthorized)
    );

    // Bound to the observer, a stamp signed by anyone else is refused: the
    // fact must name the principal the intake authenticated.
    let as_root = stamp_at(root(), time() + Duration::seconds(5));
    assert_eq!(
        store(&db)
            .retain(&attested, Duration::seconds(MAX_AGE), &as_root)
            .await,
        Err(OwnershipError::ActorMismatch)
    );
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn an_unreadable_or_empty_grant_registry_refuses_and_writes_nothing() {
    let db = granted_db().await;
    let store = store(&db);
    let grants = PgObserverGrants::new(db.pool.clone());
    let attested = running();

    // Unreadable is an error at both readers, never an empty list.
    sqlx::raw_sql("ALTER TABLE root_lifecycle_observer_grants RENAME TO hidden_grants")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(grants.current().await, Err(OwnershipError::Unavailable));
    assert_eq!(
        retain(&store, &attested).await,
        Err(OwnershipError::Unavailable)
    );
    sqlx::raw_sql("ALTER TABLE hidden_grants RENAME TO root_lifecycle_observer_grants")
        .execute(&db.pool)
        .await
        .unwrap();

    // Empty grants nobody: the registry ships this way.
    revoke(&db).await;
    assert_eq!(grants.current().await, Ok(vec![]));
    assert_eq!(
        retain(&store, &attested).await,
        Err(OwnershipError::ObserverUnauthorized)
    );
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn the_grant_registry_is_read_afresh_at_every_call() {
    let db = granted_db().await;
    grant(
        &db,
        "agent-second-observer",
        &["fixture-app-conversation", ADAPTER],
    )
    .await;
    let grants = PgObserverGrants::new(db.pool.clone());
    let mut read = grants.current().await.unwrap();
    read.sort_by_key(|g| g.observer.to_string());
    assert_eq!(
        read,
        vec![
            ObserverGrant {
                observer: observer(),
                adapters: vec![ADAPTER.into()],
            },
            ObserverGrant {
                observer: ActorId::RegisteredAgent("agent-second-observer".into()),
                adapters: vec!["fixture-app-conversation".into(), ADAPTER.into()],
            },
        ]
    );
    // Nothing is cached between calls: a revocation is the next answer.
    revoke(&db).await;
    assert_eq!(grants.current().await.unwrap().len(), 1);
}

#[cfg(test)]
#[tokio::test]
async fn observer_grant_adapter_bounds_match_the_reader() {
    let db = TestDb::new().await;
    let too_wide = "é".repeat(129);
    let bad_adapters = ["".to_owned(), too_wide].into_iter().chain(
        ('\0'..=char::MAX)
            .filter(|c| c.is_whitespace())
            .flat_map(|c| [format!("{c}adapter"), format!("adapter{c}")]),
    );
    for bad in bad_adapters {
        assert!(grant_row(OBSERVER.into(), vec![ADAPTER.into(), bad.clone()]).is_err());
        let result = sqlx::query(
            "INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)",
        )
        .bind(OBSERVER)
        .bind([ADAPTER, &bad].as_slice())
        .execute(&db.pool)
        .await;
        assert_eq!(
            result
                .as_ref()
                .err()
                .and_then(sqlx::Error::as_database_error)
                .and_then(sqlx::error::DatabaseError::constraint),
            Some("root_lifecycle_observer_grants_exact_adapters"),
            "the database accepted or misclassified {bad:?}: {result:?}"
        );
    }

    let max_bytes = "é".repeat(128);
    let mut valid = vec!["a".to_owned(), "a\u{00a0}b".to_owned(), max_bytes];
    valid.extend((3..16).map(|index| format!("adapter-{index}")));
    let valid_refs: Vec<_> = valid.iter().map(String::as_str).collect();
    grant(&db, OBSERVER, &valid_refs).await;
    let grants = PgObserverGrants::new(db.pool.clone())
        .current()
        .await
        .unwrap();
    assert_eq!(grants[0].adapters, valid);
}

#[tokio::test]
async fn a_malformed_grant_row_refuses_the_whole_read() {
    const MIGRATION: &str = "20261212182838-observer-grants-have-exact-adapters";
    let migration = tokio::fs::read_to_string(
        boss_testing::repo_root()
            .join("infra/postgres/schema")
            .join(MIGRATION)
            .with_extension("sql"),
    )
    .await
    .unwrap();

    // Each row is refused rather than skipped or reinterpreted: a skipped
    // row could be the one that names an actor as an observer, which is
    // what keeps that actor from ever being observed (isolation).
    for (observer, adapter) in [
        // Not the spelling it parses back to (`system` is automation:platform).
        ("system", ADAPTER),
        (" agent-lifecycle-observer", ADAPTER),
        (OBSERVER, ""),
        (OBSERVER, " fixture-factory-loop"),
    ] {
        // Apply the real migration after the old schema accepted the row.
        let db = TestDb::new_without(&[MIGRATION]).await;
        grant(&db, observer, &[adapter]).await;
        sqlx::raw_sql(&migration).execute(&db.pool).await.unwrap();
        assert_eq!(
            PgObserverGrants::new(db.pool.clone()).current().await,
            Err(OwnershipError::Invalid),
            "{observer:?} {adapter:?}"
        );
        assert_eq!(
            retain(&store(&db), &running()).await,
            Err(OwnershipError::Invalid),
            "{observer:?} {adapter:?}"
        );
        assert_eq!(counts(&db).await, (0, 0, 0));
    }
}

#[tokio::test]
async fn a_registry_past_its_bound_is_refused_whole() {
    let db = granted_db().await;
    for n in 1..MAX_OBSERVER_GRANTS {
        grant(&db, &format!("agent-observer-{n}"), &[ADAPTER]).await;
    }
    // Exactly at the bound reads.
    let grants = PgObserverGrants::new(db.pool.clone());
    assert_eq!(grants.current().await.unwrap().len(), MAX_OBSERVER_GRANTS);
    grant(&db, "agent-one-too-many", &[ADAPTER]).await;
    assert_eq!(grants.current().await, Err(OwnershipError::Invalid));
    assert_eq!(
        retain(&store(&db), &running()).await,
        Err(OwnershipError::Invalid)
    );
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn an_alias_of_a_granted_observer_fails_closed() {
    // The alias rule is the intake route's to decide (backlog a4325899,
    // part 2). Until then a grant names one exact principal, and the
    // observer's login alias, which parses as another actor, is refused.
    let db = granted_db().await;
    let alias = "lifecycle-observer@algedonic.dev";
    let filer = PgAttestationStore::with_filer(db.pool.clone(), alias);
    let attested = running();
    let stamp = stamp_at(alias.parse().unwrap(), time() + Duration::seconds(5));
    assert_eq!(
        filer
            .retain(&attested, Duration::seconds(MAX_AGE), &stamp)
            .await,
        Err(OwnershipError::ObserverUnauthorized)
    );
    assert_eq!(counts(&db).await, (0, 0, 0));
}

/// A second connection's open transaction holding a revocation of the
/// fixture observer's grant, uncommitted.
#[cfg(test)]
async fn pending_revocation(db: &TestDb) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = db.pool.begin().await.unwrap();
    sqlx::query("DELETE FROM root_lifecycle_observer_grants WHERE observer = $1")
        .bind(OBSERVER)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn a_revocation_pending_at_filing_is_waited_for_and_seen() {
    // Backlog a4325899 part 3: grants are read inside the filing's
    // transaction, so a revocation in flight when it reads cannot be missed.
    let db = granted_db().await;
    let revocation = pending_revocation(&db).await;
    let filer = store(&db);
    let attested = running();
    let filing = tokio::spawn(async move { retain(&filer, &attested).await });
    // The filing waits on the revocation's row lock; it has not answered.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !filing.is_finished(),
        "a filing must wait for a pending revocation"
    );
    revocation.commit().await.unwrap();
    assert_eq!(
        filing.await.unwrap(),
        Err(OwnershipError::ObserverUnauthorized)
    );
    assert_eq!(counts(&db).await, (0, 0, 0));

    // Control: a revocation rolled back leaves the grant, and the waiting
    // filing is retained.
    let db = granted_db().await;
    let revocation = pending_revocation(&db).await;
    let filer = store(&db);
    let attested = running();
    let filing = tokio::spawn(async move { retain(&filer, &attested).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !filing.is_finished(),
        "a filing must wait for a pending revocation"
    );
    revocation.rollback().await.unwrap();
    assert_eq!(filing.await.unwrap(), Ok(()));
    assert_eq!(counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn a_grant_lock_timeout_leaves_no_attestation_or_audit_fact() {
    let db = granted_db().await;
    let revocation = pending_revocation(&db).await;
    let filer = store(&db);
    let attested = running();
    let result = tokio::time::timeout(std::time::Duration::from_secs(6), retain(&filer, &attested))
        .await
        .expect("the database must bound the grant lock wait");
    assert_eq!(result, Err(OwnershipError::Unavailable));
    assert_eq!(counts(&db).await, (0, 0, 0));

    revocation.rollback().await.unwrap();
    assert_eq!(retain(&filer, &attested).await, Ok(()));
    assert_eq!(counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn a_revocation_after_the_filing_read_its_grant_waits_for_the_commit() {
    let db = granted_db().await;
    // Hold the filing open after its grant read: a trigger on this private
    // database sleeps inside the attestation INSERT, before COMMIT.
    sqlx::raw_sql(
        "CREATE FUNCTION hold_the_filing() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN PERFORM pg_sleep(3); RETURN NEW; END $$; \
         CREATE TRIGGER hold_the_filing BEFORE INSERT ON root_lifecycle_attestations \
         FOR EACH ROW EXECUTE FUNCTION hold_the_filing();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let filer = store(&db);
    let attested = running();
    let filing = tokio::spawn(async move { retain(&filer, &attested).await });
    // Wait until the filing is inside its held INSERT, read from the server.
    let mut held = false;
    for _ in 0..100 {
        let sleeping: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event = 'PgSleep'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if sleeping > 0 {
            held = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(held, "the filing never reached its held INSERT");

    // The revocation cannot take the row the filing read: it is locked
    // until the filing commits.
    let mut revoker = db.pool.begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL lock_timeout = '300ms'")
        .execute(&mut *revoker)
        .await
        .unwrap();
    let blocked = sqlx::query("DELETE FROM root_lifecycle_observer_grants WHERE observer = $1")
        .bind(OBSERVER)
        .execute(&mut *revoker)
        .await
        .unwrap_err();
    assert_eq!(
        blocked
            .as_database_error()
            .and_then(|e| e.code())
            .as_deref(),
        Some("55P03"),
        "{blocked}"
    );
    revoker.rollback().await.unwrap();

    assert_eq!(filing.await.unwrap(), Ok(()));
    // After the commit the revocation lands, and the retained attestation
    // stops answering at the very next observation.
    revoke(&db).await;
    let lifecycle = AttestedLifecycle::new(store(&db), PgObserverGrants::new(db.pool.clone()));
    assert_eq!(
        lifecycle.observe(&binding()).await,
        Err(OwnershipError::ObserverUnauthorized)
    );
}

#[tokio::test]
async fn a_stale_or_future_observation_is_not_retained() {
    let db = granted_db().await;
    let store = store(&db);
    let attested = running();
    let max_age = Duration::seconds(MAX_AGE);
    for at in [
        time() + Duration::seconds(MAX_AGE + 1),
        time() - Duration::seconds(1),
    ] {
        assert_eq!(
            store
                .retain(&attested, max_age, &stamp_at(observer(), at))
                .await,
            Err(OwnershipError::LifecycleUnproved)
        );
    }
    assert_eq!(counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn concurrent_first_attestations_pin_exactly_one_incarnation() {
    let db = granted_db().await;
    let (a, b) = (store(&db), store(&db));
    for invocation in 20..25u128 {
        let one = attest(
            binding_for(invocation),
            30,
            Lifecycle::Running,
            invocation * 100,
            time(),
        );
        let two = attest(
            binding_for(invocation),
            31,
            Lifecycle::Running,
            invocation * 100 + 1,
            time(),
        );
        let outcomes = tokio::join!(retain(&a, &one), retain(&b, &two));
        let winner = match outcomes {
            (Ok(()), Err(OwnershipError::LifecycleUnproved)) => one,
            (Err(OwnershipError::LifecycleUnproved), Ok(())) => two,
            other => panic!("one pin and one unproved incarnation required: {other:?}"),
        };
        assert_eq!(
            a.pinned_incarnation(&binding_for(invocation)).await,
            Ok(Some(winner.harness_incarnation))
        );
        assert_eq!(a.latest(&binding_for(invocation)).await, Ok(Some(winner)));
    }
    assert_eq!(counts(&db).await, (5, 5, 5));
}

#[tokio::test]
async fn concurrent_replays_of_one_evidence_retain_it_once() {
    let db = granted_db().await;
    let (a, b) = (store(&db), store(&db));
    for invocation in 20..25u128 {
        let attested = attest(
            binding_for(invocation),
            30,
            Lifecycle::Running,
            invocation * 100,
            time(),
        );
        // Every other round replays the evidence under ANOTHER binding, so
        // the binding lock cannot serialize the pair: only the evidence lock
        // names the loser a replay rather than a key violation.
        let mut replay = attested.clone();
        if invocation % 2 == 1 {
            replay.observation.binding = binding_for(invocation + 100);
        }
        match tokio::join!(retain(&a, &attested), retain(&b, &replay)) {
            (Ok(()), Err(OwnershipError::ObservationReplayed))
            | (Err(OwnershipError::ObservationReplayed), Ok(())) => {}
            other => panic!("one retention and one named replay required: {other:?}"),
        }
    }
    assert_eq!(counts(&db).await, (5, 5, 5));
}

#[tokio::test]
async fn a_failed_commit_is_reported_unknown_and_the_filer_can_reconcile() {
    let db = granted_db().await;
    // A constraint trigger deferred to COMMIT: every statement succeeds and
    // the commit itself fails, on this private database only.
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_at_commit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'refused at commit'; END $$; \
         CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON root_lifecycle_attestations \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_at_commit();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let store = store(&db);
    let attested = running();
    assert_eq!(
        retain(&store, &attested).await,
        Err(OwnershipError::CommitUnknown(Uuid::from_u128(40)))
    );
    assert_eq!(store.retained(Uuid::from_u128(40)).await, Ok(None));
    assert_eq!(counts(&db).await, (0, 0, 0));

    sqlx::raw_sql("DROP TRIGGER refuse_at_commit ON root_lifecycle_attestations")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(retain(&store, &attested).await, Ok(()));
    assert_eq!(
        store.retained(Uuid::from_u128(40)).await,
        Ok(Some(attested))
    );
}

#[tokio::test]
async fn the_attested_lifecycle_answers_from_postgres() {
    let db = granted_db().await;
    let attested = running();
    retain(&store(&db), &attested).await.unwrap();

    let lifecycle = AttestedLifecycle::new(store(&db), PgObserverGrants::new(db.pool.clone()));
    assert_eq!(
        lifecycle.observe(&binding()).await,
        Ok(attested.observation)
    );
    // Another invocation of the same actor has nothing retained.
    assert_eq!(
        lifecycle.observe(&binding_for(21)).await,
        Err(OwnershipError::LifecycleUnproved)
    );
    // A grant revoked in the registry after retention stops the very next
    // answer of the SAME lifecycle: nothing cached the grant.
    revoke(&db).await;
    assert_eq!(
        lifecycle.observe(&binding()).await,
        Err(OwnershipError::ObserverUnauthorized)
    );
}

// The grant writer (design 38d4db5b Q2): a row of the registry and its fact,
// one transaction, judged by `judge_grant` first.

fn admin() -> ActorId {
    ActorId::Human("emp-fixture-admin".into())
}

fn adapter_observer() -> ActorId {
    crate::observer_credential::actor_of(ADAPTER)
}

/// (grant rows, grant facts) as PostgreSQL holds them.
async fn grant_counts(db: &TestDb) -> (i64, i64) {
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_observer_grants")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(GRANTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (rows, facts)
}

const APPROVE_TITLE: &str = "Approve the plan: grant-lifecycle-observer on forge";

/// The approve step of a grant's ops-request as the runner's render and
/// the signer's decision leave it (`grant_approval`'s own shape).
pub(crate) fn grant_request(adapter: &str) -> serde_json::Value {
    let observer = crate::observer_credential::actor_of(adapter).to_string();
    serde_json::json!({
        "plan": format!("grant {observer} to observe {adapter}\n"),
        "verb": super::super::grant_approval::GRANT_VERB,
        "host": "forge",
        "args": [adapter, observer],
        "rendered_plan_sha256": "0".repeat(64),
        "decision": "approved",
    })
}

/// A `kind` packet on the TestDb whose completed approve step carries
/// `metadata`, stamped by emp-david with `assurance` over its shape. Shared
/// with the grant door's tests (`super::super::http`).
#[cfg(test)]
pub(crate) async fn approval_packet(
    db: &TestDb,
    kind: &str,
    metadata: serde_json::Value,
    assurance: &str,
) -> Uuid {
    let job = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, \
         priority, opened_on, closed_on) VALUES ($1, $2, 'custom', 'forge', $3, 'emp-david', \
         'closed', 'standard', CURRENT_DATE, CURRENT_DATE)",
    )
    .bind(job)
    .bind(kind)
    .bind(APPROVE_TITLE)
    .execute(&db.pool)
    .await
    .unwrap();
    let stamp = serde_json::json!([{
        "authority_id": "emp-david",
        "role": "platform-admin",
        "stamped_at": "2026-12-10T00:00:00Z",
        "shape_hash": boss_core::job::step_shape_hash(APPROVE_TITLE, &metadata),
        "assurance": assurance,
        "presence_nonce": "nonce-1",
    }]);
    sqlx::query(
        "INSERT INTO steps (id, job_id, kind, title, status, spec_slug, assurance_required, \
         sign_offs_required, sign_offs, metadata) VALUES ($1, $2, 'sign-off', $3, \
         'completed', 'approve', 'presence', '[\"platform-admin\"]'::jsonb, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(job)
    .bind(APPROVE_TITLE)
    .bind(stamp)
    .bind(metadata)
    .execute(&db.pool)
    .await
    .unwrap();
    job
}

/// The owner's passkey approval of granting `adapter`'s observer.
#[cfg(test)]
pub(crate) async fn approved(db: &TestDb, adapter: &str) -> Uuid {
    approval_packet(
        db,
        super::super::grant_approval::APPROVAL_KIND,
        grant_request(adapter),
        "presence",
    )
    .await
}

fn owner() -> Vec<String> {
    vec!["emp-david".to_string()]
}

fn granted() -> GrantOutcome {
    GrantOutcome::Granted {
        approved_by: vec!["emp-david".parse().unwrap()],
    }
}

/// Grant the fixture adapter on the owner's approval, filed by `by`.
async fn write_grant(db: &TestDb, by: ActorId) -> Result<GrantOutcome, OwnershipError> {
    let approval = approved(db, ADAPTER).await;
    PgObserverGrantWriter::new(db.pool.clone())
        .grant(
            ADAPTER,
            approval,
            &owner(),
            &[root()],
            &stamp_at(by, time()),
        )
        .await
}

#[tokio::test]
async fn a_grant_is_one_row_and_one_fact_and_the_registry_reads_it_back() {
    let db = TestDb::new().await;
    assert_eq!(write_grant(&db, admin()).await, Ok(granted()));
    assert_eq!(grant_counts(&db).await, (1, 1));
    assert_eq!(
        PgObserverGrants::new(db.pool.clone()).current().await,
        Ok(vec![ObserverGrant {
            observer: adapter_observer(),
            adapters: vec![ADAPTER.into()],
        }])
    );
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = $1")
            .bind(GRANTED_KIND)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        payload["grant"]["observer"],
        serde_json::json!(adapter_observer().to_string())
    );
    assert_eq!(payload["grant"]["adapters"], serde_json::json!([ADAPTER]));
}

#[tokio::test]
async fn the_same_grant_twice_is_still_one_row_and_one_fact() {
    let db = TestDb::new().await;
    assert_eq!(write_grant(&db, admin()).await, Ok(granted()));
    assert_eq!(
        write_grant(&db, admin()).await,
        Ok(GrantOutcome::AlreadyGranted)
    );
    assert_eq!(grant_counts(&db).await, (1, 1));
}

#[tokio::test]
async fn a_refused_grant_writes_neither_row_nor_fact() {
    let db = TestDb::new().await;
    // The root executor of this adapter, and the adapter's own observer.
    for by in [root(), adapter_observer()] {
        assert_eq!(
            write_grant(&db, by).await,
            Err(OwnershipError::GrantorNotIsolated)
        );
    }
    let approval = approved(&db, ADAPTER).await;
    let empty = PgObserverGrantWriter::new(db.pool.clone())
        .grant(ADAPTER, approval, &owner(), &[], &stamp_at(admin(), time()))
        .await;
    assert_eq!(empty, Err(OwnershipError::Invalid));
    assert_eq!(grant_counts(&db).await, (0, 0));
}

/// The approval read under the grant's own lock: a request that is not
/// the owner's passkey approval of exactly this grant writes nothing, and
/// one that granted grants nothing again, even once its row is gone.
#[tokio::test]
async fn a_grant_stands_only_on_an_unspent_approval_of_exactly_it() {
    let db = TestDb::new().await;
    let writer = PgObserverGrantWriter::new(db.pool.clone());
    let stamp = stamp_at(admin(), time());
    let other = approved(&db, "fixture-app-conversation").await;
    for approval in [Uuid::new_v4(), other] {
        let answer = writer
            .grant(ADAPTER, approval, &owner(), &[root()], &stamp)
            .await;
        assert!(
            matches!(answer, Ok(GrantOutcome::NotApproved(_))),
            "{approval}: {answer:?}"
        );
    }
    // Signed by an employee who is not among the approvers.
    let mine = approved(&db, ADAPTER).await;
    let answer = writer
        .grant(ADAPTER, mine, &["emp-other".to_string()], &[root()], &stamp)
        .await;
    assert!(
        matches!(answer, Ok(GrantOutcome::NotApproved(_))),
        "{answer:?}"
    );
    assert_eq!(grant_counts(&db).await, (0, 0));
    assert_eq!(
        writer
            .grant(ADAPTER, mine, &owner(), &[root()], &stamp)
            .await,
        Ok(granted())
    );
    sqlx::query("DELETE FROM root_lifecycle_observer_grants")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        writer
            .grant(ADAPTER, mine, &owner(), &[root()], &stamp)
            .await,
        Ok(GrantOutcome::Spent {
            on: adapter_observer().to_string()
        })
    );
    assert_eq!(grant_counts(&db).await, (0, 1));
}

/// Approvals spent, as PostgreSQL holds them.
async fn spends(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_observer_grant_approvals")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// A second connection's cancellation of approval packet `id`, uncommitted,
/// holding what the job update transaction holds when it cancels
/// (`update_job_expecting_at`): the job row `FOR UPDATE` and written
/// cancelled, then the step table reserved and every step of the packet
/// `FOR UPDATE`, in that order.
#[cfg(test)]
async fn pending_cancellation(
    pool: &sqlx::PgPool,
    id: Uuid,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT status FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET status = 'cancelled', closed_on = CURRENT_DATE WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE steps IN ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM steps WHERE job_id = $1 ORDER BY id FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// Wait until a session on this private database waits on a lock, read
/// from the server rather than from a sleep.
async fn until_a_lock_waits(pool: &sqlx::PgPool) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no session ever waited on the pending cancellation's locks");
}

/// Review 78c70f85 F1: a cancellation that commits while a grant is in
/// flight withdraws the approval, so the grant that waited on it answers
/// NotApproved and writes no grant, no spend and no fact. The approval
/// packet is open with its approve step completed (an ops-request after
/// its signature, before its run), and the cancellation holds the job row
/// and the step the grant reads. Control: a cancellation rolled back
/// leaves the approval standing, and the waiting grant lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_committed_cancellation_leaves_no_grant_and_no_spend() {
    for commit in [true, false] {
        let db = TestDb::new().await;
        let approval = approved(&db, ADAPTER).await;
        sqlx::query("UPDATE jobs SET status = 'open', closed_on = NULL WHERE id = $1")
            .bind(approval)
            .execute(&db.pool)
            .await
            .unwrap();
        let cancellation = pending_cancellation(&db.pool, approval).await;
        let writer = PgObserverGrantWriter::new(db.pool.clone());
        let grant = tokio::spawn(async move {
            writer
                .grant(
                    ADAPTER,
                    approval,
                    &owner(),
                    &[root()],
                    &stamp_at(admin(), time()),
                )
                .await
        });
        until_a_lock_waits(&db.pool).await;
        assert!(
            !grant.is_finished(),
            "a grant must wait for the cancellation"
        );
        if commit {
            cancellation.commit().await.unwrap();
            let answer = grant.await.unwrap();
            assert!(
                matches!(&answer, Ok(GrantOutcome::NotApproved(why)) if why.contains("cancelled")),
                "{answer:?}"
            );
            assert_eq!(grant_counts(&db).await, (0, 0));
            assert_eq!(spends(&db).await, 0);
        } else {
            cancellation.rollback().await.unwrap();
            assert_eq!(grant.await.unwrap(), Ok(granted()));
            assert_eq!(grant_counts(&db).await, (1, 1));
            assert_eq!(spends(&db).await, 1);
        }
    }
}

#[tokio::test]
async fn an_existing_row_naming_other_adapters_is_never_overwritten() {
    let db = TestDb::new().await;
    let observer = adapter_observer().to_string();
    grant(&db, &observer, &[ADAPTER, "fixture-app-conversation"]).await;
    assert_eq!(
        write_grant(&db, admin()).await,
        Err(OwnershipError::Invalid)
    );
    assert_eq!(grant_counts(&db).await, (1, 0));
    let adapters: Vec<String> = sqlx::query_scalar(
        "SELECT adapters FROM root_lifecycle_observer_grants WHERE observer = $1",
    )
    .bind(&observer)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(adapters, vec![ADAPTER, "fixture-app-conversation"]);
}

#[tokio::test]
async fn a_full_registry_refuses_the_write_rather_than_break_every_reader() {
    // A registry past MAX_OBSERVER_GRANTS is refused whole by every read, so
    // a write that would cross it would stop every attestation instead.
    let db = TestDb::new().await;
    for n in 0..MAX_OBSERVER_GRANTS {
        grant(
            &db,
            &format!("agent-fixture-observer-{n}"),
            &["fixture-other"],
        )
        .await;
    }
    assert_eq!(
        write_grant(&db, admin()).await,
        Err(OwnershipError::Invalid)
    );
    assert_eq!(grant_counts(&db).await, (MAX_OBSERVER_GRANTS as i64, 0));
}

#[tokio::test]
async fn the_adapters_observer_attests_once_the_writer_has_granted_it() {
    // The row the writer records is the row the filing reads: the credential
    // door's actor for this adapter may then retain an attestation.
    let db = TestDb::new().await;
    write_grant(&db, admin()).await.unwrap();
    let mut attested = running();
    attested.observer = adapter_observer();
    let store = PgAttestationStore::with_filer(db.pool.clone(), &adapter_observer().to_string());
    let stamp = stamp_at(
        adapter_observer(),
        attested.observation.observed_at + Duration::seconds(5),
    );
    assert_eq!(
        store
            .retain(&attested, Duration::seconds(MAX_AGE), &stamp)
            .await,
        Ok(())
    );
}
