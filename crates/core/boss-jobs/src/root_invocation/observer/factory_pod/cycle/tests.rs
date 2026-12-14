use std::sync::Mutex;

use boss_core::job::JobId;
use serde_json::json;

use super::super::launch::bind_factory_pod;
use super::*;
use crate::root_invocation::observer::{ObserverGrant, accept_attestation};

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::seconds(seconds)
}

fn max_age() -> Duration {
    Duration::minutes(10)
}

fn launched() -> ExpectedFactoryPod {
    ExpectedFactoryPod {
        binding: RootBinding {
            actor: "agent-codex".parse().unwrap(),
            work_session: JobId::from_uuid(Uuid::from_u128(1)),
            invocation: Uuid::from_u128(2),
            adapter: "factory-loop".into(),
        },
        pod_uid: Uuid::from_u128(3),
    }
}

/// The pod the launcher would have created for `root`, as the API server
/// answers it once the kubelet reports `state` for the executor.
fn pod(root: &ExpectedFactoryPod, state: Value) -> Value {
    let template = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {},
        "spec": {
            "restartPolicy": "Never",
            "automountServiceAccountToken": false,
            "containers": [{"name": "executor", "image": "seat"}]
        }
    });
    let mut pod = bind_factory_pod(&template, &root.binding).unwrap();
    pod["metadata"]["uid"] = json!(root.pod_uid.to_string());
    pod["status"] = json!({"containerStatuses": [
        {"name": "executor", "restartCount": 0, "state": state},
    ]});
    pod
}

fn running() -> Value {
    json!({"running": {"startedAt": "2026-12-13T03:00:00Z"}})
}

fn exited() -> Value {
    json!({"terminated": {"exitCode": 0, "reason": "Completed"}})
}

/// An API server with one answer, which remembers the names it was asked for.
struct ApiServer {
    answer: Mutex<Result<Option<Value>, String>>,
    asked: Mutex<Vec<String>>,
}

impl ApiServer {
    fn answering(answer: Result<Option<Value>, String>) -> Self {
        Self {
            answer: Mutex::new(answer),
            asked: Mutex::default(),
        }
    }

    fn now_answers(&self, pod: Value) {
        *self.answer.lock().unwrap() = Ok(Some(pod));
    }
}

#[async_trait]
impl FactoryPods for &ApiServer {
    async fn read(&self, name: &str) -> Result<Option<Value>, String> {
        self.asked.lock().unwrap().push(name.to_owned());
        self.answer.lock().unwrap().clone()
    }
}

/// The intake in memory: the real judgement, one pin, and the store's rule
/// that only a later observation is retained. `facts` is what the log keeps.
#[derive(Default)]
struct Intake {
    facts: Mutex<Vec<Attestation>>,
    now: Mutex<DateTime<Utc>>,
    instead: Mutex<Option<Filing>>,
}

impl Intake {
    fn clock(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    fn facts(&self) -> Vec<Attestation> {
        self.facts.lock().unwrap().clone()
    }
}

#[async_trait]
impl AttestationDoor for &Intake {
    async fn file(&self, attested: &Attestation) -> Filing {
        if let Some(instead) = self.instead.lock().unwrap().clone() {
            return instead;
        }
        let observer = crate::observer_credential::actor_of("factory-loop");
        let grants = [ObserverGrant {
            observer: observer.clone(),
            adapters: vec!["factory-loop".into()],
        }];
        let mut facts = self.facts.lock().unwrap();
        let retained = facts
            .iter()
            .find(|fact| fact.observation.evidence == attested.observation.evidence);
        let judged = accept_attestation(
            &grants,
            &observer,
            &attested.observation.binding,
            facts.first().map(|fact| fact.harness_incarnation),
            attested,
            retained,
            *self.now.lock().unwrap(),
            max_age(),
        );
        if let Err(error) = judged {
            return Filing::Refused(error.to_string());
        }
        if facts
            .last()
            .is_some_and(|last| attested.observation.observed_at <= last.observation.observed_at)
        {
            return Filing::Refused(OwnershipError::ObservationRegressed.to_string());
        }
        facts.push(attested.clone());
        Filing::Retained
    }
}

fn observer<'a>(
    api: &'a ApiServer,
    intake: &'a Intake,
) -> FactoryPodObserver<&'a ApiServer, &'a Intake> {
    FactoryPodObserver::new(api, intake, max_age()).unwrap()
}

/// One cycle at `seconds`, the intake judging at the same moment.
async fn cycle_at(
    api: &ApiServer,
    intake: &Intake,
    last: Option<&Attestation>,
    seconds: i64,
) -> CycleOutcome {
    intake.clock(at(seconds));
    observer(api, intake)
        .cycle(
            &launched(),
            last,
            at(seconds),
            Uuid::from_u128(1_000 + seconds as u128),
        )
        .await
}

fn filed(outcome: CycleOutcome) -> Attestation {
    match outcome {
        CycleOutcome::Filed(attested) => attested,
        other => panic!("nothing was filed: {other:?}"),
    }
}

#[tokio::test]
async fn a_cycle_files_what_the_launched_pod_proves_under_its_uid() {
    for (state, lifecycle) in [
        (running(), Lifecycle::Running),
        (exited(), Lifecycle::Stopped),
    ] {
        let api = ApiServer::answering(Ok(Some(pod(&launched(), state))));
        let intake = Intake::default();
        let attested = filed(cycle_at(&api, &intake, None, 5).await);
        assert_eq!(
            attested.observer.to_string(),
            "automation:observer:factory-loop"
        );
        assert_eq!(attested.harness_incarnation, launched().pod_uid);
        assert_eq!(attested.observation.binding, launched().binding);
        assert_eq!(attested.observation.state, lifecycle);
        assert_eq!(attested.observation.observed_at, at(5));
        assert_eq!(attested.observation.evidence, Uuid::from_u128(1_005));
        assert_eq!(intake.facts(), [attested]);
        // It asked for the name the launcher gave, not one a pod chose.
        assert_eq!(
            *api.asked.lock().unwrap(),
            [format!("factory-seat-{}", launched().binding.invocation)]
        );
    }
}

/// The expectation is the launcher's. A pod that is stopped, and says so
/// under another UID or another binding, speaks for no root but its own.
#[tokio::test]
async fn a_stopped_pod_that_is_not_the_one_launched_files_nothing() {
    let another_uid = ExpectedFactoryPod {
        pod_uid: Uuid::from_u128(9),
        ..launched()
    };
    let mut another_session = launched();
    another_session.binding.work_session = JobId::from_uuid(Uuid::from_u128(9));
    let mut another_actor = launched();
    another_actor.binding.actor = "agent-claude-b".parse().unwrap();
    for impostor in [another_uid, another_session, another_actor] {
        let api = ApiServer::answering(Ok(Some(pod(&impostor, exited()))));
        let intake = Intake::default();
        assert_eq!(
            cycle_at(&api, &intake, None, 5).await,
            CycleOutcome::NoEvidence(NoEvidence::AnotherPod),
            "{impostor:?}"
        );
        assert!(intake.facts().is_empty());
    }
}

#[tokio::test]
async fn no_unreadable_absent_or_ambiguous_reading_is_filed_as_a_stop() {
    let unproved = NoEvidence::Unproved(OwnershipError::LifecycleUnproved);
    let unknown_exit = json!({"terminated": {
        "exitCode": 137, "reason": "ContainerStatusUnknown",
        "message": "The container could not be located when the pod was terminated",
    }});
    let mut restarted = pod(&launched(), exited());
    restarted["status"]["containerStatuses"][0]["restartCount"] = json!(1);
    let mut unreported = pod(&launched(), exited());
    unreported["status"] = json!({"phase": "Failed", "reason": "NodeLost"});
    for (answer, why) in [
        (
            Err("timed out".to_owned()),
            NoEvidence::Unreadable("timed out".into()),
        ),
        (Ok(None), NoEvidence::Absent),
        (Ok(Some(json!("not a pod"))), NoEvidence::AnotherPod),
        (Ok(Some(pod(&launched(), unknown_exit))), unproved.clone()),
        (
            Ok(Some(pod(&launched(), json!({"waiting": {}})))),
            unproved.clone(),
        ),
        (Ok(Some(restarted)), unproved.clone()),
        (Ok(Some(unreported)), unproved.clone()),
    ] {
        let api = ApiServer::answering(answer);
        let intake = Intake::default();
        // With a root last seen running, each is still no stop.
        let last = {
            let up = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
            filed(cycle_at(&up, &intake, None, 5).await)
        };
        assert_eq!(
            cycle_at(&api, &intake, Some(&last), 500).await,
            CycleOutcome::NoEvidence(why)
        );
        assert_eq!(intake.facts(), [last]);
    }
}

/// `at` is read before the pod is, so a read that outlasts `max_age` is
/// refused as stale by the intake and never dated as if it were fresh.
#[tokio::test]
async fn a_reading_that_took_too_long_is_refused_and_read_again() {
    let api = ApiServer::answering(Ok(Some(pod(&launched(), exited()))));
    let intake = Intake::default();
    intake.clock(at(5) + max_age() + Duration::seconds(1));
    let outcome = observer(&api, &intake)
        .cycle(&launched(), None, at(5), Uuid::from_u128(4))
        .await;
    assert!(matches!(outcome, CycleOutcome::Refused(_)), "{outcome:?}");
    assert!(intake.facts().is_empty());
    filed(cycle_at(&api, &intake, None, 700).await);
}

/// A day of ten-second reads, then a stop, then an hour of reads of the
/// stopped pod. Filed on each read it would be 9,000 facts.
#[tokio::test]
async fn a_root_costs_a_fact_for_each_change_and_one_for_each_heartbeat() {
    const DAY: i64 = 86_400;
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    let mut last: Option<Attestation> = None;
    let mut stop_filed_at = None;
    for seconds in (0..DAY + 3_600).step_by(10) {
        if seconds == DAY + 10 {
            api.now_answers(pod(&launched(), exited()));
        }
        match cycle_at(&api, &intake, last.as_ref(), seconds).await {
            CycleOutcome::Filed(attested) => {
                if attested.observation.state == Lifecycle::Stopped {
                    stop_filed_at.get_or_insert(seconds);
                }
                last = Some(attested);
            }
            CycleOutcome::NotDue => {}
            other => panic!("at {seconds}: {other:?}"),
        }
        // What the kernel would read now is always still usable.
        let newest = last.as_ref().unwrap().observation.observed_at;
        assert!(at(seconds) - newest < max_age(), "stale at {seconds}");
    }
    // A change does not wait for a heartbeat.
    assert_eq!(stop_filed_at, Some(DAY + 10));
    let facts = intake.facts();
    let of = |state| {
        facts
            .iter()
            .filter(|fact| fact.observation.state == state)
            .count()
    };
    // 0, 300 .. 86,400; then 86,410, 86,710 .. 89,710.
    assert_eq!((of(Lifecycle::Running), of(Lifecycle::Stopped)), (289, 12));
}

/// Only a filing the intake answered for is remembered, so one that was
/// refused or went unanswered is made again by the next cycle, not after a
/// heartbeat.
#[tokio::test]
async fn a_filing_that_was_not_acknowledged_is_still_owed() {
    for (instead, outcome) in [
        (
            Filing::Refused("no grant".into()),
            CycleOutcome::Refused("no grant".into()),
        ),
        (
            Filing::Unknown("no answer".into()),
            CycleOutcome::Unknown("no answer".into()),
        ),
    ] {
        let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
        let intake = Intake::default();
        *intake.instead.lock().unwrap() = Some(instead);
        assert_eq!(cycle_at(&api, &intake, None, 0).await, outcome);
        *intake.instead.lock().unwrap() = None;
        let last = filed(cycle_at(&api, &intake, None, 10).await);
        assert_eq!(last.observation.evidence, Uuid::from_u128(1_010));
        assert_eq!(
            cycle_at(&api, &intake, Some(&last), 20).await,
            CycleOutcome::NotDue
        );
    }
}

/// The store keeps a root's newest attestation, so a reading that takes a
/// stop back would replace the stop. A pod that never restarts cannot run
/// again, so that reading is wrong whichever way it came about.
#[tokio::test]
async fn a_root_seen_stopped_is_never_filed_as_running_again() {
    let api = ApiServer::answering(Ok(Some(pod(&launched(), exited()))));
    let intake = Intake::default();
    let stop = filed(cycle_at(&api, &intake, None, 5).await);
    api.now_answers(pod(&launched(), running()));
    for seconds in [10, 900] {
        assert_eq!(
            cycle_at(&api, &intake, Some(&stop), seconds).await,
            CycleOutcome::NoEvidence(NoEvidence::RanAfterStop)
        );
    }
    assert_eq!(intake.facts(), [stop]);
}

/// Neither another root's filing nor one dated ahead of this clock may
/// silence a root.
#[tokio::test]
async fn only_this_roots_own_recent_filing_makes_the_next_one_not_due() {
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let last = filed(cycle_at(&api, &Intake::default(), None, 5).await);
    assert_eq!(
        cycle_at(&api, &Intake::default(), Some(&last), 10).await,
        CycleOutcome::NotDue
    );
    let mut another_root = last.clone();
    another_root.observation.binding.invocation = Uuid::from_u128(9);
    let another_pod = Attestation {
        harness_incarnation: Uuid::from_u128(9),
        ..last.clone()
    };
    let mut ahead = last.clone();
    ahead.observation.observed_at = at(60);
    for last in [another_root, another_pod, ahead] {
        filed(cycle_at(&api, &Intake::default(), Some(&last), 10).await);
    }
}

#[test]
fn a_contract_under_which_nothing_is_usable_makes_no_observer() {
    let api = ApiServer::answering(Ok(None));
    let intake = Intake::default();
    for max_age in [Duration::zero(), Duration::seconds(-1)] {
        assert!(matches!(
            FactoryPodObserver::new(&api, &intake, max_age),
            Err(OwnershipError::Invalid)
        ));
    }
}
