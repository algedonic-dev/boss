//! A broker that restarted before a renewed login was in use (68e53553 S4),
//! on the group and the store of publish.rs. Every stop is one the production
//! steps can leave, the store is opened anew without a proof, and only the
//! provider and the person are synthetic. How the originals are judged is
//! tested beside it (managed_cache/verification/tests/recovery.rs).
use super::super::recover::{NotRecovered, Recovered};
use super::publication::Collection;
use super::publish::{Publishing, private};
use super::reservation::uid;
use super::*;
use crate::launch_controller::managed_cache::{
    Lease, State,
    files::{
        AwaitingVerification,
        publication::{Receipt, Standing, Withheld},
        selection::{
            acknowledge::Acknowledged,
            recovery::{Reached, Unrecovered, Why},
        },
    },
    verification::{PrivateResponse, RENEWAL, Reads, tests::FakeProvider},
};
use crate::launch_metadata::CacheError;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::AtomicUsize};

pub(super) type Files = BTreeMap<String, Vec<u8>>;
type Answer = Result<PrivateResponse, CacheError>;

/// The provider, counted, each answer passed through `on` on its way.
pub(super) struct Asked<'a> {
    provider: &'a FakeProvider,
    reads: AtomicUsize,
    on: Box<dyn Fn(&'static str, PrivateResponse) -> Answer + Send + Sync + 'a>,
}
impl<'a> Asked<'a> {
    pub(super) fn new(
        provider: &'a FakeProvider,
        on: impl Fn(&'static str, PrivateResponse) -> Answer + Send + Sync + 'a,
    ) -> Self {
        Self {
            provider,
            reads: AtomicUsize::new(0),
            on: Box::new(on),
        }
    }
    pub(super) fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}
#[async_trait::async_trait]
impl Reads for Asked<'_> {
    async fn keys(&self) -> Answer {
        self.reads.fetch_add(1, Ordering::SeqCst);
        (self.on)("keys", self.provider.keys().await?)
    }
    async fn userinfo(&self, access: &str) -> Answer {
        self.reads.fetch_add(1, Ordering::SeqCst);
        (self.on)("access", self.provider.userinfo(access).await?)
    }
}
fn login(why: Why, reached: Reached) -> NotRecovered {
    NotRecovered::Login(Unrecovered {
        why,
        reached: Some(reached),
    })
}
fn unread(why: Withheld) -> NotRecovered {
    NotRecovered::Login(why.into())
}

/// What publishing and acknowledging write, in their order, and how far the
/// login had got when nothing after it was written.
pub(super) const WRITES: [(&str, Reached); 8] = [
    ("publication-{}.json", Reached::Publishing("intent")),
    ("generation-{}.auth", Reached::Publishing("login")),
    ("publication-{}-effect.json", Reached::Publishing("effect")),
    ("publication-{}-receipt.json", Reached::Published),
    ("acknowledgement-{}.json", Reached::Acknowledging("intent")),
    ("selected.json", Reached::Acknowledging("selection")),
    ("state.json", Reached::Acknowledging("ready")),
    ("acknowledgement-{}-receipt.json", Reached::Acknowledged),
];
pub(super) const PUBLISHED: usize = 4;

/// An ended group whose broker is gone, and its login store collected and
/// whole, to be stopped anywhere between.
pub(super) struct Stopped {
    pub(super) collection: Collection,
    lease: Lease,
    collected: Files,
    whole: Files,
    pub(super) receipt: Receipt,
    acknowledged: Acknowledged,
}
impl Stopped {
    pub(super) async fn new() -> Self {
        let publishing = Publishing::new().await;
        let path = publishing.store().to_owned();
        let collected = files(&path);
        let receipt = publishing.publish().await.unwrap();
        let Publishing {
            collection,
            logins,
            lease,
        } = publishing;
        let launch = &collection.running.launch;
        let caller = signed(&launch.caller);
        let context = collection.context().await.unwrap();
        let acknowledged = context
            .acknowledge_verified(
                logins,
                receipt.clone(),
                caller,
                launch.metadata.clone(),
                || 0,
            )
            .await
            .unwrap();
        Self {
            whole: files(&path),
            collection,
            lease,
            collected,
            receipt,
            acknowledged,
        }
    }
    pub(super) fn store(&self) -> &Path {
        &self.collection.running.launch.logins
    }
    fn name(&self, name: &str) -> String {
        name.replace(
            "{}",
            self.lease.worker_plan().unwrap()["nonce"].as_str().unwrap(),
        )
    }
    pub(super) fn part(&self, name: &str) -> PathBuf {
        self.store().join(self.name(name))
    }
    fn original(&self, phase: &str) -> PathBuf {
        self.part(&format!("renew-{{}}-{phase}.private"))
    }
    pub(super) fn provider(&self) -> &FakeProvider {
        self.collection.running.launch.person.provider()
    }
    /// The store as it stood after the first `writes` of the eight.
    pub(super) fn stop(&self, writes: usize) -> Files {
        let mut left = self.collected.clone();
        for (name, _) in &WRITES[..writes] {
            let name = self.name(name);
            left.insert(name.clone(), self.whole[&name].clone());
        }
        self.restore(&left);
        left
    }
    /// The store as `left` had it, and nothing else in it.
    pub(super) fn restore(&self, left: &Files) {
        for name in files(self.store()).into_keys() {
            if !left.contains_key(&name) {
                std::fs::remove_file(self.store().join(name)).unwrap();
            }
        }
        for (name, bytes) in left {
            private(&self.store().join(name), Some(bytes));
        }
    }
    /// A broker that has just started: the store without a proof.
    fn open(&self) -> FileStore<AwaitingVerification> {
        FileStore::open(self.store(), uid(), AwaitingVerification).unwrap()
    }
    async fn recover<P: Reads>(&self, provider: &P) -> Result<Recovered, NotRecovered> {
        self.recover_in(self.open(), provider, || 0).await
    }
    async fn recover_in<P: Reads>(
        &self,
        store: FileStore<AwaitingVerification>,
        provider: &P,
        clock: impl Fn() -> i64,
    ) -> Result<Recovered, NotRecovered> {
        let launch = &self.collection.running.launch;
        let context = self.collection.context().await.unwrap();
        let callers = [signed(&launch.caller), signed(&launch.caller)];
        context
            .recover_verified(store, provider, callers, launch.metadata.clone(), clock)
            .await
    }
    /// The two ordinary steps, on what a recovery gave back.
    async fn finish(&self, recovered: Recovered) -> (Receipt, Acknowledged) {
        let launch = &self.collection.running.launch;
        let logins = Arc::new(Mutex::new(recovered.logins));
        let receipt = match recovered.published {
            Some(receipt) => receipt,
            None => {
                let caller = signed(&launch.caller);
                let metadata = launch.metadata.clone();
                recovered
                    .context
                    .publish_verified(logins.clone(), caller, metadata, || 0)
                    .await
                    .unwrap()
            }
        };
        let context = self.collection.context().await.unwrap();
        let (caller, metadata) = (signed(&launch.caller), launch.metadata.clone());
        let acknowledged = context
            .acknowledge_verified(logins, receipt.clone(), caller, metadata, || 0)
            .await
            .unwrap();
        (receipt, acknowledged)
    }
    /// Refused as `answer` before the provider was asked, every file as it
    /// was.
    async fn refused(&self, answer: NotRecovered, why: &str) {
        let before = files(self.store());
        let asked = Asked::new(self.provider(), |_, answer| Ok(answer));
        assert_eq!(self.recover(&asked).await.err(), Some(answer), "{why}");
        assert_eq!(asked.reads(), 0, "{why}: the provider was asked");
        assert!(
            files(self.store()) == before,
            "{why}: something was written"
        );
    }
}
pub(super) fn files(root: &Path) -> Files {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            (name, std::fs::read(path).unwrap())
        })
        .collect()
}
/// What `after` holds beside `before`, which is all still there.
fn added(before: &Files, after: &Files, why: &str) -> Files {
    for (name, bytes) in before {
        assert!(after.get(name) == Some(bytes), "{why}: {name} was changed");
    }
    let mut added = after.clone();
    added.retain(|name, _| !before.contains_key(name));
    added
}
/// The provider's answers that were kept, by read. Each is under the digest
/// of what it holds, and nothing else was added.
fn answers(added: &Files) -> Vec<&str> {
    let mut reads = Vec::new();
    for (name, bytes) in added {
        let (read, digest) = name
            .strip_suffix(".private")
            .and_then(|name| name.strip_prefix("recovery-"))
            .and_then(|name| name.get(37..)?.split_once('-'))
            .unwrap_or_else(|| panic!("{name} is no answer of a provider"));
        assert_eq!(digest, crate::launch_controller::hash(bytes), "{name}");
        reads.push(read);
    }
    reads
}

/// Stopped after each write there is, a broker with no proof recovers one
/// without spending a token, the ordinary steps finish what was begun, and
/// the login is in use once.
#[tokio::test]
async fn a_restart_at_any_write_is_recovered_and_finished_once() {
    let stopped = Stopped::new().await;
    assert_eq!(stopped.provider().refreshes(), 1);
    for writes in 0..WRITES.len() {
        let left = stopped.stop(writes);
        let reached = match writes {
            0 => Reached::Collected,
            _ => WRITES[writes - 1].1,
        };
        let recovered = stopped.recover(stopped.provider()).await.ok().unwrap();
        assert_eq!(recovered.reached, reached);
        let published = (writes >= PUBLISHED).then(|| stopped.receipt.clone());
        assert_eq!(recovered.published, published, "{reached:?}");
        let kept = files(stopped.store());
        let evidence = added(&left, &kept, "recovering");
        assert_eq!(answers(&evidence), ["access", "keys"], "{reached:?}");

        // Lost again before it was used, and asked again: the same answer,
        // and not a file more.
        drop(recovered);
        let recovered = stopped.recover(stopped.provider()).await.ok().unwrap();
        assert_eq!(recovered.reached, reached);
        assert!(files(stopped.store()) == kept, "{reached:?}: wrote again");

        let (receipt, acknowledged) = stopped.finish(recovered).await;
        assert_eq!(receipt, stopped.receipt, "{reached:?}");
        let mut finished = files(stopped.store());
        finished.retain(|name, _| !evidence.contains_key(name));
        let begun = writes > PUBLISHED;
        assert!(finished.keys().eq(stopped.whole.keys()), "{reached:?}");
        for (name, bytes) in &finished {
            // An acknowledgement begun after the restart names the admission
            // it was asked on. One begun before it keeps the first.
            if begun || !name.starts_with("acknowledgement-") {
                assert!(*bytes == stopped.whole[name], "{reached:?}: {name}");
            }
        }
        assert_eq!(acknowledged == stopped.acknowledged, begun, "{reached:?}");

        // Whole, there is nothing to recover, and nothing is asked or kept.
        stopped
            .refused(login(Why::Acknowledged, Reached::Acknowledged), "whole")
            .await;
    }
    assert_eq!(stopped.provider().refreshes(), 1, "a token was spent");

    // The next run is leased the login the last recovery put in use, and that
    // changes nothing of what the first run is told.
    let next = State::Leased(stopped.lease.clone());
    let state = stopped.store().join("state.json");
    private(&state, Some(&serde_json::to_vec(&next).unwrap()));
    stopped
        .refused(login(Why::Acknowledged, Reached::Acknowledged), "leased on")
        .await;
}

/// Every original the renewal kept is needed. Missing, cut, readable by
/// others or another run's, it is named before the provider is asked, and is
/// left as it was found.
#[tokio::test]
async fn a_lost_or_changed_original_is_named_and_nothing_is_written() {
    let stopped = Stopped::new().await;
    let elsewhere = Stopped::new().await;
    // The same person at the same provider gives these the same bytes.
    let alike: Vec<_> = RENEWAL
        .into_iter()
        .filter(|phase| {
            let read = |of: &Stopped| std::fs::read(of.original(phase)).unwrap();
            read(&stopped) == read(&elsewhere)
        })
        .collect();
    assert_eq!(
        alike,
        ["keys", "access-before", "replacement-keys", "access-after"]
    );
    for (writes, reached) in [
        (0, Reached::Collected),
        (4, Reached::Published),
        (6, Reached::Acknowledging("selection")),
    ] {
        let left = stopped.stop(writes);
        for phase in RENEWAL {
            let path = stopped.original(phase);
            let bytes = std::fs::read(&path).unwrap();
            let refused = async |why: &str| {
                let answer = login(Why::Original(phase), reached);
                stopped.refused(answer, &format!("{phase} {why}")).await;
                stopped.restore(&left);
            };
            std::fs::remove_file(&path).unwrap();
            refused("lost").await;
            private(&path, Some(&bytes[..bytes.len() - 1]));
            refused("cut").await;
            private(&path, Some(b"{}"));
            refused("changed").await;
            let open =
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o644);
            std::fs::set_permissions(&path, open).unwrap();
            refused("open to others").await;
            if !alike.contains(&phase) {
                let mut theirs = std::fs::read(elsewhere.original(phase)).unwrap();
                if phase == "refresh-intent" {
                    // Every group here has one run id, and another run's
                    // intent names its own.
                    let run = stopped.collection.running.launch.request.run.to_string();
                    let other = uuid::Uuid::from_u128(77).to_string();
                    let text = String::from_utf8(theirs).unwrap();
                    theirs = text.replace(&run, &other).into_bytes();
                }
                private(&path, Some(&theirs));
                refused("another run's").await;
            }
        }
    }
    // The login it collected, which publishing would conserve.
    stopped.stop(0);
    let collected = stopped.part("collected-{}.auth");
    let theirs = std::fs::read(elsewhere.part("collected-{}.auth")).unwrap();
    private(&collected, Some(&theirs));
    stopped
        .refused(
            unread(Withheld::Disagrees("collection")),
            "another collection",
        )
        .await;
    std::fs::remove_file(&collected).unwrap();
    stopped
        .refused(unread(Withheld::Unread), "no collection")
        .await;
}

/// A record of the publication or the acknowledgement that is cut, changed
/// or gone beneath a later one is named, never finished.
#[tokio::test]
async fn a_broken_record_is_named_and_never_finished() {
    let stopped = Stopped::new().await;
    for (index, (name, _)) in WRITES.iter().enumerate() {
        let part = [
            "intent",
            "login",
            "effect",
            "receipt",
            "intent",
            "selection",
            "ready",
            "receipt",
        ][index];
        let why = match index {
            0..4 => Why::Publication(part),
            _ => Why::Acknowledgement(part),
        };
        stopped.stop(index + 1);
        let path = stopped.part(name);
        let bytes = std::fs::read(&path).unwrap();
        match *name {
            // Read by its type first, so another run's stands for a change.
            "state.json" => {
                let mut other: Value = serde_json::from_slice(&bytes).unwrap();
                other["Ready"]["generation"] = json!(uuid::Uuid::new_v4());
                private(&path, Some(&serde_json::to_vec(&other).unwrap()));
            }
            _ => private(&path, Some(&bytes[..bytes.len() - 1])),
        }
        stopped
            .refused(NotRecovered::Login(why.into()), &format!("{name} changed"))
            .await;
    }
    for (writes, lost, why) in [
        (4, "publication-{}.json", Why::Publication("intent")),
        (5, "publication-{}-effect.json", Why::Publication("effect")),
        (
            5,
            "publication-{}-receipt.json",
            Why::Publication("receipt"),
        ),
        (8, "acknowledgement-{}.json", Why::Acknowledgement("intent")),
    ] {
        stopped.stop(writes);
        std::fs::remove_file(stopped.part(lost)).unwrap();
        stopped
            .refused(NotRecovered::Login(why.into()), &format!("{lost} lost"))
            .await;
    }
}

/// The state, the selection, the lease, the bindings and the store are each
/// judged. A locked login stays locked: asking says so and nothing more.
#[tokio::test]
async fn a_store_that_is_not_this_groups_interrupted_one_is_refused() {
    let stopped = Stopped::new().await;
    let state = stopped.store().join("state.json");
    let lease = serde_json::to_value(&stopped.lease).unwrap();
    let mut anothers = lease.clone();
    anothers["nonce"] = json!(uuid::Uuid::from_u128(77));
    for writes in 0..WRITES.len() {
        for locked in [&lease, &anothers] {
            stopped.stop(writes);
            let held = json!({"Quarantined":locked});
            private(&state, Some(&serde_json::to_vec(&held).unwrap()));
            stopped
                .refused(unread(Withheld::Quarantined), "locked")
                .await;
        }
    }
    for held in [
        json!({"Leased":lease}),
        json!({"Ready":lease["installed"]}),
        json!({"Collected":[anothers, lease["installed"]]}),
    ] {
        stopped.stop(PUBLISHED);
        private(&state, Some(&serde_json::to_vec(&held).unwrap()));
        let answer = login(Why::Login(Withheld::NotCollected), Reached::Published);
        stopped.refused(answer, &held.to_string()).await;
    }
    stopped.stop(PUBLISHED);
    private(&state, Some(b"{}"));
    stopped.refused(unread(Withheld::Unread), "no state").await;

    // Another login selected since.
    let left = stopped.stop(PUBLISHED);
    let selected = stopped.store().join("selected.json");
    let mut other: Value = serde_json::from_slice(&left["selected.json"]).unwrap();
    other["installed"]["generation"] = json!(uuid::Uuid::from_u128(77));
    private(&selected, Some(&serde_json::to_vec(&other).unwrap()));
    let answer = Why::Login(Withheld::Disagrees("enrollment"));
    stopped
        .refused(login(answer, Reached::Published), "another selection")
        .await;

    // Collected under a lease that is not this group's, or not this login's.
    let witness = stopped.part("collected-{}.json");
    for (pointer, answer) in [
        ("/lease/run", Withheld::OtherLease),
        ("/lease/binding/container_id", Withheld::OtherLease),
        ("/lease/nonce", Withheld::Disagrees("collection")),
        (
            "/lease/installed/renewal_owner",
            Withheld::Disagrees("lease"),
        ),
    ] {
        let left = stopped.stop(0);
        let mut altered: Value =
            serde_json::from_slice(&left[&stopped.name("collected-{}.json")]).unwrap();
        *altered.pointer_mut(pointer).unwrap() = json!(uuid::Uuid::from_u128(77));
        private(&witness, Some(&serde_json::to_vec(&altered).unwrap()));
        stopped.refused(unread(answer), pointer).await;
    }
    std::fs::remove_file(&witness).unwrap();
    stopped
        .refused(unread(Withheld::NotCollected), "never collected")
        .await;

    // Enrolled under other bindings, its own records agreeing.
    let left = stopped.stop(PUBLISHED);
    let original = &left["issuer-original.json"];
    let mut altered: Value = serde_json::from_slice(original).unwrap();
    altered["binding"]["storage_generation"] = json!("2001-01-01T00:00:00Z");
    let altered = serde_json::to_vec(&altered).unwrap();
    let hash = crate::launch_controller::hash;
    let pointed = String::from_utf8(left["selected.json"].clone())
        .unwrap()
        .replace(&hash(original), &hash(&altered));
    private(
        &stopped.store().join("issuer-original.json"),
        Some(&altered),
    );
    private(&selected, Some(pointed.as_bytes()));
    stopped
        .refused(unread(Withheld::Disagrees("lease")), "other bindings")
        .await;

    // A whole copy of the store, somewhere else.
    let left = stopped.stop(PUBLISHED);
    let copy = boss_testing::scratch_dir("recover-verified-copy");
    private(&copy, None);
    for (name, bytes) in &left {
        private(&copy.join(name), Some(bytes));
    }
    let store = FileStore::open(&copy, uid(), AwaitingVerification).unwrap();
    let asked = Asked::new(stopped.provider(), |_, answer| Ok(answer));
    let answer = stopped.recover_in(store, &asked, || 0).await.err();
    assert_eq!(answer, Some(unread(Withheld::Disagrees("store"))));
    assert_eq!(asked.reads(), 0);
    assert!(files(&copy) == left);
}

/// A renewed login that ran out while the broker was down is not recovered:
/// its originals agree, and it is no longer current.
#[tokio::test]
async fn a_renewed_login_that_ran_out_is_not_recovered() {
    let stopped = Stopped::new().await;
    stopped.stop(0);
    let plan = stopped.lease.worker_plan().unwrap();
    let nonce = serde_json::from_value(plan["nonce"].clone()).unwrap();
    let person = &stopped.collection.running.launch.person;
    let now = boss_clock_client::wall_now().timestamp();
    let (state, mut witness): (Value, Value) = {
        let read = |name: &str| serde_json::from_slice(&stopped.collected[name]).unwrap();
        (read("state.json"), read(&stopped.name("collected-{}.json")))
    };
    assert!(state["Collected"].is_array());
    for (began, runs_out) in [(now, false), (now - 7200, true)] {
        let kept = person
            .renewed_at(plan["run"].as_str().unwrap(), nonce, began)
            .await;
        for (phase, bytes) in RENEWAL.into_iter().zip(&kept) {
            private(&stopped.original(phase), Some(bytes));
        }
        witness["bytes"] = json!(kept[7].len());
        witness["sha256"] = json!(crate::launch_controller::hash(&kept[7]));
        private(&stopped.part("collected-{}.auth"), Some(&kept[7]));
        let bytes = serde_json::to_vec(&witness).unwrap();
        // The witness is read by its fields, and written in their order.
        private(&stopped.part("collected-{}.json"), Some(&bytes));
        let answer = login(Why::Expired, Reached::Collected);
        if runs_out {
            stopped.refused(answer, "ran out").await;
        } else {
            // Current, it is only the provider that does not know it.
            let refused = stopped.recover(stopped.provider()).await.err();
            let answer = login(Why::Provider("access"), Reached::Collected);
            assert_eq!(refused, Some(answer));
        }
    }
}

/// The provider's two answers are kept whole before they are read, and one
/// that does not confirm the login makes no proof. A later one may.
#[tokio::test]
async fn an_answer_that_does_not_confirm_the_login_is_kept_and_makes_no_proof() {
    let stopped = Stopped::new().await;
    let changed = |answer: PrivateResponse, change: &dyn Fn(&mut Value)| {
        let mut body: Value = serde_json::from_slice(&answer.body).unwrap();
        change(&mut body);
        let body = serde_json::to_vec(&body).unwrap();
        Ok(PrivateResponse { body, ..answer })
    };
    let failed = |answer| {
        Ok(PrivateResponse {
            status: 503,
            ..answer
        })
    };
    let cut = |answer| {
        Ok(PrivateResponse {
            complete: false,
            ..answer
        })
    };
    type Change<'a> = Box<dyn Fn(PrivateResponse) -> Answer + Send + Sync + 'a>;
    let cases: Vec<(&str, &str, Change)> = vec![
        (
            "keys",
            "no answer",
            Box::new(|_| Err(CacheError::Unavailable)),
        ),
        ("keys", "failed", Box::new(failed)),
        ("keys", "cut", Box::new(cut)),
        (
            "keys",
            "an unknown key",
            Box::new(|answer| changed(answer, &|body| body["keys"][0]["kid"] = json!("other"))),
        ),
        (
            "keys",
            "a wrong signature",
            Box::new(|answer| {
                changed(answer, &|body| {
                    let key = body["keys"][0]["n"].as_str().unwrap().to_owned();
                    let (head, tail) = key.split_at(20);
                    let other = if tail.starts_with('A') { "B" } else { "A" };
                    body["keys"][0]["n"] = json!(format!("{head}{other}{}", &tail[1..]));
                })
            }),
        ),
        (
            "access",
            "no answer",
            Box::new(|_| Err(CacheError::Unavailable)),
        ),
        ("access", "failed", Box::new(failed)),
        ("access", "cut", Box::new(cut)),
        (
            "access",
            "another subject",
            Box::new(|answer| changed(answer, &|body| body["sub"] = json!("another-subject"))),
        ),
    ];
    for writes in [0, 6] {
        let reached = [Reached::Collected, Reached::Acknowledging("selection")][writes / 6];
        for (read, why, change) in &cases {
            let left = stopped.stop(writes);
            let asked = Asked::new(stopped.provider(), |asked, answer| {
                if asked == *read {
                    change(answer)
                } else {
                    Ok(answer)
                }
            });
            let refused = stopped.recover(&asked).await.err();
            let expected = login(Why::Provider(read), reached);
            assert_eq!(refused, Some(expected), "{read}: {why}");
            let kept = added(&left, &files(stopped.store()), why);
            let mut kept = answers(&kept);
            kept.reverse();
            let given = usize::from(*why != "no answer");
            let first = ["keys"].into_iter().filter(|_| *read == "access");
            let own = std::iter::repeat_n(*read, given);
            assert!(kept.iter().copied().eq(first.chain(own)), "{read}: {why}");
            assert_eq!(asked.reads(), if *read == "keys" { 1 } else { 2 });
        }
        // The answers that failed are still there beside the one that does
        // not.
        let recovered = stopped.recover(stopped.provider()).await.ok().unwrap();
        stopped.finish(recovered).await;
    }
    assert_eq!(stopped.provider().refreshes(), 1, "a token was spent");
}

/// An answer that cannot be kept is not read. One already kept is not
/// written over, even when it was changed since.
#[tokio::test]
async fn an_answer_that_cannot_be_kept_is_not_read() {
    let stopped = Stopped::new().await;
    for read in ["keys", "access"] {
        let left = stopped.stop(PUBLISHED);
        drop(stopped.recover(stopped.provider()).await.ok().unwrap());
        let kept = added(&left, &files(stopped.store()), read);
        let name = kept
            .keys()
            .find(|name| name.contains(&format!("-{read}-")))
            .unwrap();
        private(&stopped.store().join(name), Some(b"changed since"));
        let before = files(stopped.store());
        let refused = stopped.recover(stopped.provider()).await.err();
        let answer = login(Why::Unkept(read), Reached::Published);
        assert_eq!(refused, Some(answer));
        assert!(files(stopped.store()) == before, "{read}");

        // The lock lost while the provider was asked.
        let left = stopped.stop(PUBLISHED);
        let lock = stopped.store().join("lease.lock");
        let asked = Asked::new(stopped.provider(), |asked, answer| {
            if asked == read {
                std::fs::remove_file(&lock).unwrap();
            }
            Ok(answer)
        });
        let refused = stopped.recover(&asked).await.err();
        let answer = login(Why::Unkept(read), Reached::Published);
        assert_eq!(refused, Some(answer));
        private(&lock, Some(b""));
        let kept = files(stopped.store());
        let kept = added(&left, &kept, read);
        assert_eq!(kept.len(), usize::from(read == "access"), "{read}");
    }
}

/// Everything is judged again after the provider answered. What changed
/// meanwhile makes no proof, though each reading is whole in itself.
#[tokio::test]
async fn a_store_that_changed_while_the_provider_was_asked_makes_no_proof() {
    let stopped = Stopped::new().await;
    let read = |name: &str| stopped.whole[&stopped.name(name)].clone();
    let locked = json!({"Quarantined":stopped.lease});
    // The same account in an answer of other bytes, and the same begun
    // acknowledgement on another admission: each agrees with all the rest.
    let account: Value = serde_json::from_slice(&read("renew-{}-access-after.private")).unwrap();
    let mut account = account;
    let body = br#"{"sub":"synthetic-subject","seen":"again"}"#;
    account["body_base64"] = json!(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        body
    ));
    let intent = String::from_utf8(read("acknowledgement-{}.json")).unwrap();
    let asked_on = intent.replace("launch-admission-", "launch-admission-0");
    assert_ne!(asked_on, intent);
    // Enrolled as somebody approved under another address, and selected so.
    let first = &stopped.collected["issuer-original.json"];
    let enrolled = String::from_utf8(first.clone()).unwrap();
    let approved = enrolled.replace("approved@example.invalid", "another@example.invalid");
    assert_ne!(approved, enrolled);
    let hash = crate::launch_controller::hash;
    let selected = String::from_utf8(stopped.collected["selected.json"].clone()).unwrap();
    let selected = selected.replace(&hash(first), &hash(approved.as_bytes()));
    let changed = |reached| login(Why::Changed, reached);
    let one = |name: &'static str, bytes| vec![(name, bytes)];
    let cases = [
        (
            PUBLISHED,
            vec![
                ("issuer-original.json", Some(approved.into_bytes())),
                ("selected.json", Some(selected.into_bytes())),
            ],
            changed(Reached::Published),
        ),
        (
            PUBLISHED,
            one("state.json", Some(serde_json::to_vec(&locked).unwrap())),
            unread(Withheld::Quarantined),
        ),
        (
            PUBLISHED,
            one(
                "acknowledgement-{}.json",
                Some(read("acknowledgement-{}.json")),
            ),
            changed(Reached::Acknowledging("intent")),
        ),
        (
            PUBLISHED + 1,
            one("acknowledgement-{}.json", Some(asked_on.into_bytes())),
            changed(Reached::Acknowledging("intent")),
        ),
        (
            PUBLISHED + 1,
            one("selected.json", Some(read("selected.json"))),
            changed(Reached::Acknowledging("selection")),
        ),
        (
            PUBLISHED,
            one("publication-{}-receipt.json", None),
            changed(Reached::Publishing("effect")),
        ),
        (
            PUBLISHED,
            one(
                "renew-{}-access-after.private",
                Some(serde_json::to_vec(&account).unwrap()),
            ),
            changed(Reached::Published),
        ),
        (
            PUBLISHED,
            one("renew-{}-original.private", None),
            login(Why::Original("original"), Reached::Published),
        ),
        (
            PUBLISHED,
            one("collected-{}.json", None),
            unread(Withheld::NotCollected),
        ),
    ];
    for (writes, changes, answer) in cases {
        let mut left = stopped.stop(writes);
        let why = format!(
            "{:?}",
            changes.iter().map(|(name, _)| name).collect::<Vec<_>>()
        );
        let asked = Asked::new(stopped.provider(), |asked, answer| {
            for (name, bytes) in changes.iter().filter(|_| asked == "access") {
                match bytes {
                    Some(bytes) => private(&stopped.part(name), Some(bytes)),
                    None => std::fs::remove_file(stopped.part(name)).unwrap(),
                }
            }
            Ok(answer)
        });
        let refused = stopped.recover(&asked).await.err();
        assert_eq!(refused, Some(answer), "{why}");
        for (name, bytes) in &changes {
            match bytes {
                Some(bytes) => left.insert(stopped.name(name), bytes.clone()),
                None => left.remove(&stopped.name(name)),
            };
        }
        let kept = added(&left, &files(stopped.store()), &why);
        assert_eq!(answers(&kept), ["access", "keys"], "{why}");
    }
}

/// The context is asked before the provider is and after it answered. One
/// that no longer holds, or holds for another group, makes no proof.
#[tokio::test]
async fn a_context_that_does_not_hold_twice_recovers_nothing() {
    let stopped = Stopped::new().await;
    let running = &stopped.collection.running;
    let launch = &running.launch;
    let expires_at = launch.caller.expires_at;
    let left = stopped.stop(PUBLISHED);
    let mut answered = Vec::new();
    // Each asking takes three samples of the clock and one more is taken
    // after it, before anything is done on it.
    for (in_time, reads) in [(0, 0), (3, 0), (4, 2), (7, 2)] {
        let samples = AtomicUsize::new(0);
        let clock = || match samples.fetch_add(1, Ordering::SeqCst) {
            sample if sample < in_time => 0,
            _ => expires_at,
        };
        let asked = Asked::new(stopped.provider(), |_, answer| Ok(answer));
        let refused = stopped.recover_in(stopped.open(), &asked, clock).await;
        assert_eq!(asked.reads(), reads, "{in_time} in time");
        answered.push(match refused.err() {
            Some(NotRecovered::Context(Unretained::Kept(_))) => "context",
            Some(NotRecovered::Expired) => "expired",
            other => panic!("{in_time} in time: {other:?}"),
        });
        let after = files(stopped.store());
        assert_eq!(added(&left, &after, "context").len(), reads);
        stopped.restore(&left);
    }
    assert_eq!(answered, ["context", "expired", "context", "expired"]);

    // The group recorded anew as another container, while the provider was
    // asked.
    let run = launch.request.run;
    let paths = [
        launch.root.join(running.file()),
        running.metadata().join(format!("{run}.json")),
    ];
    let kept = paths.clone().map(|path| std::fs::read(path).unwrap());
    for path in &paths {
        std::fs::remove_file(path).unwrap();
    }
    let container = "/items/0/status/containerStatuses/0/containerID";
    let observed = running.observed_with(container, json!("containerd://two"));
    running.keep(observed).await.unwrap();
    running.group.write_run_file().await.unwrap();
    let anew = paths.clone().map(|path| std::fs::read(path).unwrap());
    let write = |bytes: &[Vec<u8>; 2]| {
        for (path, bytes) in paths.iter().zip(bytes) {
            private(path, Some(bytes));
        }
    };
    write(&kept);
    let asked = Asked::new(stopped.provider(), |asked, answer| {
        if asked == "access" {
            write(&anew);
        }
        Ok(answer)
    });
    let refused = stopped.recover(&asked).await.err();
    assert!(matches!(
        refused,
        Some(NotRecovered::Context(Unretained::AnotherGroup(_)))
    ));
    // Asked from the start, that is a group, and not the one of this lease.
    stopped.restore(&left);
    stopped
        .refused(unread(Withheld::OtherLease), "recorded anew")
        .await;
    write(&kept);
    let recovered = stopped.recover(stopped.provider()).await.ok().unwrap();
    stopped.finish(recovered).await;
}

/// A caller that stops waiting leaves the login as it was, and at most whole
/// answers of the provider beside it.
#[tokio::test]
async fn a_recovery_dropped_at_any_point_changes_nothing() {
    let stopped = Stopped::new().await;
    let left = stopped.stop(PUBLISHED);
    let mut ended = false;
    for polls in 0..400 {
        // What the last one had handed over ends, and with it its lock.
        let mut store = Err(CacheError::Unavailable);
        for _ in 0..500 {
            store = FileStore::open(stopped.store(), uid(), AwaitingVerification);
            if store.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let store = store.expect("the store was never given up");
        let kept = files(stopped.store());
        answers(&added(&left, &kept, "dropped"));
        assert_eq!(
            store.standing(&stopped.lease),
            Ok(Standing::Whole(stopped.receipt.clone()))
        );
        let mut recover = Box::pin(stopped.recover_in(store, stopped.provider(), || 0));
        let mut allowed = polls;
        ended = std::future::poll_fn(|context| {
            if allowed == 0 {
                return std::task::Poll::Ready(false);
            }
            allowed -= 1;
            let answer = recover.as_mut().poll(context);
            answer.map(|answer| answer.map(|_| true).ok().unwrap())
        })
        .await;
        if ended {
            break;
        }
    }
    assert!(ended, "never answered");
}
