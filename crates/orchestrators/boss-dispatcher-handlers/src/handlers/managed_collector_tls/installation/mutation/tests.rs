//! The TLS Secret swap journal's tests (68e53553 S4). The saved ref at
//! 4409719770 drove the journal only through the lifecycle and the custody
//! handoff, neither of which is on main yet, so these drive it directly with
//! a native port whose every answer the test chooses.
use super::super::super::observer::NativeReads;
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const BIRTH: &str = "birth:mutation";

/// How the fake cluster answers its next swap.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// Applied, and the whole Secret comes back.
    Whole,
    /// Applied, and the connection drops before any reply.
    Lost,
    /// Applied, and a 200 with no error arrives cut short (review ce0c9155
    /// B3: HTTP gives the client no way to tell).
    Cut,
    /// Never applied, and the connection drops before any reply.
    Unsent,
    /// Someone else moved the Secret first: a 409 Conflict.
    Conflict,
    /// Applied, and answered after a while.
    Slow,
}

struct Native {
    root: std::path::PathBuf,
    secret: Mutex<SecretData>,
    answers: Mutex<Vec<Answer>>,
    read_status: Mutex<Option<u16>>,
    reads: AtomicUsize,
    swaps: AtomicUsize,
    fences: AtomicUsize,
    /// No fence reaches the cluster.
    fence_refused: AtomicBool,
    intents_when_sent: Mutex<Vec<usize>>,
}
impl Native {
    fn object(&self) -> Value {
        use base64::Engine;
        let secret = self.secret.lock().unwrap();
        let data = secret
            .data
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    Value::String(base64::engine::general_purpose::STANDARD.encode(value)),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        serde_json::json!({"apiVersion":"v1","kind":"Secret","metadata":{"namespace":NAMESPACE,"name":SECRET,"uid":secret.uid,"resourceVersion":secret.version},"data":data})
    }
    fn current(&self) -> SecretData {
        self.secret.lock().unwrap().clone()
    }
    fn reply(status: Option<u16>, body: Vec<u8>, error: Option<&str>) -> NativeReply {
        NativeReply {
            target: Target::Secret,
            status,
            headers: vec![("x-original".into(), b"whole".to_vec())],
            body,
            error: error.map(Into::into),
        }
    }
}
#[async_trait]
impl NativeReads for Native {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        assert!(
            target == Target::Secret,
            "the journal reads only its Secret"
        );
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(status) = *self.read_status.lock().unwrap() {
            return Ok(Self::reply(Some(status), vec![0, 255, 1], None));
        }
        Ok(Self::reply(
            Some(200),
            serde_json::to_vec(&self.object()).unwrap(),
            None,
        ))
    }
}
#[async_trait]
impl TlsNative for Native {
    async fn compare_exchange(
        &self,
        observed: &SecretData,
        entries: &[(String, String)],
    ) -> Result<NativeReply, Refused> {
        self.swaps.fetch_add(1, Ordering::SeqCst);
        self.intents_when_sent
            .lock()
            .unwrap()
            .push(kept(&self.root, "-intent.json").len());
        let answer = {
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() {
                Answer::Whole
            } else {
                answers.remove(0)
            }
        };
        if answer == Answer::Slow {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        if answer == Answer::Conflict {
            self.secret.lock().unwrap().version.push_str("+elsewhere");
        }
        let conflict = || {
            Self::reply(
                Some(409),
                serde_json::to_vec(&serde_json::json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"Conflict","code":409,"details":{"name":SECRET,"kind":"secrets"}})).unwrap(),
                None,
            )
        };
        if answer == Answer::Unsent {
            return Ok(Self::reply(None, Vec::new(), Some("connection refused")));
        }
        {
            let mut secret = self.secret.lock().unwrap();
            if secret.uid != observed.uid || secret.version != observed.version {
                return Ok(conflict());
            }
            for (key, value) in entries {
                secret.data.insert(key.clone(), value.clone());
            }
            secret.version.push_str("+swap");
        }
        let body = serde_json::to_vec(&self.object()).unwrap();
        Ok(match answer {
            Answer::Lost => Self::reply(None, Vec::new(), Some("connection reset by peer")),
            Answer::Cut => Self::reply(Some(200), body[..7].to_vec(), None),
            _ => Self::reply(Some(200), body, None),
        })
    }
    async fn fence(&self, observed: &SecretData, _: uuid::Uuid) -> Result<NativeReply, Refused> {
        self.fences.fetch_add(1, Ordering::SeqCst);
        if self.fence_refused.load(Ordering::SeqCst) {
            return Ok(Self::reply(None, Vec::new(), Some("connection refused")));
        }
        {
            let mut secret = self.secret.lock().unwrap();
            if secret.uid == observed.uid && secret.version == observed.version {
                secret.version.push_str("+fence");
            }
        }
        // What a fence answers is not read: only what stands afterwards is.
        Ok(Self::reply(None, Vec::new(), Some("connection reset")))
    }
}

/// The journal's files in the protected root whose names end in `suffix`.
fn kept(root: &std::path::Path, suffix: &str) -> Vec<std::path::PathBuf> {
    let mut paths = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            (name.starts_with("tls-mutation-") || name.starts_with("tls-native-read-"))
                && name.ends_with(suffix)
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}
/// Each kept completion's verdict.
fn verdicts(root: &std::path::Path) -> Vec<String> {
    let mut verdicts = kept(root, "-completion.json")
        .iter()
        .map(|path| {
            let completion: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            completion["verdict"].as_str().unwrap().to_owned()
        })
        .collect::<Vec<_>>();
    verdicts.sort();
    verdicts
}

async fn journal() -> (
    FileBoundStore,
    Arc<Native>,
    std::path::PathBuf,
    Arc<dyn SecretStore>,
    Arc<dyn PodReader>,
) {
    let (bound, root, store, reader) =
        crate::handlers::managed_collector_tls::tests::mutation_fixture().await;
    let original = bound.original().await.unwrap();
    let native = Arc::new(Native {
        root: root.clone(),
        secret: Mutex::new(SecretData {
            uid: original.uid().unwrap(),
            version: BIRTH.into(),
            data: Default::default(),
        }),
        answers: Mutex::new(Vec::new()),
        read_status: Mutex::new(None),
        reads: AtomicUsize::new(0),
        swaps: AtomicUsize::new(0),
        fences: AtomicUsize::new(0),
        fence_refused: AtomicBool::new(false),
        intents_when_sent: Mutex::new(Vec::new()),
    });
    (
        bound.with_tls_native(native.clone()),
        native,
        root,
        store,
        reader,
    )
}

#[tokio::test]
async fn a_swap_keeps_its_read_and_intent_before_it_is_sent_and_its_reply_before_its_verdict() {
    let (bound, native, root, _, _) = journal().await;
    let observed = native.current();
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .unwrap(),
        WriteAt::Written
    );
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(
        *native.intents_when_sent.lock().unwrap(),
        vec![1],
        "the intent must be on disk before the swap is sent"
    );
    for suffix in ["-intent.json", "-reply.json", "-completion.json"] {
        assert_eq!(kept(&root, suffix).len(), 1, "one {suffix} kept");
    }
    assert_eq!(
        kept(&root, ".json")
            .iter()
            .filter(|path| path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("tls-native-read-"))
            .count(),
        1,
        "the read the swap was judged against is kept"
    );
    assert_eq!(verdicts(&root), vec!["Written"]);
    assert_eq!(native.current().data["tls.next"], "pem-a");
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_swap_whose_reply_was_lost_is_settled_by_a_fresh_read_after_restart_and_never_sent_again()
{
    let (bound, native, root, store, reader) = journal().await;
    native.answers.lock().unwrap().push(Answer::Lost);
    let observed = native.current();
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .is_err(),
        "a lost reply is unknown, never Written"
    );
    assert!(kept(&root, "-completion.json").is_empty());
    drop(bound);
    // A restarted broker reopens the same protected root.
    let owner = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&root).unwrap().uid()
    };
    let reopened = FileBoundStore::open(&root, owner, store, reader)
        .unwrap()
        .with_tls_native(native.clone());
    let landed = native.current();
    assert_eq!(
        reopened
            .mutate_tls(&[("tls.current", "pem-a")], &landed)
            .await
            .unwrap(),
        WriteAt::Written
    );
    assert_eq!(
        native.swaps.load(Ordering::SeqCst),
        2,
        "the lost swap is settled by a read, never sent a second time"
    );
    assert_eq!(verdicts(&root), vec!["ObservedIntentState", "Written"]);
    assert_eq!(kept(&root, ".json").len(), 9);
    assert_eq!(reopened.settled_mutations().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_200_cut_short_is_never_read_as_written() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Cut);
    let observed = native.current();
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .is_err(),
        "status 200 with no error is not a whole reply (review ce0c9155 B3)"
    );
    assert!(kept(&root, "-completion.json").is_empty());
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
    assert_eq!(verdicts(&root), vec!["ObservedIntentState"]);
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
}

/// STOPPED BEFORE THE SEND, OR SENT AND NOT YET ARRIVED (backlog ea577ba0
/// F2): the Secret still stands at the version the swap was judged against, so
/// it may land any time. Moving the Secret off that version settles it, and
/// only then may another swap be sent.
#[tokio::test]
async fn a_swap_that_did_not_land_is_fenced_and_can_never_land_later() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Unsent);
    let observed = native.current();
    let late = [("tls.next".to_owned(), "pem-a".to_owned())];
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .is_err()
    );
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
    assert_eq!(verdicts(&root), vec!["Overtaken"]);
    assert_eq!(native.fences.load(Ordering::SeqCst), 1);
    assert!(native.current().data.is_empty(), "a fence writes no slot");
    // The delayed request arrives now, and the API server refuses it.
    let reply = native.compare_exchange(&observed, &late).await.unwrap();
    assert!(moved(&reply));
    assert!(native.current().data.is_empty());

    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-b")], &native.current())
            .await
            .unwrap(),
        WriteAt::Written
    );
    assert_eq!(native.current().data["tls.next"], "pem-b");
    assert_eq!(verdicts(&root), vec!["Overtaken", "Written"]);
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 2);
    assert_eq!(
        native.fences.load(Ordering::SeqCst),
        1,
        "settled once, never fenced again"
    );
}

/// While the fence cannot move the Secret, the swap stays unknown and no
/// other is sent. An outage keeps no read and spends none of the bound, so
/// the swap is settled as soon as the cluster answers again.
#[tokio::test]
async fn an_unknown_swap_blocks_until_the_cluster_answers_and_an_outage_spends_nothing() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Unsent);
    let observed = native.current();
    let swap = [("tls.next", "pem-a")];
    assert!(bound.mutate_tls(&swap, &observed).await.is_err());

    native.fence_refused.store(true, Ordering::SeqCst);
    assert!(bound.mutate_tls(&swap, &observed).await.is_err());
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
    assert!(kept(&root, "-completion.json").is_empty());

    let before = kept(&root, ".json").len();
    *native.read_status.lock().unwrap() = Some(503);
    for _ in 0..3 {
        assert!(bound.settled_mutations().await.is_err());
    }
    assert_eq!(kept(&root, ".json").len(), before);
    *native.read_status.lock().unwrap() = None;
    native.fence_refused.store(false, Ordering::SeqCst);
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
    assert_eq!(verdicts(&root), vec!["Overtaken"]);
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
}

/// A read that settles nothing is not kept, so no number of them stops the
/// one that does (review 421b8497 A1).
#[tokio::test]
async fn an_unknown_swap_keeps_only_the_read_that_settles_it() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Unsent);
    native.fence_refused.store(true, Ordering::SeqCst);
    let swap = [("tls.next", "pem-a")];
    assert!(bound.mutate_tls(&swap, &native.current()).await.is_err());
    let observations = || {
        let names = kept(&root, ".json");
        let named = |p: &&std::path::PathBuf| p.to_string_lossy().contains("-observation-");
        names.iter().filter(named).count()
    };
    for _ in 0..70 {
        assert!(bound.settled_mutations().await.is_err());
    }
    assert_eq!(observations(), 0);
    native.fence_refused.store(false, Ordering::SeqCst);
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
    assert_eq!(observations(), 1);
}

/// Date a kept record `seconds` into the past.
fn aged(path: &std::path::Path, seconds: i64) {
    let now = std::time::SystemTime::now();
    let by = std::time::Duration::from_secs(seconds.unsigned_abs());
    let written = if seconds < 0 { now + by } else { now - by };
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(written).unwrap();
}
/// Every file under the root whose bytes hold `key`, plain or in base64, in
/// the file's own text or in the base64 body of a kept reply.
fn holding(root: &std::path::Path, key: &str) -> usize {
    use base64::Engine;
    let base64 = base64::engine::general_purpose::STANDARD;
    let shapes = [key.to_owned(), base64.encode(key)];
    std::fs::read_dir(root)
        .unwrap()
        .filter(|entry| {
            let bytes = std::fs::read(entry.as_ref().unwrap().path()).unwrap_or_default();
            let body = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|record| base64.decode(record["body"].as_str()?).ok())
                .unwrap_or_default();
            [bytes, body].iter().any(|bytes| {
                let text = String::from_utf8_lossy(bytes);
                shapes.iter().any(|shape| text.contains(shape.as_str()))
            })
        })
        .count()
}
const DEAD: i64 = CERTIFICATE_SECONDS + 60;

/// THE DECISION (ea577ba0 F3, David 2026-12-24). A key goes once its swap's
/// outcome is recorded and its certificate has expired; the outcome stays,
/// and answers as it did.
#[tokio::test]
async fn a_settled_swaps_keys_go_once_their_certificates_have_expired() {
    let (bound, native, root, _, _) = journal().await;
    let swap = [("tls.next", "a-private-key")];
    let observed = native.current();
    bound.mutate_tls(&swap, &observed).await.unwrap();
    let before = bound.settled_mutations().await.unwrap();
    assert_eq!(
        holding(&root, "a-private-key"),
        2,
        "the intent and the reply"
    );

    // Any one that can hold a key and is still young keeps them all.
    let records = kept(&root, ".json");
    for path in &records {
        aged(path, DEAD);
    }
    let outcome = kept(&root, "-completion.json");
    let keyed: Vec<_> = records.iter().filter(|p| !outcome.contains(p)).collect();
    assert_eq!(keyed.len(), 3, "the read, the intent and the reply");
    for young in keyed {
        // Too new, and dated ahead of this clock: neither has an age to go by.
        for seconds in [CERTIFICATE_SECONDS - 60, -3600] {
            aged(young, seconds);
            bound.settled_mutations().await.unwrap();
            assert_eq!(kept(&root, ".json"), records, "{seconds}");
        }
        aged(young, DEAD);
    }

    assert!(bound.settled_mutations().await.unwrap() == before);
    assert_eq!(holding(&root, "a-private-key"), 0);
    assert_eq!(kept(&root, ".json").len(), 2, "its outcome and its hashes");
    assert_eq!(verdicts(&root), vec!["Written"]);
    // And again, now from what stayed.
    assert!(bound.settled_mutations().await.unwrap() == before);
    let next = [("tls.next", "another-key")];
    let landed = native.current();
    let said = bound.mutate_tls(&next, &landed).await.unwrap();
    assert_eq!(said, WriteAt::Written);
}

/// An unknown outcome keeps its key however old it is, and so does the pass
/// that settles it.
#[tokio::test]
async fn an_unknown_swap_keeps_its_key_past_the_expiry() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Unsent);
    native.fence_refused.store(true, Ordering::SeqCst);
    let swap = [("tls.next", "a-private-key")];
    assert!(bound.mutate_tls(&swap, &native.current()).await.is_err());
    for path in kept(&root, ".json") {
        aged(&path, DEAD);
    }
    assert!(bound.settled_mutations().await.is_err());
    assert_eq!(holding(&root, "a-private-key"), 1);
    assert!(kept(&root, "-retired.json").is_empty());
}

/// The read that settled an unknown swap holds the key as well, and goes.
#[tokio::test]
async fn the_read_that_settled_a_swap_goes_with_its_key() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Lost);
    let swap = [("tls.next", "a-private-key")];
    let _ = bound.mutate_tls(&swap, &native.current()).await;
    let before = bound.settled_mutations().await.unwrap();
    let observed = |path: &&std::path::PathBuf| path.to_string_lossy().contains("-observation-");
    assert_eq!(kept(&root, ".json").iter().filter(observed).count(), 1);
    for path in kept(&root, ".json") {
        aged(&path, DEAD);
    }
    assert!(bound.settled_mutations().await.unwrap() == before);
    assert_eq!(holding(&root, "a-private-key"), 0);
}

/// An attempt that kept only its read holds the slots' keys too. Nothing was
/// sent, so its outcome is known; it still counts to the journal's bound.
#[tokio::test]
async fn an_attempt_that_sent_nothing_keeps_no_expired_key() {
    let (bound, native, root, _, _) = journal().await;
    let stale = native.current();
    let first = [("tls.next", "a-private-key")];
    bound.mutate_tls(&first, &stale).await.unwrap();
    let second = [("tls.next", "another-key")];
    let said = bound.mutate_tls(&second, &stale).await.unwrap();
    assert_eq!(said, WriteAt::Moved);
    for path in kept(&root, ".json") {
        aged(&path, DEAD);
    }
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
    assert_eq!(holding(&root, "a-private-key"), 0);
    assert_eq!(kept(&root, "-retired.json").len(), 2);
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
}

/// A process that died between the record and the last removal: the next pass
/// removes the rest. A record that disagrees with its completion refuses, and
/// removes nothing.
#[tokio::test]
async fn a_removal_that_stopped_part_way_is_finished_and_a_damaged_one_refuses() {
    let (bound, native, root, _, _) = journal().await;
    let swap = [("tls.next", "a-private-key")];
    bound.mutate_tls(&swap, &native.current()).await.unwrap();
    let intent = kept(&root, "-intent.json").remove(0);
    let bytes = std::fs::read(&intent).unwrap();
    for path in kept(&root, ".json") {
        aged(&path, DEAD);
    }
    let before = bound.settled_mutations().await.unwrap();
    let put_back = || {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&intent, &bytes).unwrap();
        std::fs::set_permissions(&intent, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    put_back();
    assert!(bound.settled_mutations().await.unwrap() == before);
    assert!(!intent.exists());

    put_back();
    let completion = kept(&root, "-completion.json").remove(0);
    let whole = std::fs::read_to_string(&completion).unwrap();
    std::fs::write(&completion, whole.replace("Written", "Moved")).unwrap();
    assert!(bound.settled_mutations().await.is_err());
    assert!(intent.exists());
}

/// No key goes before the record that replaces it is kept: when that record
/// cannot be written, every key stays.
#[tokio::test]
async fn no_key_goes_before_the_record_without_it_is_kept() {
    let (bound, native, root, _, _) = journal().await;
    let swap = [("tls.next", "a-private-key")];
    bound.mutate_tls(&swap, &native.current()).await.unwrap();
    let reference = bound.settled_mutations().await.unwrap().remove(0);
    for path in kept(&root, ".json") {
        aged(&path, DEAD);
    }
    let records = kept(&root, ".json");
    let taken = root.join(format!(
        "tls-mutation-{}-retired.json",
        reference.invocation
    ));
    let retiring = bound.filesystem(move |root, owner| {
        let attempts = invocations(root)?;
        // Something already stands under the name, and nothing replaces it.
        std::fs::write(&taken, "").unwrap();
        retired::settled(root, owner, &reference, &attempts[&reference.invocation])
    });
    assert!(retiring.await.is_err());
    for record in records {
        assert!(record.exists(), "{}", record.display());
    }
}

/// A completion whose verdict was changed, and a Secret of another uid, are
/// each refused while the files that prove it are kept (review 421b8497 A3).
#[tokio::test]
async fn a_changed_verdict_and_another_secret_are_refused() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Lost);
    let swap = [("tls.next", "pem-a")];
    assert!(bound.mutate_tls(&swap, &native.current()).await.is_err());
    let own = native.current();
    native.secret.lock().unwrap().uid = uuid::Uuid::new_v4().to_string();
    assert!(bound.settled_mutations().await.is_err());
    assert!(kept(&root, "-completion.json").is_empty());
    *native.secret.lock().unwrap() = own;
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);

    let completion = kept(&root, "-completion.json").remove(0);
    let whole = std::fs::read_to_string(&completion).unwrap();
    let changed = whole.replace("ObservedIntentState", "Overtaken");
    std::fs::write(&completion, changed).unwrap();
    assert!(bound.settled_mutations().await.is_err());
}

/// A caller that stops waiting stops nothing: the swap it began goes on to
/// its verdict, and holds the journal until then.
#[tokio::test]
async fn a_caller_that_stops_waiting_leaves_no_swap_half_made() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Slow);
    let observed = native.current();
    let first = [("tls.next", "pem-a")];
    let waited = std::time::Duration::from_secs(5);
    tokio::select! {
        _ = bound.mutate_tls(&first, &observed) => panic!("answered before the cluster did"),
        () = async {
            while native.swaps.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        } => {}
    }
    // The next caller waits for it, then finds it settled and the Secret moved.
    let second = bound.mutate_tls(&[("tls.next", "pem-b")], &observed);
    let second = tokio::time::timeout(waited, second).await.unwrap();
    assert_eq!(second.unwrap(), WriteAt::Moved);
    assert_eq!(verdicts(&root), vec!["Written"]);
    assert_eq!(native.current().data["tls.next"], "pem-a");
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
}

/// Two writers at once: one swap at a time, so the second is judged against
/// what the first left and sends nothing.
#[tokio::test]
async fn two_writers_at_once_send_one_swap() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Slow);
    let observed = native.current();
    let (a, b) = ([("tls.next", "pem-a")], [("tls.next", "pem-b")]);
    let (a, b) = tokio::join!(
        bound.mutate_tls(&a, &observed),
        bound.mutate_tls(&b, &observed)
    );
    let mut said = [a.unwrap(), b.unwrap()].map(|at| at == WriteAt::Written);
    said.sort();
    assert_eq!(said, [false, true]);
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(kept(&root, "-intent.json").len(), 1);
}

const DYING: &str = "BOSS_TEST_JOURNAL_ROOT_FILE";
/// The process the next test kills. It dies writing its swap's intent, which
/// is larger than any file it may write.
#[tokio::test]
#[ignore = "run by a_process_killed_while_it_writes_a_record_leaves_no_torn_one"]
async fn dies_writing_an_intent() {
    let Some(told) = std::env::var_os(DYING) else {
        return;
    };
    let (bound, native, root, _, _) = journal().await;
    std::fs::write(told, root.to_str().unwrap()).unwrap();
    let large = "k".repeat(150_000);
    let _ = bound
        .mutate_tls(&[("tls.next", &large)], &native.current())
        .await;
    panic!("the limit did not stop it");
}

/// WHOLE OR ABSENT (backlog ea577ba0 F1). A record is never seen under its
/// own name in part: a torn intent refused every later swap for good, and no
/// read could settle it.
#[tokio::test]
async fn a_process_killed_while_it_writes_a_record_leaves_no_torn_one() {
    use std::os::unix::process::ExitStatusExt;
    let (bound, native, root, _, _) = journal().await;
    let told = root.join("told");
    // 128 blocks: at most 128 KiB, whatever this shell counts a block as.
    let died = std::process::Command::new("sh")
        .args(["-c", "ulimit -f 128; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["--ignored", "dies_writing_an_intent"])
        .env(DYING, &told)
        .output()
        .unwrap();
    assert!(died.status.signal().is_some(), "{died:?}");
    let dead = std::path::PathBuf::from(std::fs::read_to_string(&told).unwrap());
    for record in kept(&dead, "") {
        let bytes = std::fs::read(&record).unwrap();
        assert!(
            serde_json::from_slice::<Value>(&bytes).is_ok(),
            "a torn {}",
            record.display()
        );
    }
    assert!(kept(&dead, "-intent.json").is_empty());

    // The part it left is under a name the journal does not read, and one
    // beside a sound journal stops nothing.
    let part = std::fs::read_dir(&dead)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "staging"))
        .expect("the part is named as one");
    std::fs::copy(&part, root.join(part.file_name().unwrap())).unwrap();
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &native.current())
            .await
            .unwrap(),
        WriteAt::Written
    );
    // It could hold a key, and it is gone.
    assert!(!root.join(part.file_name().unwrap()).exists());
}

/// A record its own reader would refuse for its size is never written.
#[tokio::test]
async fn a_record_too_large_to_read_back_is_not_kept() {
    let (bound, native, root, _, _) = journal().await;
    let large = "k".repeat(LIMIT as usize);
    assert!(
        bound
            .mutate_tls(&[("tls.next", &large)], &native.current())
            .await
            .is_err()
    );
    assert!(kept(&root, "-intent.json").is_empty());
    assert_eq!(native.swaps.load(Ordering::SeqCst), 0);
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &native.current())
            .await
            .unwrap(),
        WriteAt::Written
    );
}

#[tokio::test]
async fn a_conflict_is_kept_as_moved_and_a_stale_observation_sends_nothing() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Conflict);
    let observed = native.current();
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .unwrap(),
        WriteAt::Moved
    );
    assert_eq!(verdicts(&root), vec!["Moved"]);
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .unwrap(),
        WriteAt::Moved,
        "a read that already moved past the observation sends nothing"
    );
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(kept(&root, "-intent.json").len(), 1);
    assert_eq!(bound.settled_mutations().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_failed_native_read_is_kept_before_it_is_interpreted_and_sends_nothing() {
    let (bound, native, root, _, _) = journal().await;
    *native.read_status.lock().unwrap() = Some(403);
    let observed = native.current();
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .is_err()
    );
    assert_eq!(native.swaps.load(Ordering::SeqCst), 0);
    assert!(kept(&root, "-intent.json").is_empty());
    let reads = kept(&root, ".json");
    assert_eq!(reads.len(), 1, "only the failed read is kept");
    let original: NativeReply = serde_json::from_slice(&std::fs::read(&reads[0]).unwrap()).unwrap();
    assert_eq!(original.status, Some(403));
    assert_eq!(original.body, vec![0, 255, 1]);
    assert!(
        original
            .headers
            .iter()
            .any(|(name, value)| name == "x-original" && value == b"whole")
    );
    *native.read_status.lock().unwrap() = None;
    assert_eq!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .unwrap(),
        WriteAt::Written,
        "an attempt that kept only its read sent nothing, so it blocks nothing"
    );
}

#[tokio::test]
async fn a_damaged_journal_record_refuses_with_the_fixed_text_and_sends_nothing() {
    let (bound, native, root, _, _) = journal().await;
    let observed = native.current();
    bound
        .mutate_tls(&[("tls.next", "pem-a")], &observed)
        .await
        .unwrap();
    let completion = kept(&root, "-completion.json").remove(0);
    // A wrong type under a known key: serde's own refusal quotes the value
    // it found (review ce0c9155 B4).
    std::fs::write(
        &completion,
        br#"{"schema":"tls.next=a-private-value","invocation":"x"}"#,
    )
    .unwrap();
    let refused = bound.settled_mutations().await.err().unwrap();
    assert_eq!(refused.to_string(), Refused.to_string());
    assert!(!refused.to_string().contains("a-private-value"));
    assert!(
        bound
            .mutate_tls(&[("tls.current", "pem-a")], &native.current())
            .await
            .is_err()
    );
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_swap_the_cluster_could_not_take_is_refused_before_anything_is_kept() {
    let (bound, native, root, _, _) = journal().await;
    let observed = native.current();
    let mut zero = observed.clone();
    zero.version = "00".into();
    for (entries, observed) in [
        (vec![("tls.other", "x")], &observed),
        (vec![("tls.next", "a"), ("tls.next", "b")], &observed),
        (Vec::new(), &observed),
        (vec![("tls.next", "a")], &zero),
    ] {
        assert!(bound.mutate_tls(&entries, observed).await.is_err());
    }
    assert!(kept(&root, ".json").is_empty());
    assert_eq!(native.reads.load(Ordering::SeqCst), 0);
    assert_eq!(native.swaps.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_journal_refuses_at_its_bound_before_it_reads_or_sends() {
    use std::os::unix::fs::PermissionsExt;
    let (bound, native, root, _, _) = journal().await;
    for _ in 0..MAX_MUTATIONS {
        let path = root.join(format!("tls-native-read-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &native.current())
            .await
            .is_err()
    );
    assert_eq!(native.reads.load(Ordering::SeqCst), 0);
    assert_eq!(native.swaps.load(Ordering::SeqCst), 0);
    assert_eq!(kept(&root, ".json").len(), MAX_MUTATIONS);
}
