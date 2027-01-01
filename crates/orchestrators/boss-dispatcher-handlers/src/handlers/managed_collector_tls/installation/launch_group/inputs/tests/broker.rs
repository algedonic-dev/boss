//! The publication and recovery messages answered by the broker that owns the group
//! (backlog 56b30631), on the ended group and the login store of publish.rs.
use super::super::broker::{Held, LoginBroker};
use super::publication::Collection;
use super::publish::Publishing;
use super::recover::{Asked, PUBLISHED, Stopped, WRITES, files};
use super::reservation::{contents, uid};
use super::*;
use crate::launch_controller::managed_cache::files::publication::Receipt;
use crate::launch_controller::managed_cache::ipc::ScopedBroker as _;

type Answer = Result<ipc::Reply, CacheError>;
/// A broker of `collection`'s group, holding `held` of its login store.
fn broker(collection: &Collection, held: Held, clock: fn() -> i64) -> LoginBroker<Asked<'_>> {
    let launch = &collection.running.launch;
    LoginBroker {
        store: launch.store.clone(),
        owner: launch.owner.clone(),
        serving: collection.serving.clone(),
        metadata: launch.metadata.clone(),
        provider: Asked::new(launch.person.provider(), |_, answer| Ok(answer)),
        logins_at: (launch.logins.clone(), uid()),
        held: tokio::sync::Mutex::new(held),
        clock,
    }
}
/// The message `collection`'s own controller sends.
fn message(collection: &Collection, phase: ipc::Phase) -> ipc::Request {
    let mut request = collection.running.launch.request.clone();
    request.phase = phase;
    request
}
impl Publishing {
    fn broker(&self, clock: fn() -> i64) -> LoginBroker<Asked<'_>> {
        let held = Held::Proved {
            group: self.group(),
            logins: self.logins.clone(),
            receipt: None,
        };
        broker(&self.collection, held, clock)
    }
    fn message(&self, phase: ipc::Phase) -> ipc::Request {
        message(&self.collection, phase)
    }
    fn group(&self) -> uuid::Uuid {
        self.collection.running.launch.request.run
    }
    async fn ask(&self, request: ipc::Request) -> Answer {
        let caller = signed(&self.collection.running.launch.caller);
        self.broker(|| 0).apply(caller, request).await
    }
    async fn ask_publish(&self) -> Receipt {
        let phase = ipc::Phase::Publish {
            group: self.group(),
        };
        match self.ask(self.message(phase)).await.ok().unwrap() {
            ipc::Reply::PublishedUnavailable { receipt } => receipt,
            _ => panic!("a publication was answered as something else"),
        }
    }
    fn acknowledging(&self, receipt: &Receipt) -> ipc::Request {
        self.message(ipc::Phase::Acknowledge {
            group: self.group(),
            receipt: receipt.clone(),
        })
    }
    /// Refused as `reason`, with the login store as it was.
    async fn turned_away(&self, request: ipc::Request, reason: CacheError, why: &str) {
        let before = contents(self.store());
        assert_eq!(self.ask(request).await.err(), Some(reason), "{why}");
        assert_eq!(contents(self.store()), before, "{why}");
    }
}

/// Two messages put the renewed login in use, and each sent again is told the
/// same and writes nothing.
#[tokio::test]
async fn a_publish_and_an_acknowledge_message_put_one_login_in_use() {
    let publishing = Publishing::new().await;
    let nonce = publishing.collection.running.launch.request.nonce;
    let receipt = publishing.ask_publish().await;
    let published = contents(publishing.store());
    assert!(publishing.state()["Collected"].is_array(), "not yet in use");
    assert_eq!(publishing.ask_publish().await, receipt);
    assert_eq!(contents(publishing.store()), published);

    let acknowledge = publishing.acknowledging(&receipt);
    for _ in 0..2 {
        let answer = publishing.ask(acknowledge.clone()).await.ok().unwrap();
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            json!({"kind":"Acknowledged","nonce":nonce,"generation":nonce.to_string()})
        );
        assert_eq!(publishing.state()["Ready"]["generation"], nonce.to_string());
        assert_eq!(contents(publishing.store()).len(), published.len() + 2);
    }
}

/// A message is for one group: its run, its lease and its credential.
#[tokio::test]
async fn a_message_that_does_not_name_this_group_is_refused_unwritten() {
    let publishing = Publishing::new().await;
    let other = uuid::Uuid::from_u128(77);
    let publish = |group| publishing.message(ipc::Phase::Publish { group });
    let refused = CacheError::InvalidBinding;
    publishing
        .turned_away(publish(other), refused, "another group")
        .await;
    let mut named = publish(other);
    named.run = other;
    publishing
        .turned_away(named, refused, "a run with no group")
        .await;
    let mut named = publish(publishing.group());
    named.nonce = other;
    publishing
        .turned_away(named, refused, "another lease")
        .await;
    let mut named = publish(publishing.group());
    named.credential = "another-login".into();
    publishing
        .turned_away(named, refused, "another credential")
        .await;

    let receipt = publishing.ask_publish().await;
    let foreign = Publishing::new().await.ask_publish().await;
    publishing
        .turned_away(publishing.acknowledging(&foreign), refused, "its receipt")
        .await;
    publishing
        .ask(publishing.acknowledging(&receipt))
        .await
        .ok()
        .unwrap();
}

/// Order and authority: nothing is acknowledged before it is published, a
/// caller whose token ran out writes nothing, a locked login stays locked,
/// and the run's own phases are not this broker's.
#[tokio::test]
async fn a_message_out_of_turn_is_refused_unwritten() {
    let publishing = Publishing::new().await;
    let elsewhere = Publishing::new().await.ask_publish().await;
    publishing
        .turned_away(
            publishing.acknowledging(&elsewhere),
            CacheError::Conflict,
            "nothing is published",
        )
        .await;
    for phase in [
        publishing.collection.running.launch.request.phase.clone(),
        ipc::Phase::Bind {},
        ipc::Phase::Collect {},
        ipc::Phase::Reconcile {},
    ] {
        publishing
            .turned_away(
                publishing.message(phase),
                CacheError::Unavailable,
                "a phase of the run",
            )
            .await;
    }

    let publish = || {
        publishing.message(ipc::Phase::Publish {
            group: publishing.group(),
        })
    };
    let before = contents(publishing.store());
    let late = publishing
        .broker(|| i64::MAX)
        .apply(
            signed(&publishing.collection.running.launch.caller),
            publish(),
        )
        .await;
    assert_eq!(late.err(), Some(CacheError::InvalidBinding));
    assert_eq!(contents(publishing.store()), before, "a late caller wrote");

    let state = publishing.store().join("state.json");
    let collected = std::fs::read(&state).unwrap();
    let lease = publishing.state()["Collected"][0].clone();
    std::fs::write(
        &state,
        serde_json::to_vec(&json!({"Quarantined":lease})).unwrap(),
    )
    .unwrap();
    publishing
        .turned_away(publish(), CacheError::Quarantined, "a locked login")
        .await;
    std::fs::write(&state, collected).unwrap();
    publishing.ask_publish().await;
}

/// A broker that restarted holds no proof of the renewed login. It publishes
/// nothing, and answers for one that was published before it.
#[tokio::test]
async fn a_restarted_broker_publishes_nothing_and_answers_what_was_published() {
    for published in [false, true] {
        let publishing = Publishing::new().await;
        let receipt = match published {
            true => Some(publishing.ask_publish().await),
            false => None,
        };
        let publish = publishing.message(ipc::Phase::Publish {
            group: publishing.group(),
        });
        let Publishing {
            collection, logins, ..
        } = publishing;
        drop(logins);
        let launch = &collection.running.launch;
        let before = contents(&launch.logins);
        let restarted = broker(&collection, Held::Nothing, || 0);
        match (
            restarted.apply(signed(&launch.caller), publish).await,
            receipt,
        ) {
            (Ok(ipc::Reply::PublishedUnavailable { receipt }), Some(kept)) => {
                assert_eq!(receipt, kept)
            }
            (Err(why), None) => assert_eq!(why, CacheError::Unavailable),
            _ => panic!("published before: {published}"),
        }
        assert_eq!(contents(&launch.logins), before);
    }
}

/// A restarted broker's group, asked in its controller's name.
impl Stopped {
    fn restarted(&self, clock: fn() -> i64) -> LoginBroker<Asked<'_>> {
        broker(&self.collection, Held::Nothing, clock)
    }
    fn group(&self) -> uuid::Uuid {
        self.collection.running.launch.request.run
    }
    async fn ask(&self, broker: &LoginBroker<Asked<'_>>, phase: ipc::Phase) -> Answer {
        let caller = signed(&self.collection.running.launch.caller);
        broker.apply(caller, message(&self.collection, phase)).await
    }
    async fn recover_by(&self, broker: &LoginBroker<Asked<'_>>) -> Answer {
        let group = self.group();
        self.ask(broker, ipc::Phase::Recover { group }).await
    }
}
fn said(answer: Answer) -> Value {
    serde_json::to_value(answer.ok().unwrap()).unwrap()
}

/// Wherever the first broker stopped, a new one is asked to recover twice,
/// and the ordinary messages then put the login in use. The provider is asked
/// once for each of its two reads and no token is spent.
#[tokio::test]
async fn two_recover_messages_and_the_ordinary_ones_finish_a_cut_off_login() {
    let stopped = Stopped::new().await;
    let nonce = stopped.collection.running.launch.request.nonce;
    let group = stopped.group();
    for writes in 0..WRITES.len() {
        stopped.stop(writes);
        let broker = stopped.restarted(|| 0);
        assert_eq!(
            said(stopped.recover_by(&broker).await),
            json!({"kind":"RecoveryConfirmed","nonce":nonce})
        );
        assert_eq!(broker.provider.reads(), 2, "{writes}");
        let published = writes >= PUBLISHED;
        let mut recovered = json!({"kind":"Recovered","nonce":nonce});
        if published {
            recovered["receipt"] = serde_json::to_value(&stopped.receipt).unwrap();
        }
        // The second finishes it, and a third is told the same.
        for _ in 0..2 {
            assert_eq!(said(stopped.recover_by(&broker).await), recovered);
        }
        assert_eq!(broker.provider.reads(), 2, "{writes}: asked again");
        if !published {
            let answer = stopped.ask(&broker, ipc::Phase::Publish { group }).await;
            let Ok(ipc::Reply::PublishedUnavailable { receipt }) = answer else {
                panic!("{writes}: not published");
            };
            assert_eq!(receipt, stopped.receipt, "{writes}");
        }
        let receipt = stopped.receipt.clone();
        let acknowledge = ipc::Phase::Acknowledge { group, receipt };
        assert_eq!(
            said(stopped.ask(&broker, acknowledge).await)["kind"],
            "Acknowledged",
            "{writes}"
        );
        let state = std::fs::read(stopped.part("state.json")).unwrap();
        let state: Value = serde_json::from_slice(&state).unwrap();
        assert_eq!(state["Ready"]["generation"], nonce.to_string(), "{writes}");
    }
    assert_eq!(stopped.provider().refreshes(), 1, "a token was spent");

    // In use, there is nothing to recover and nobody is asked.
    let broker = stopped.restarted(|| 0);
    let answer = stopped.recover_by(&broker).await;
    assert_eq!(answer.err(), Some(CacheError::Conflict));
    assert_eq!(broker.provider.reads(), 0);
}

/// One Recover is no proof. A Publish after it is refused as it is to any
/// broker without one, and closes the half that was done.
#[tokio::test]
async fn one_recover_message_proves_nothing_and_another_message_ends_it() {
    let stopped = Stopped::new().await;
    stopped.stop(0);
    let group = stopped.group();
    let broker = stopped.restarted(|| 0);
    let confirmed = said(stopped.recover_by(&broker).await);
    assert_eq!(confirmed["kind"], "RecoveryConfirmed");
    let before = files(stopped.store());
    let publish = stopped.ask(&broker, ipc::Phase::Publish { group }).await;
    assert_eq!(publish.err(), Some(CacheError::Unavailable));
    assert!(files(stopped.store()) == before, "it was published");
    assert_eq!(said(stopped.recover_by(&broker).await), confirmed);
    assert_eq!(broker.provider.reads(), 4, "it did not start again");
    assert_eq!(said(stopped.recover_by(&broker).await)["kind"], "Recovered");
}

/// The second message is judged on its own: another group's name, or a store
/// that changed since the provider answered, makes no proof, and the half
/// that was done is gone.
#[tokio::test]
async fn a_second_message_that_does_not_hold_makes_no_proof() {
    let stopped = Stopped::new().await;
    let left = stopped.stop(1);
    let broker = stopped.restarted(|| 0);
    let started = async |why: &str| {
        let reads = broker.provider.reads();
        let answer = said(stopped.recover_by(&broker).await);
        assert_eq!(answer["kind"], "RecoveryConfirmed", "{why}");
        assert_eq!(broker.provider.reads(), reads + 2, "{why}");
    };
    started("first").await;
    let group = uuid::Uuid::from_u128(77);
    let other = stopped.ask(&broker, ipc::Phase::Recover { group }).await;
    assert_eq!(other.err(), Some(CacheError::InvalidBinding));

    started("after another group's").await;
    std::fs::remove_file(stopped.part(WRITES[0].0)).unwrap();
    let changed = stopped.recover_by(&broker).await;
    assert_eq!(changed.err(), Some(CacheError::Conflict));

    stopped.restore(&left);
    started("after a changed store").await;
    let finished = said(stopped.recover_by(&broker).await);
    assert_eq!(finished["kind"], "Recovered");

    // Nor does another group's name take away a proof that was made.
    let reads = broker.provider.reads();
    let other = stopped.ask(&broker, ipc::Phase::Recover { group }).await;
    assert_eq!(other.err(), Some(CacheError::InvalidBinding));
    assert_eq!(said(stopped.recover_by(&broker).await), finished);
    assert_eq!(broker.provider.reads(), reads, "the proof was dropped");
}

/// The first caller's token bounds the wait between the two messages. Past
/// it, a caller with a newer one is asked to start again.
#[tokio::test]
async fn a_second_message_after_the_first_token_ran_out_starts_again() {
    static NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let stopped = Stopped::new().await;
    stopped.stop(0);
    let broker = stopped.restarted(|| NOW.load(Ordering::SeqCst));
    let confirmed = said(stopped.recover_by(&broker).await);
    let first = &stopped.collection.running.launch.caller;
    NOW.store(first.expires_at, Ordering::SeqCst);
    let newer = ipc::Caller {
        pod_name: first.pod_name.clone(),
        pod_uid: first.pod_uid,
        service_account_uid: first.service_account_uid,
        expires_at: first.expires_at + 60,
    };
    let group = stopped.group();
    let recover = || message(&stopped.collection, ipc::Phase::Recover { group });
    let late = said(broker.apply(signed(&newer), recover()).await);
    assert_eq!(late, confirmed);
    assert_eq!(broker.provider.reads(), 4);
    let finished = said(broker.apply(signed(&newer), recover()).await);
    assert_eq!(finished["kind"], "Recovered");
}
