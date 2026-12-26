//! The TLS Secret swap journal's tests (68e53553 S4). The saved ref at
//! 4409719770 drove the journal only through the lifecycle and the custody
//! handoff, neither of which is on main yet, so these drive it directly with
//! a native port whose every answer the test chooses.
use super::super::super::observer::NativeReads;
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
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
}

struct Native {
    root: std::path::PathBuf,
    secret: Mutex<SecretData>,
    answers: Mutex<Vec<Answer>>,
    read_status: Mutex<Option<u16>>,
    reads: AtomicUsize,
    swaps: AtomicUsize,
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

#[tokio::test]
async fn an_unknown_swap_that_did_not_land_stays_unknown_and_blocks_every_later_swap() {
    let (bound, native, root, _, _) = journal().await;
    native.answers.lock().unwrap().push(Answer::Unsent);
    let observed = native.current();
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-a")], &observed)
            .await
            .is_err()
    );
    assert!(bound.settled_mutations().await.is_err());
    assert!(
        bound
            .mutate_tls(&[("tls.next", "pem-b")], &observed)
            .await
            .is_err(),
        "an unknown outcome is never permission to send again"
    );
    assert_eq!(native.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(kept(&root, "-intent.json").len(), 1);
    assert!(kept(&root, "-completion.json").is_empty());
    assert!(native.current().data.is_empty());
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
