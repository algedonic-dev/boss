//! Publishing what an ended group collected (68e53553 S4). The group is the
//! real one of publication.rs. Its login is leased, renewed, collected and
//! published through the production doors, in the store the group's record
//! names; the person and the provider are synthetic.
use super::super::publication::PublicationContext;
use super::super::publish::NotPublished;
use super::publication::Collection;
use super::reservation::{contents, uid};
use super::*;
use crate::launch_controller::managed_cache::{
    self as cache, Lease,
    files::{
        AwaitingVerification, PrivateVerifier, RetainedCache,
        publication::{Receipt, Standing, Withheld},
    },
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(super) type Logins<V> = Arc<Mutex<FileStore<V>>>;

/// A private directory, or a private file with `bytes`.
pub(super) fn private(path: &Path, bytes: Option<&[u8]>) {
    let mode = match bytes {
        Some(bytes) => {
            std::fs::write(path, bytes).unwrap();
            0o600
        }
        None => {
            std::fs::create_dir_all(path).unwrap();
            0o700
        }
    };
    // mode-bits-ok: private broker fixtures, never an executable file
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// An ended group and its login store, Collected.
pub(super) struct Publishing {
    pub(super) collection: Collection,
    pub(super) logins: Logins<Verified>,
    pub(super) lease: Lease,
}
impl Publishing {
    pub(super) async fn new() -> Self {
        let mut collection = Collection::ended().await;
        let record = collection.context().await.unwrap().ended.record;
        let launch = &mut collection.running.launch;
        let store = launch.login_store().await;
        let held =
            issuer::acquire_verified(&launch.request, &record.prepared, &launch.binding, store)
                .unwrap();
        let taken = held.lease().clone();
        drop(held);

        // The container its record says ran, stopped, and what that left.
        let pods = json!({"apiVersion":"v1","kind":"PodList",
            "metadata":{"resourceVersion":"7"},"items":[record.original_pod]});
        let running = super::super::records::job_binding(&record.original_job, &record.prepared)
            .unwrap()
            .observe_running(&record.original_job, &pods)
            .unwrap();
        let mut store = FileStore::open(&launch.logins, uid(), AwaitingVerification).unwrap();
        let lease = cache::bind(&taken, &running, &mut store).unwrap();
        let stopped = crate::launch_controller::Outcome {
            ending: "native_exited".into(),
            job_uid: Some(super::records::JOB.into()),
            stop_observed: true,
            evidence_complete: true,
            workspace_retained: true,
            observations: vec![],
        };
        let left = boss_testing::scratch_dir("publish-verified-workspace");
        private(&left, None);
        private(&left.join("auth.json"), Some(launch.person.login()));
        store.attach_retained(
            RetainedCache::open(&left, uid(), &lease, &running, &stopped).unwrap(),
        );
        let mut store = launch.person.renew_in(store, lease.clone()).await;
        cache::finish(&lease, &stopped, &mut store).unwrap();
        Self {
            collection,
            logins: Arc::new(Mutex::new(store)),
            lease,
        }
    }
    pub(super) fn store(&self) -> &Path {
        &self.collection.running.launch.logins
    }
    pub(super) fn part(&self, name: &str) -> PathBuf {
        self.store().join(name.replace(
            "{}",
            &self.collection.running.launch.request.nonce.to_string(),
        ))
    }
    pub(super) fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.store().join("state.json")).unwrap()).unwrap()
    }
    pub(super) async fn publish(&self) -> Result<Receipt, NotPublished> {
        self.publish_in(self.logins.clone()).await
    }
    async fn publish_in<V: PrivateVerifier + 'static>(
        &self,
        logins: Logins<V>,
    ) -> Result<Receipt, NotPublished> {
        let context = self.collection.context().await.unwrap();
        self.publish_on(
            context,
            logins,
            self.collection.running.launch.metadata.clone(),
            || 0,
        )
        .await
    }
    async fn publish_on<V: PrivateVerifier + 'static>(
        &self,
        context: PublicationContext,
        logins: Logins<V>,
        metadata: Arc<Metadata>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Receipt, NotPublished> {
        let caller = signed(&self.collection.running.launch.caller);
        context
            .publish_verified(logins, caller, metadata, clock)
            .await
    }
    /// Refused as `answer`, with the login store as it was.
    async fn refused(&self, answer: Withheld, why: &str) {
        let before = contents(self.store());
        assert_eq!(
            self.publish().await,
            Err(NotPublished::Login(answer)),
            "{why}"
        );
        assert_eq!(contents(self.store()), before, "{why}");
    }
}

/// One publication: four files, the state untouched, and the same receipt to
/// everybody who asks after it, a broker that restarted included.
#[tokio::test]
async fn an_ended_groups_collected_login_is_published_once_and_made_ready_for_nobody() {
    let publishing = Publishing::new().await;
    let launch = &publishing.collection.running.launch;
    let before = contents(publishing.store());
    let held = publishing.state();
    assert!(held["Collected"].is_array());
    let receipt = publishing.publish().await.unwrap();
    assert_eq!(receipt.generation(), launch.request.nonce.to_string());
    assert!(receipt.well_formed(launch.request.run, launch.request.nonce));
    let after = contents(publishing.store());
    let mut added = after.clone();
    added.retain(|name, _| !before.contains_key(name));
    let nonce = launch.request.nonce;
    assert_eq!(
        added.into_keys().collect::<Vec<_>>(),
        [
            format!("generation-{nonce}.auth"),
            format!("publication-{nonce}-effect.json"),
            format!("publication-{nonce}-receipt.json"),
            format!("publication-{nonce}.json"),
        ]
    );
    assert!(before.iter().all(|(name, sha)| after[name] == *sha));
    // The renewed login, not the one the run was given, and no word of
    // either in a record or in the answer.
    let renewed = std::fs::read(publishing.part("generation-{}.auth")).unwrap();
    assert_ne!(renewed, launch.login());
    let mut said = format!("{receipt:?}");
    for name in ["{}.json", "{}-effect.json", "{}-receipt.json"] {
        said += &std::fs::read_to_string(publishing.part(&format!("publication-{name}"))).unwrap();
    }
    for login in [renewed.as_slice(), launch.login()] {
        let login: Value = serde_json::from_slice(login).unwrap();
        for token in ["id_token", "access_token", "refresh_token"] {
            assert!(!said.contains(login["tokens"][token].as_str().unwrap()));
        }
    }

    assert_eq!(publishing.publish().await.as_ref(), Ok(&receipt));
    let Publishing {
        collection,
        logins,
        lease,
    } = publishing;
    drop(logins);
    let store = FileStore::open(
        &collection.running.launch.logins,
        uid(),
        AwaitingVerification,
    );
    let store = store.unwrap();
    assert_eq!(
        store.standing(&lease),
        Ok(Standing::Whole(receipt.clone())),
        "a later broker reads another standing"
    );
    let context = collection.context().await.unwrap();
    let launch = &collection.running.launch;
    let again = context
        .publish_verified(
            Arc::new(Mutex::new(store)),
            signed(&launch.caller),
            launch.metadata.clone(),
            || 0,
        )
        .await;
    assert_eq!(again, Ok(receipt));
    assert_eq!(contents(&launch.logins), after);
}

/// Two publishers of one run, each with a context of its own: one of them
/// writes, both are told of that one publication, and no other owner opens
/// the store beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_publishers_racing_leave_one_publication() {
    let publishing = Publishing::new().await;
    assert!(FileStore::open(publishing.store(), uid(), AwaitingVerification).is_err());
    let before = contents(publishing.store());
    let (one, other) = tokio::join!(publishing.publish(), publishing.publish());
    assert_eq!(one.as_ref().unwrap(), other.as_ref().unwrap());
    assert_eq!(contents(publishing.store()).len(), before.len() + 4);
    let store = publishing.logins.lock().unwrap();
    assert_eq!(
        store.standing(&publishing.lease),
        Ok(Standing::Whole(one.unwrap()))
    );
}

/// The state is judged, not only the lease in it (review ba0d76b7 A3): this
/// group's own lease, locked or never collected, publishes nothing, and
/// asking unlocks nothing.
#[tokio::test]
async fn a_lease_that_is_the_groups_own_publishes_only_from_a_collected_state() {
    let publishing = Publishing::new().await;
    let state = publishing.store().join("state.json");
    let collected = std::fs::read(&state).unwrap();
    let lease = publishing.state()["Collected"][0].clone();
    for (held, answer) in [
        (json!({"Quarantined":lease}), Withheld::Quarantined),
        (json!({"Leased":lease}), Withheld::NotCollected),
        (json!({"Ready":lease["installed"]}), Withheld::NotCollected),
        (json!({"Unlocked":lease}), Withheld::Unread),
    ] {
        std::fs::write(&state, serde_json::to_vec(&held).unwrap()).unwrap();
        publishing.refused(answer, &held.to_string()).await;
        assert_eq!(publishing.state(), held);
    }
    std::fs::write(&state, collected).unwrap();
    publishing.publish().await.unwrap();
}

/// Collected, but for another run or under another renewal owner. The first
/// is not this group's lease; the second no group's intent names, and the
/// store's own enrollment tells (review ba0d76b7 A3).
#[tokio::test]
async fn a_collection_under_a_lease_that_is_not_the_groups_is_refused() {
    let publishing = Publishing::new().await;
    let state = publishing.store().join("state.json");
    let collected = publishing.state();
    let other = json!(uuid::Uuid::from_u128(77));
    for (pointer, answer) in [
        ("/Collected/0/run", Withheld::OtherLease),
        ("/Collected/0/nonce", Withheld::OtherLease),
        ("/Collected/0/binding/container_id", Withheld::OtherLease),
        (
            "/Collected/0/installed/renewal_owner",
            Withheld::Disagrees("lease"),
        ),
        ("/Collected/1/generation", Withheld::Disagrees("collection")),
    ] {
        let mut altered = collected.clone();
        *altered.pointer_mut(pointer).unwrap() = other.clone();
        std::fs::write(&state, serde_json::to_vec(&altered).unwrap()).unwrap();
        publishing.refused(answer, pointer).await;
    }
    std::fs::write(&state, serde_json::to_vec(&collected).unwrap()).unwrap();
    publishing.publish().await.unwrap();
}

/// The store must be the one the group's record names, still holding the
/// login the lease was taken on, as it was enrolled.
#[tokio::test]
async fn a_store_that_is_not_the_one_the_group_ran_on_is_refused() {
    let publishing = Publishing::new().await;
    let launch = &publishing.collection.running.launch;

    // A whole copy of it, somewhere else.
    let copy = boss_testing::scratch_dir("publish-verified-copy");
    private(&copy, None);
    for name in contents(publishing.store()).keys() {
        let bytes = std::fs::read(publishing.store().join(name)).unwrap();
        private(&copy.join(name), Some(&bytes));
    }
    let foreign = FileStore::open(&copy, uid(), AwaitingVerification).unwrap();
    let before = contents(&copy);
    assert_eq!(
        publishing.publish_in(Arc::new(Mutex::new(foreign))).await,
        Err(NotPublished::Login(Withheld::Disagrees("store")))
    );
    assert_eq!(contents(&copy), before);
    // Its record names another owner of the same directory.
    let context = publishing.collection.context().await.unwrap();
    let record = &context.ended.record;
    let judged = |owner| {
        let logins = publishing.logins.lock().unwrap();
        logins.leased_from(
            &record.bindings,
            &publishing.lease,
            &record.store_root,
            owner,
        )
    };
    assert_eq!(judged(record.owner), Ok(()));
    assert_eq!(judged(record.owner + 1), Err(Withheld::Disagrees("store")));
    drop(context);
    // Moved from under its owner, there is nothing at that name to compare.
    let aside = publishing.store().with_extension("aside");
    std::fs::rename(publishing.store(), &aside).unwrap();
    assert_eq!(
        publishing.publish().await,
        Err(NotPublished::Login(Withheld::Unread))
    );
    std::fs::rename(&aside, publishing.store()).unwrap();

    let original = publishing.store().join("issuer-original.json");
    let selected = publishing.store().join("selected.json");
    let first = publishing
        .store()
        .join(format!("generation-{}.auth", launch.person.operation()));
    let collected = publishing.part("collected-{}.auth");
    let whole = [&original, &selected, &first, &collected]
        .map(|path| (path.clone(), std::fs::read(path).unwrap()));
    // Enrolled under other bindings, with the selection pointed at them: the
    // digests agree, and it is still not what this group ran under.
    let mut altered: Value = serde_json::from_slice(&whole[0].1).unwrap();
    altered["binding"]["storage_generation"] = json!("2001-01-01T00:00:00Z");
    let altered = serde_json::to_vec(&altered).unwrap();
    let pointed = String::from_utf8(whole[1].1.clone()).unwrap().replace(
        &crate::launch_controller::hash(&whole[0].1),
        &crate::launch_controller::hash(&altered),
    );
    assert_ne!(pointed.as_bytes(), whole[1].1);
    // Another login of the very same length, so only its digest tells.
    let mut another = whole[2].1.clone();
    another[0] ^= 1;
    for (changes, answer) in [
        (
            vec![
                (&original, Some(altered.as_slice())),
                (&selected, Some(pointed.as_bytes())),
            ],
            Withheld::Disagrees("lease"),
        ),
        (
            vec![(&original, Some(&altered))],
            Withheld::Disagrees("enrollment"),
        ),
        (
            vec![(&first, Some(another.as_slice()))],
            Withheld::Disagrees("enrollment"),
        ),
        (
            vec![(&collected, Some(b"{}".as_slice()))],
            Withheld::Disagrees("collection"),
        ),
        (vec![(&selected, None)], Withheld::Unread),
        (vec![(&first, None)], Withheld::Unread),
        (vec![(&collected, None)], Withheld::Unread),
    ] {
        let names: Vec<_> = changes.iter().map(|(path, _)| path.file_name()).collect();
        let why = format!("{names:?}");
        for (path, bytes) in changes {
            match bytes {
                Some(bytes) => private(path, Some(bytes)),
                None => std::fs::remove_file(path).unwrap(),
            }
        }
        publishing.refused(answer, &why).await;
        for (path, bytes) in &whole {
            private(path, Some(bytes));
        }
    }
    // The proof is asked too: once it has expired it publishes nothing.
    publishing.logins.lock().unwrap().expire();
    publishing
        .refused(Withheld::Unverified, "expired proof")
        .await;
}

/// A context that no longer holds reaches the store not at all, says which
/// of its reasons it was, and costs neither the login nor its proof: the
/// next asking publishes.
#[tokio::test]
async fn a_context_that_does_not_hold_again_publishes_nothing_and_loses_nothing() {
    let publishing = Publishing::new().await;
    let running = &publishing.collection.running;
    let launch = &running.launch;
    let before = contents(publishing.store());
    let expires_at = launch.caller.expires_at;

    let mut closed = (*launch.metadata).clone();
    closed.run["status"] = json!("closed");
    let context = publishing.collection.context().await.unwrap();
    let refused = publishing
        .publish_on(context, publishing.logins.clone(), Arc::new(closed), || 0)
        .await;
    assert!(matches!(
        refused,
        Err(NotPublished::Context(Unretained::Kept(_)))
    ));

    // Every sample the asking takes is in time. The one before the store is
    // not, and then the one the store takes once its verifier has answered.
    for in_time in [3, 4] {
        let context = publishing.collection.context().await.unwrap();
        let samples = std::sync::atomic::AtomicUsize::new(0);
        let clock = move || match samples.fetch_add(1, Ordering::SeqCst) {
            sample if sample < in_time => 0,
            _ => expires_at,
        };
        let refused = publishing
            .publish_on(
                context,
                publishing.logins.clone(),
                launch.metadata.clone(),
                clock,
            )
            .await;
        assert_eq!(refused, Err(NotPublished::Expired), "{in_time} in time");
        assert_eq!(contents(publishing.store()), before, "{in_time} in time");
    }

    // The group recorded anew as another container, during the wait.
    let context = publishing.collection.context().await.unwrap();
    let run = launch.request.run;
    let kept = [
        launch.root.join(running.file()),
        running.metadata().join(format!("{run}.json")),
    ]
    .map(|path| (path.clone(), std::fs::read(path).unwrap()));
    for (path, _) in &kept {
        std::fs::remove_file(path).unwrap();
    }
    let container = "/items/0/status/containerStatuses/0/containerID";
    let observed = running.observed_with(container, json!("containerd://two"));
    running.keep(observed).await.unwrap();
    running.group.write_run_file().await.unwrap();
    let refused = publishing
        .publish_on(
            context,
            publishing.logins.clone(),
            launch.metadata.clone(),
            || 0,
        )
        .await;
    assert!(matches!(
        refused,
        Err(NotPublished::Context(Unretained::AnotherGroup(_)))
    ));
    // Asked from the start, that record is a group, and not the one this
    // login was leased to.
    publishing
        .refused(Withheld::OtherLease, "recorded anew")
        .await;
    for (path, bytes) in &kept {
        private(path, Some(bytes));
    }

    assert_eq!(contents(publishing.store()), before);
    publishing.publish().await.unwrap();
}

/// A publisher nobody waits for any more has still written all of it or none.
#[tokio::test]
async fn a_publisher_dropped_at_any_point_leaves_nothing_half_written() {
    let publishing = Publishing::new().await;
    let before = contents(publishing.store());
    let mut polls = 0;
    loop {
        let mut publish = Box::pin(publishing.publish());
        let mut left = polls;
        let ended = std::future::poll_fn(|context| {
            if left == 0 {
                return std::task::Poll::Ready(false);
            }
            left -= 1;
            publish.as_mut().poll(context).map(|answer| answer.is_ok())
        })
        .await;
        drop(publish);
        // Whatever it had handed over is finished before the lock is free.
        let store = publishing.logins.lock().unwrap();
        let stands = store.standing(&publishing.lease).unwrap();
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
    assert_eq!(contents(publishing.store()).len(), before.len() + 4);
}
