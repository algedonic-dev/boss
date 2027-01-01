//! Acknowledging what an ended group published (68e53553 S4), on the group
//! and the store of publish.rs. What the store itself refuses is tested
//! beside it (managed_cache/files/tests/acknowledgement.rs).
use super::super::acknowledge::NotAcknowledged;
use super::super::publication::PublicationContext;
use super::publish::{Logins, Publishing, private};
use super::reservation::{contents, uid};
use super::*;
use crate::launch_controller::managed_cache::files::{
    AwaitingVerification, PrivateVerifier,
    publication::{Receipt, Standing, Withheld},
    selection::acknowledge::{Acknowledged, Unacknowledged},
};
use std::sync::Mutex;

type Answer = Result<Acknowledged, NotAcknowledged>;
impl Publishing {
    async fn acknowledge(&self, receipt: &Receipt) -> Answer {
        self.acknowledge_in(self.logins.clone(), receipt).await
    }
    async fn acknowledge_in<V: PrivateVerifier + 'static>(
        &self,
        logins: Logins<V>,
        receipt: &Receipt,
    ) -> Answer {
        let context = self.collection.context().await.unwrap();
        let metadata = self.collection.running.launch.metadata.clone();
        self.acknowledge_on(context, logins, receipt, metadata, || 0)
            .await
    }
    async fn acknowledge_on<V: PrivateVerifier + 'static>(
        &self,
        context: PublicationContext,
        logins: Logins<V>,
        receipt: &Receipt,
        metadata: Arc<Metadata>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Answer {
        let caller = signed(&self.collection.running.launch.caller);
        context
            .acknowledge_verified(logins, receipt.clone(), caller, metadata, clock)
            .await
    }
}
fn login(why: Withheld) -> Answer {
    Err(NotAcknowledged::Login(Unacknowledged::Login(why)))
}

/// The renewed login is Ready, the record names the very
/// admission it was asked on, the next run leases it, and the receipt answers
/// everybody who asks after that.
#[tokio::test]
async fn an_ended_groups_published_login_is_acknowledged_once_and_leased_to_the_next_run() {
    let mut publishing = Publishing::new().await;
    let published = publishing.publish().await.unwrap();
    let root = publishing.collection.running.launch.root.clone();
    let before = (contents(publishing.store()), contents(&root));
    let receipt = publishing.acknowledge(&published).await.unwrap();

    let nonce = publishing.collection.running.launch.request.nonce;
    let after = contents(publishing.store());
    assert_eq!(after.len(), before.0.len() + 2);
    assert_eq!(
        publishing.state()["Ready"]["generation"],
        nonce.to_string(),
        "acknowledged and not ready"
    );
    // Two contexts were asked, and the intent names one of their admissions
    // by the digest it has on disk.
    let intent = std::fs::read(publishing.part("acknowledgement-{}.json")).unwrap();
    let intent: Value = serde_json::from_slice(&intent).unwrap();
    let kept = contents(&root);
    let admission = intent["asked"]["admission"].as_str().unwrap();
    assert!(!before.1.contains_key(admission));
    assert_eq!(kept[admission], intent["asked"]["sha256"]);
    assert_eq!(kept.len(), before.1.len() + 2);

    assert_eq!(
        publishing.acknowledge(&published).await.as_ref(),
        Ok(&receipt)
    );
    assert_eq!(contents(publishing.store()), after);

    // The next run, in the store that acknowledged it. Taking a lease takes
    // the store, so another stands in its place here.
    let (request, mut prepared, binding) = {
        let context = publishing.collection.context().await.unwrap();
        let mut request = publishing.collection.running.launch.request.clone();
        let ipc::Phase::Acquire { generation, .. } = &mut request.phase else {
            unreachable!()
        };
        *generation = nonce.to_string();
        (request.run, request.nonce) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let record = context.ended.record;
        (request, record.prepared, record.bindings)
    };
    prepared.run = request.run.to_string();
    let store = Arc::into_inner(std::mem::replace(
        &mut publishing.logins,
        Publishing::new().await.logins,
    ))
    .unwrap()
    .into_inner()
    .unwrap();
    let held = issuer::acquire_verified(&request, &prepared, &binding, store).unwrap();
    drop(held);
    assert_eq!(
        publishing.state()["Leased"]["installed"]["generation"],
        nonce.to_string()
    );

    // To a broker that restarted, while that later lease stands.
    let leased = contents(publishing.store());
    let store = FileStore::open(publishing.store(), uid(), AwaitingVerification).unwrap();
    let store = Arc::new(Mutex::new(store));
    assert_eq!(
        publishing.acknowledge_in(store, &published).await,
        Ok(receipt)
    );
    assert_eq!(contents(publishing.store()), leased);
}

/// The lease found under the group's nonce is judged like a publisher's: of
/// another run, container or generation it is not this group's, and a login
/// this group did not collect is not one it can put in use.
#[tokio::test]
async fn a_lease_or_a_store_that_is_not_the_groups_is_not_acknowledged() {
    let publishing = Publishing::new().await;
    let published = publishing.publish().await.unwrap();
    let path = publishing.part("collected-{}.json");
    let whole = std::fs::read(&path).unwrap();
    let witness: Value = serde_json::from_slice(&whole).unwrap();
    let other = json!(uuid::Uuid::from_u128(77));
    let refused = async |answer: Answer, why: &str| {
        let before = contents(publishing.store());
        assert_eq!(publishing.acknowledge(&published).await, answer, "{why}");
        assert_eq!(contents(publishing.store()), before, "{why}");
    };
    for (pointer, answer) in [
        ("/lease/run", login(Withheld::OtherLease)),
        ("/lease/installed/generation", login(Withheld::OtherLease)),
        ("/lease/binding/container_id", login(Withheld::OtherLease)),
        ("/lease/nonce", login(Withheld::Disagrees("collection"))),
        // No group's intent names the renewal owner. What was published does.
        (
            "/lease/installed/renewal_owner",
            Err(NotAcknowledged::Login(Unacknowledged::Unpublished(
                Box::new(Standing::Broken("intent")),
            ))),
        ),
    ] {
        let mut altered = witness.clone();
        *altered.pointer_mut(pointer).unwrap() = other.clone();
        private(&path, Some(&serde_json::to_vec(&altered).unwrap()));
        refused(answer, pointer).await;
    }
    std::fs::remove_file(&path).unwrap();
    refused(login(Withheld::NotCollected), "no collection").await;
    private(&path, Some(&whole));

    // Another run's whole receipt, of a store like this one.
    let elsewhere = Publishing::new().await;
    let foreign = elsewhere.publish().await.unwrap();
    let before = contents(publishing.store());
    assert_ne!(foreign, published);
    assert_eq!(
        publishing.acknowledge(&foreign).await,
        Err(NotAcknowledged::Login(Unacknowledged::OtherReceipt))
    );
    // A whole copy of this store, somewhere else.
    let copy = boss_testing::scratch_dir("acknowledge-verified-copy");
    private(&copy, None);
    for name in before.keys() {
        let bytes = std::fs::read(publishing.store().join(name)).unwrap();
        private(&copy.join(name), Some(&bytes));
    }
    let store = FileStore::open(&copy, uid(), AwaitingVerification).unwrap();
    assert_eq!(
        publishing
            .acknowledge_in(Arc::new(Mutex::new(store)), &published)
            .await,
        login(Withheld::Disagrees("store"))
    );
    assert_eq!(contents(&copy), before);
    assert_eq!(contents(publishing.store()), before);
    publishing.acknowledge(&published).await.unwrap();
}

/// A context that no longer holds reaches the store not at all, before the
/// acknowledgement and after it, and costs nothing.
#[tokio::test]
async fn a_context_that_does_not_hold_again_acknowledges_nothing() {
    let publishing = Publishing::new().await;
    let published = publishing.publish().await.unwrap();
    let launch = &publishing.collection.running.launch;
    let mut closed = (*launch.metadata).clone();
    closed.run["status"] = json!("closed");
    let closed = Arc::new(closed);
    let expires_at = launch.caller.expires_at;
    for acknowledged in [false, true] {
        let before = contents(publishing.store());
        let ask = async |metadata, clock: Box<dyn Fn() -> i64 + Send>| {
            let context = publishing.collection.context().await.unwrap();
            publishing
                .acknowledge_on(
                    context,
                    publishing.logins.clone(),
                    &published,
                    metadata,
                    clock,
                )
                .await
        };
        assert!(matches!(
            ask(closed.clone(), Box::new(|| 0)).await,
            Err(NotAcknowledged::Context(Unretained::Kept(_)))
        ));
        // Every sample the asking takes is in time. The one before the store
        // is not, and then the one the store takes once its verifier has
        // answered, which it does not take for a receipt already kept.
        for in_time in [3, 4] {
            let samples = std::sync::atomic::AtomicUsize::new(0);
            let clock = move || match samples.fetch_add(1, Ordering::SeqCst) {
                sample if sample < in_time => 0,
                _ => expires_at,
            };
            let answer = ask(launch.metadata.clone(), Box::new(clock)).await;
            let why = format!("acknowledged: {acknowledged}, {in_time} in time");
            match acknowledged && in_time == 4 {
                true => assert!(answer.is_ok(), "{why}"),
                false => assert_eq!(answer, Err(NotAcknowledged::Expired), "{why}"),
            }
            assert_eq!(contents(publishing.store()), before, "{why}");
        }
        publishing.acknowledge(&published).await.unwrap();
    }
}

/// A caller that stops waiting leaves all of it or none, never a part.
#[tokio::test]
async fn an_acknowledgement_dropped_at_any_point_is_whole_or_was_never_begun() {
    let publishing = Publishing::new().await;
    let published = publishing.publish().await.unwrap();
    let mut polls = 0;
    loop {
        let mut acknowledge = Box::pin(publishing.acknowledge(&published));
        let mut left = polls;
        let ended = std::future::poll_fn(|context| {
            if left == 0 {
                return std::task::Poll::Ready(false);
            }
            left -= 1;
            let answer = acknowledge.as_mut().poll(context);
            answer.map(|answer| answer.map(|_| true).unwrap())
        })
        .await;
        drop(acknowledge);
        // Whatever it had handed over is finished before the lock is free.
        let store = publishing.logins.lock().unwrap();
        let stands = store.acknowledgement_of(&publishing.lease).unwrap();
        assert!(
            matches!(stands, Standing::Nothing | Standing::Whole(_)),
            "{polls}: {stands:?}"
        );
        if ended {
            break;
        }
        drop(store);
        polls += 1;
    }
}

/// Two controllers of one run: one acknowledgement, and both are told of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_acknowledgers_racing_leave_one_acknowledgement() {
    let publishing = Publishing::new().await;
    let published = publishing.publish().await.unwrap();
    let before = contents(publishing.store());
    let (one, other) = tokio::join!(
        publishing.acknowledge(&published),
        publishing.acknowledge(&published)
    );
    assert_eq!(one.as_ref().unwrap(), other.as_ref().unwrap());
    assert_eq!(contents(publishing.store()).len(), before.len() + 2);
}
