//! The cycle through the stores it will meet (review 80e647cb A1): the
//! launch read from `PgLaunchRecords`, the filing kept by
//! `PgAttestationStore`. Every case runs against a private TestDb, never
//! production.

use boss_core::publisher::EventStamp;
use boss_testing::TestDb;
use sqlx::types::Json;

use super::*;
use crate::observer_credential::{AuthenticatedObserver, actor_of, principal_of};
use crate::root_invocation::observer::factory_pod::launch::FACTORY_LOOP_ADAPTER;
use crate::root_invocation::observer::factory_pod::launch_record::postgres::PgLaunchRecords;
use crate::root_invocation::observer::postgres::{ATTESTED_KIND, PgAttestationStore};

/// `launch_record()` under its own invocation and pod.
fn launch_of(invocation: u128) -> LaunchRecord {
    let mut record = launch_record();
    record.binding.invocation = Uuid::from_u128(invocation);
    record.pod_name = factory_pod_name(&record.binding);
    record.pod_uid = Uuid::from_u128(invocation + 1_000);
    record
}

async fn recorded(db: &TestDb, record: &LaunchRecord) {
    let stamp = EventStamp::new("jobs", record.launcher.clone());
    PgLaunchRecords::new(db.pool.clone())
        .record(record, &stamp)
        .await
        .unwrap();
}

/// A record the store would never write, put there past it. The schema ties
/// only the keys, the launcher and the pod name to their columns.
#[cfg(test)]
async fn insert_raw(db: &TestDb, invocation: u128, record: &Value) {
    sqlx::query(
        "INSERT INTO root_factory_pod_launches (invocation, pod_uid, launcher, record) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::from_u128(invocation))
    .bind(Uuid::from_u128(invocation + 1_000))
    .bind(record["launcher"].as_str())
    .bind(Json(record))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// One cycle for `invocation`, its launch read through PostgreSQL, against
/// an API server that shows `record`'s pod stopped: what it came to, the
/// names it asked the API server for, and what was filed.
async fn cycle_for(
    db: &TestDb,
    invocation: u128,
    record: &LaunchRecord,
) -> (CycleOutcome, Vec<String>, Vec<Attestation>) {
    let api = ApiServer::answering(Ok(Some(pod(&record.expected(), exited()))));
    let intake = Intake::default();
    intake.clock(at(5));
    let outcome = observer(&api, &intake)
        .observe_launch(
            &PgLaunchRecords::new(db.pool.clone()),
            Uuid::from_u128(invocation),
            &LastFiling::Unmade,
            at(5),
            Uuid::from_u128(1_005),
        )
        .await;
    let asked = api.asked.lock().unwrap().clone();
    (outcome, asked, intake.facts())
}

#[tokio::test]
async fn the_launch_postgres_holds_is_the_one_whose_pod_is_judged() {
    let db = TestDb::new().await;
    let (mine, other) = (launch_of(20), launch_of(21));
    recorded(&db, &other).await;
    recorded(&db, &mine).await;
    let (outcome, asked, facts) = cycle_for(&db, 20, &mine).await;
    let attested = filed(outcome);
    assert_eq!(asked, [mine.pod_name.as_str()]);
    assert_eq!(attested.observation.binding, mine.binding);
    assert_eq!(attested.harness_incarnation, mine.pod_uid);
    assert_eq!(attested.observation.state, Lifecycle::Stopped);
    assert_eq!(facts, [attested]);
}

/// No stored launch, one that cannot be read as a launch, one the rule
/// refuses, and a store that does not answer: four names, and not one pod
/// read or filing between them.
#[tokio::test]
async fn a_launch_postgres_cannot_vouch_for_is_named_and_reads_no_pod() {
    let db = TestDb::new().await;
    recorded(&db, &launch_of(20)).await;
    let unread = |why| CycleOutcome::NoEvidence(NoEvidence::LaunchUnreadable(why));

    let mut unknown_field = serde_json::to_value(launch_of(22)).unwrap();
    unknown_field["extra"] = json!(1);
    insert_raw(&db, 22, &unknown_field).await;
    let mut no_adapter = serde_json::to_value(launch_of(23)).unwrap();
    no_adapter["binding"]
        .as_object_mut()
        .unwrap()
        .remove("adapter");
    insert_raw(&db, 23, &no_adapter).await;
    let mut other_adapter = serde_json::to_value(launch_of(24)).unwrap();
    other_adapter["binding"]["adapter"] = json!("app-conversation");
    insert_raw(&db, 24, &other_adapter).await;

    for (invocation, why) in [
        (
            21,
            CycleOutcome::NoEvidence(NoEvidence::LaunchMissing(Uuid::from_u128(21))),
        ),
        (22, unread(LaunchRefusal::Malformed)),
        (23, unread(LaunchRefusal::Malformed)),
        (24, unread(LaunchRefusal::UnsupportedAdapter)),
    ] {
        assert_eq!(
            cycle_for(&db, invocation, &launch_of(invocation)).await,
            (why, vec![], vec![]),
            "{invocation}"
        );
    }

    // Control: the same read of the same table finds the launch that is one.
    filed(cycle_for(&db, 20, &launch_of(20)).await.0);
    db.pool.close().await;
    assert_eq!(
        cycle_for(&db, 20, &launch_of(20)).await,
        (unread(LaunchRefusal::Unavailable), vec![], vec![])
    );
}

/// A filing that meets a malformed row under its own pod is told so, not
/// that the store is down: a launcher would file that again for ever.
#[tokio::test]
async fn a_launch_filed_over_a_malformed_row_is_not_answered_as_an_outage() {
    let db = TestDb::new().await;
    let mut unknown_field = serde_json::to_value(launch_of(22)).unwrap();
    unknown_field["extra"] = json!(1);
    insert_raw(&db, 22, &unknown_field).await;
    let record = launch_of(22);
    let stamp = EventStamp::new("jobs", record.launcher.clone());
    assert_eq!(
        PgLaunchRecords::new(db.pool.clone())
            .record(&record, &stamp)
            .await,
        Err(LaunchRefusal::Malformed)
    );
}

/// What becomes of a filing between the observer and the store.
#[derive(Clone, Copy, PartialEq)]
enum Line {
    Open,
    /// The store judges and may keep it; no answer arrives.
    AnswersLost,
    /// It never reaches the store, and the observer cannot tell.
    RequestsLost,
}

/// The real store at the end of a [`Line`], judging each filing at the time
/// it is made, as the intake does, and answering a replay of the very
/// attestation it retained as the intake does.
struct StoreDoor {
    store: PgAttestationStore,
    now: Mutex<DateTime<Utc>>,
    line: Mutex<Line>,
}

impl StoreDoor {
    fn new(db: &TestDb, line: Line) -> Self {
        Self {
            store: PgAttestationStore::for_authenticated_observer(
                db.pool.clone(),
                &AuthenticatedObserver {
                    principal: principal_of(FACTORY_LOOP_ADAPTER),
                    actor: actor_of(FACTORY_LOOP_ADAPTER),
                    adapter: FACTORY_LOOP_ADAPTER.into(),
                    slot: "current",
                },
            ),
            now: Mutex::default(),
            line: Mutex::new(line),
        }
    }

    fn clock(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    fn line(&self, line: Line) {
        *self.line.lock().unwrap() = line;
    }
}

#[async_trait]
impl AttestationDoor for &StoreDoor {
    async fn file(&self, attested: &Attestation) -> Filing {
        let line = *self.line.lock().unwrap();
        if line == Line::RequestsLost {
            return Filing::Unknown("no answer".into());
        }
        let now = *self.now.lock().unwrap();
        let stamp = EventStamp::new("jobs", attested.observer.clone()).with_timestamp(now);
        let evidence = attested.observation.evidence;
        let answer = match self.store.retain(attested, max_age(), &stamp).await {
            Ok(()) => Filing::Retained,
            Err(OwnershipError::ObservationReplayed)
                if self.store.retained(evidence).await == Ok(Some(attested.clone())) =>
            {
                Filing::Retained
            }
            Err(stopped @ OwnershipError::StopAttested) => {
                Filing::AlreadyStopped(stopped.to_string())
            }
            Err(error) => Filing::Refused(error.to_string()),
        };
        if line == Line::AnswersLost {
            return Filing::Unknown("no answer".into());
        }
        answer
    }
}

/// `#[cfg(test)]` states for the write-fact pin what the parent's
/// `mod tests;` already makes true.
#[cfg(test)]
async fn granted(db: &TestDb) {
    sqlx::query("INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)")
        .bind(actor_of(FACTORY_LOOP_ADAPTER).to_string())
        .bind(vec![FACTORY_LOOP_ADAPTER.to_string()])
        .execute(&db.pool)
        .await
        .unwrap();
}

/// (rows, facts) as PostgreSQL holds them, read independently of anything
/// the store answered.
async fn counts(db: &TestDb) -> (i64, i64) {
    let rows = sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestations")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(ATTESTED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (rows, facts)
}

/// One cycle at `seconds` for `record`'s running pod, filed at the end of
/// `door`'s line ten seconds after the pod was read.
async fn cycle_filing(
    db: &TestDb,
    record: &LaunchRecord,
    door: &StoreDoor,
    last: &LastFiling,
    seconds: i64,
) -> CycleOutcome {
    let api = ApiServer::answering(Ok(Some(pod(&record.expected(), running()))));
    door.clock(at(seconds + 10));
    FactoryPodObserver::new(&api, door, max_age())
        .unwrap()
        .observe_launch(
            &PgLaunchRecords::new(db.pool.clone()),
            record.binding.invocation,
            last,
            at(seconds),
            Uuid::from_u128(1_000 + seconds as u128),
        )
        .await
}

#[tokio::test]
async fn answers_lost_by_the_real_store_leave_one_fact_for_each_heartbeat() {
    let db = TestDb::new().await;
    granted(&db).await;
    let record = launch_of(20);
    recorded(&db, &record).await;
    let door = StoreDoor::new(&db, Line::AnswersLost);
    let mut last = LastFiling::Unmade;
    for seconds in (0..=330).step_by(30) {
        if seconds == 330 {
            assert_eq!(counts(&db).await, (1, 2));
            door.line(Line::Open);
        }
        let outcome = cycle_filing(&db, &record, &door, &last, seconds).await;
        assert_eq!(
            matches!(outcome, CycleOutcome::Unknown { .. }),
            seconds < 330,
            "at {seconds}: {outcome:?}"
        );
        last = last.after(&outcome);
    }
    // The answer that arrived was for the filing made at 300, not a new one.
    let LastFiling::Retained(settled) = last else {
        panic!("not settled: {last:?}")
    };
    assert_eq!(settled.observation.evidence, Uuid::from_u128(1_300));
    assert_eq!(counts(&db).await, (1, 2));
}

/// A filing that never arrived is first judged when a repeat of it does, so
/// the oldest repeat a cycle makes, one second short of the heartbeat, is
/// the oldest reading the store is asked to keep (review c5b3b0b2 F3).
#[tokio::test]
async fn the_oldest_repeat_is_still_fresh_to_the_real_store() {
    let db = TestDb::new().await;
    granted(&db).await;
    let record = launch_of(20);
    recorded(&db, &record).await;
    let door = StoreDoor::new(&db, Line::RequestsLost);
    let lost = cycle_filing(&db, &record, &door, &LastFiling::Unmade, 0).await;
    assert!(matches!(lost, CycleOutcome::Unknown { .. }), "{lost:?}");
    assert_eq!(counts(&db).await, (0, 0));

    door.line(Line::Open);
    let oldest = heartbeat(max_age()).num_seconds() - 1;
    let last = LastFiling::Unmade.after(&lost);
    let kept = filed(cycle_filing(&db, &record, &door, &last, oldest).await);
    assert_eq!(kept.observation.evidence, Uuid::from_u128(1_000));
    assert_eq!(kept.observation.observed_at, at(0));
    assert_eq!(counts(&db).await, (1, 1));

    // Control: the store judged that reading by when it arrived. The same
    // one a second past `max_age` is refused.
    let mut stale = kept;
    stale.observation.evidence = Uuid::from_u128(9);
    door.clock(at(max_age().num_seconds() + 1));
    assert_eq!(
        (&door).file(&stale).await,
        Filing::Refused(OwnershipError::LifecycleUnproved.to_string())
    );
    assert_eq!(counts(&db).await, (1, 1));
}

/// A restarted observer remembers no stop (design 3c174524 D4). One that
/// reads the pod as running after the stop was kept is refused by the store.
#[tokio::test]
async fn a_restarted_observer_cannot_file_running_over_a_kept_stop() {
    let db = TestDb::new().await;
    granted(&db).await;
    let record = launch_of(20);
    recorded(&db, &record).await;
    let door = StoreDoor::new(&db, Line::Open);
    door.clock(at(0));
    let stopped = Attestation {
        observer: actor_of(FACTORY_LOOP_ADAPTER),
        harness_incarnation: record.pod_uid,
        observation: LifecycleObservation {
            binding: record.binding.clone(),
            state: Lifecycle::Stopped,
            observed_at: at(0),
            evidence: Uuid::from_u128(1),
        },
    };
    assert_eq!((&door).file(&stopped).await, Filing::Retained);
    let outcome = cycle_filing(&db, &record, &door, &LastFiling::Unmade, 30).await;
    assert!(
        matches!(outcome, CycleOutcome::AlreadyStopped { .. }),
        "{outcome:?}"
    );
    assert_eq!(counts(&db).await, (1, 1));
}

/// The whole program over the real routes, the real credential door and
/// PostgreSQL, the pod alone a double: a launch is found in the list, read,
/// and its stop kept, after which the next program has nothing to watch.
#[tokio::test]
async fn the_program_files_a_listed_launchs_stop_and_then_has_none_to_watch() {
    use super::super::program::{FactoryObserver, Report};
    use crate::root_invocation::observer::factory_pod::filing::HttpAttestationDoor;
    use crate::root_invocation::observer::factory_pod::launch_record::http::HttpLaunchRecords;
    use crate::root_invocation::observer::factory_pod::launch_record::route;
    use crate::root_invocation::observer::intake;
    use std::cell::{Cell, RefCell};
    use std::time::Duration as StdDuration;

    const CREDENTIAL: &str = "fixture-observer-credential-0123456789abcdef0123456789abcdef";
    let patient = StdDuration::from_secs(60);

    let db = TestDb::new().await;
    granted(&db).await;
    let record = launch_of(20);
    recorded(&db, &record).await;
    let slots = boss_testing::scratch_dir("observer-program");
    boss_testing::write_file(
        &slots.join(format!("{FACTORY_LOOP_ADAPTER}.current")),
        CREDENTIAL,
    );
    let pool = db.pool.clone();
    let routes = route::router(route::LaunchRecordsApiState { pool: pool.clone() })
        .merge(intake::router(intake::AttestationIntakeState { pool }));
    let app = crate::observer_credential::mount(routes, slots);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let api = ApiServer::answering(Ok(Some(pod(&record.expected(), exited()))));
    let program = FactoryObserver::new(
        HttpLaunchRecords::new(&base, CREDENTIAL, patient).unwrap(),
        &api,
        HttpAttestationDoor::new(&base, CREDENTIAL, patient).unwrap(),
    )
    .unwrap();
    // Each run ends at the first report `enough` accepts.
    let run = async |enough: fn(&Report<'_>) -> bool| {
        let (told, done) = (RefCell::new(Vec::new()), Cell::new(false));
        let until = async {
            while !done.get() {
                tokio::time::sleep(StdDuration::from_millis(10)).await;
            }
        };
        let report = |report: Report<'_>| {
            told.borrow_mut().push(format!("{report:?}"));
            done.set(done.get() || enough(&report));
        };
        tokio::time::timeout(patient, program.run(Utc::now, report, until))
            .await
            .expect("the program told nothing it was waited for")
            .unwrap();
        told.into_inner()
    };
    let told = run(|report| matches!(report, Report::Round(..))).await;
    assert!(
        told.iter()
            .any(|said| said.starts_with("Round") && said.contains("Filed")),
        "{told:?}"
    );
    assert_eq!(*api.asked.lock().unwrap(), [record.pod_name.as_str()]);
    assert_eq!(counts(&db).await, (1, 1));

    let told = run(|report| matches!(report, Report::Listed(_))).await;
    assert_eq!(told, ["Listed(0)"]);
    assert_eq!(counts(&db).await, (1, 1));
}
