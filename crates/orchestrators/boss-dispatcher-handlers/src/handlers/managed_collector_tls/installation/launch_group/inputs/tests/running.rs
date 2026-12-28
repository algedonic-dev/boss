//! A group looked at through the broker's native reader (68e53553 S4). The
//! group, its files and its admissions are the real ones of records.rs; a
//! fake cluster answers the reads, and shares one log with the metadata port
//! so a test can say which came first.
use super::super::records::{Publish, Unrecorded};
use super::super::running::Unobserved;
use super::records::{JOB, Running, value};
use super::reservation::contents;
use super::*;
use crate::handlers::managed_collector_tls::observer::{NativeReads, NativeReply, Target};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// The cluster's answers, one body for each object, changed before the read
/// a case names. Every read is logged by the target it asked for.
struct Answers {
    job: Value,
    pods: Value,
    workspace: Value,
    log: Arc<Mutex<Vec<String>>>,
    change: Change,
}
/// Alters the reply to one read, told how many reads came before it.
type Change = Box<dyn Fn(usize, &mut NativeReply) + Send + Sync>;

impl Answers {
    /// The group running, as this cluster lists it: an item of the list
    /// carries no type of its own.
    fn running(
        running: &Running,
        change: impl Fn(usize, &mut NativeReply) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let round = running.observed().first;
        let mut pods = round.pods;
        let item = pods["items"][0].as_object_mut().unwrap();
        item.remove("apiVersion").unwrap();
        item.remove("kind").unwrap();
        Arc::new(Self {
            job: round.job,
            pods,
            workspace: round.workspace,
            log: Arc::default(),
            change: Box::new(change),
        })
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}
#[async_trait]
impl NativeReads for Answers {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let (word, body) = match &target {
            Target::ComputeJob(name) => (format!("job {name}"), &self.job),
            Target::ComputePods(job) => (format!("pods {job}"), &self.pods),
            Target::Workspace(name) => (format!("workspace {name}"), &self.workspace),
            _ => return Err(Refused),
        };
        let before = {
            let mut log = self.log.lock().unwrap();
            log.push(word);
            log.len() - 1
        };
        let mut reply = NativeReply {
            target,
            status: Some(200),
            headers: vec![("audit-id".into(), before.to_string().into_bytes())],
            body: serde_json::to_vec(body).unwrap(),
            error: None,
        };
        (self.change)(before, &mut reply);
        Ok(reply)
    }
}
/// The admission's own reads, in the same log.
struct Logged(Arc<Metadata>, Arc<Mutex<Vec<String>>>);
#[async_trait]
impl crate::launch_metadata::Metadata for Logged {
    async fn run(&self, id: uuid::Uuid) -> Result<Value, CacheError> {
        self.1.lock().unwrap().push("admission".into());
        self.0.run(id).await
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        self.0.credential(id).await
    }
    async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError> {
        self.0.native(resource, name).await
    }
}

/// Change one word of the JSON a reply carries.
fn word(reply: &mut NativeReply, pointer: &str, changed: Value) {
    let mut body: Value = serde_json::from_slice(&reply.body).unwrap();
    *body.pointer_mut(pointer).unwrap() = changed;
    reply.body = serde_json::to_vec(&body).unwrap();
}
fn is_pods(reply: &NativeReply) -> bool {
    matches!(reply.target, Target::ComputePods(_))
}

impl Running {
    async fn look(&self, native: Arc<Answers>) -> Result<scope::Record, Unobserved> {
        self.look_at(native, 0).await
    }
    async fn look_at(&self, native: Arc<Answers>, now: i64) -> Result<scope::Record, Unobserved> {
        let metadata = Arc::new(Logged(self.launch.metadata.clone(), native.log.clone()));
        let group = self.group.clone();
        group
            .record_running(native, signed(&self.launch.caller), metadata, move || now)
            .await
    }
    /// Every file kept since `before`.
    fn since(&self, before: &BTreeMap<String, String>) -> Vec<String> {
        contents(&self.launch.root)
            .into_iter()
            .filter(|(name, digest)| before.get(name) != Some(digest))
            .map(|(name, _)| name)
            .collect()
    }
}

#[tokio::test]
async fn a_group_is_seen_running_twice_and_then_admitted() {
    let running = Running::new().await;
    let before = contents(&running.launch.root);
    let native = Answers::running(&running, |_, _| ());
    let record = running.look(native.clone()).await.unwrap();

    let run = running.launch.request.run;
    let round = [
        format!("job agent-run-{run}"),
        format!("pods {JOB}"),
        format!("workspace agent-evidence-{run}"),
    ];
    let reads = native.log();
    assert_eq!(reads[..3], round);
    assert_eq!(reads[3..6], round);
    // The admission reads the run twice itself, and never before the last
    // look at the cluster.
    assert_eq!(reads[6..], ["admission", "admission"]);

    // The record is of the Pod the cluster listed, given its list's type,
    // and it is the one the group's reader answers.
    let observation = running.observed();
    assert_eq!(
        value(&record)["original_pod"],
        observation.first.pods["items"][0]
    );
    let kept = running.group.record().await.unwrap().unwrap();
    assert_eq!(value(&kept), value(&record));
    let written = running.since(&before);
    assert_eq!(written.len(), 3, "{written:?}");
    assert!(written.contains(&running.file()));
    assert!(written.contains(&running.observation(&observation)));

    // Asked again, the kept record answers and only an admission is added.
    let before = contents(&running.launch.root);
    let again = running.look(Answers::running(&running, |_, _| ())).await;
    assert_eq!(value(&again.unwrap()), value(&record));
    let written = running.since(&before);
    assert_eq!(written.len(), 1, "{written:?}");
    assert!(written[0].starts_with("launch-admission-"));
}

/// Waiting is not a refusal: it is answered after one look at the Job and
/// its Pods, and leaves the store exactly as it was, however often it is
/// asked.
#[tokio::test]
async fn a_job_waiting_for_its_pod_writes_nothing() {
    let running = Running::new().await;
    let before = contents(&running.launch.root);
    let none = Answers::running(&running, |_, reply| {
        if is_pods(reply) {
            word(reply, "/items", json!([]));
        }
    });
    let pending = Answers::running(&running, |_, reply| {
        if is_pods(reply) {
            word(reply, "/items/0/status", json!({"phase":"Pending"}));
        }
    });
    for native in [none, pending] {
        for looks in 1..=2 {
            let answered = running.look(native.clone()).await;
            assert_eq!(answered.err(), Some(Unobserved::Waiting));
            assert_eq!(native.log().len(), looks * 2);
        }
    }
    assert_eq!(contents(&running.launch.root), before);
}

/// Whatever the cluster answered that is not this group running is kept as
/// it came, up to the reply that decided it, and no admission is spent.
#[tokio::test]
async fn a_refused_look_keeps_what_the_cluster_answered() {
    let cases: [(&str, usize, &str, fn(&mut NativeReply)); 9] = [
        ("no right to list Pods", 2, "unread", |reply| {
            reply.status = Some(403);
        }),
        ("a reply cut short", 1, "unread", |reply| {
            reply.body.truncate(20);
        }),
        ("a transport that failed", 3, "unread", |reply| {
            (reply.status, reply.error) = (None, Some("timed out".into()));
            reply.body.clear();
        }),
        ("a list of more Pods than it holds", 2, "judged", |reply| {
            word(
                reply,
                "/metadata",
                json!({"resourceVersion":"7","continue":"more"}),
            );
        }),
        ("a Job made again under the name", 1, "judged", |reply| {
            word(reply, "/metadata/uid", json!(uuid::Uuid::from_u128(78)));
        }),
        ("a Pod that ended", 2, "judged", |reply| {
            word(reply, "/items/0/status/phase", json!("Succeeded"));
        }),
        ("a container started again", 5, "judged", |reply| {
            word(
                reply,
                "/items/0/status/containerStatuses/0/containerID",
                json!("containerd://two"),
            );
        }),
        ("a Pod gone by the second round", 5, "judged", |reply| {
            word(reply, "/items", json!([]));
        }),
        (
            "a workspace replaced between the rounds",
            6,
            "judged",
            |reply| {
                word(reply, "/metadata/uid", json!(uuid::Uuid::from_u128(79)));
            },
        ),
    ];
    for (what, nth, class, change) in cases {
        let running = Running::new().await;
        let before = contents(&running.launch.root);
        let native = Answers::running(&running, move |before, reply| {
            if before + 1 == nth {
                change(reply);
            }
        });
        let answered = running.look(native.clone()).await;
        let name = format!(
            "launch-refused-{}-{class}-0.private",
            running.launch.request.run
        );
        assert_eq!(
            answered.err(),
            Some(Unobserved::Refused(Unretained::Kept(name.clone()))),
            "{what}"
        );
        assert_eq!(
            running.since(&before),
            std::slice::from_ref(&name),
            "{what}"
        );
        assert!(!native.log().contains(&"admission".to_owned()), "{what}");

        let kept = std::fs::read(running.launch.root.join(&name)).unwrap();
        let kept: Value = serde_json::from_slice(&kept).unwrap();
        assert_eq!(
            kept["group_sha256"],
            crate::launch_controller::hash(&running.group.original),
            "{what}"
        );
        let replies: Vec<NativeReply> = serde_json::from_value(kept["replies"].clone()).unwrap();
        // The headers say which reads these are: all of them, in order.
        let order: Vec<Vec<u8>> = replies
            .iter()
            .map(|reply| reply.headers[0].1.clone())
            .collect();
        let expected: Vec<Vec<u8>> = (0..native.log().len())
            .map(|n| n.to_string().into_bytes())
            .collect();
        assert_eq!(order, expected, "{what}");
        assert!(replies.len() >= nth, "{what}");

        // The same group, answered whole, still gets its first record.
        assert!(
            running
                .look(Answers::running(&running, |_, _| ()))
                .await
                .is_ok(),
            "{what}"
        );
    }
}

/// A caller that looks again and again cannot fill the store: a run keeps
/// four refusals of each kind, one that failed to read never takes the place
/// of one that was judged, and the same answer is kept once.
#[tokio::test]
async fn a_run_keeps_a_bounded_number_of_refusals() {
    let running = Running::new().await;
    let run = running.launch.request.run;
    let refused = |class: &'static str, look: usize| {
        Answers::running(&running, move |_, reply| {
            reply.headers = vec![("audit-id".into(), look.to_string().into_bytes())];
            match class {
                "unread" => reply.status = Some(503),
                _ if is_pods(reply) => (),
                _ => word(reply, "/metadata/namespace", json!("another")),
            }
        })
    };
    let before = contents(&running.launch.root);
    for class in ["unread", "judged"] {
        for look in 0..6 {
            let left = if look < 4 {
                Unretained::Kept(format!("launch-refused-{run}-{class}-{look}.private"))
            } else {
                Unretained::Nothing
            };
            let answered = running.look(refused(class, look)).await;
            assert_eq!(
                answered.err(),
                Some(Unobserved::Refused(left)),
                "{class} {look}"
            );
        }
        // The very answer kept third is named again where it is.
        let name = format!("launch-refused-{run}-{class}-2.private");
        let answered = running.look(refused(class, 2)).await;
        assert_eq!(
            answered.err(),
            Some(Unobserved::Refused(Unretained::Kept(name)))
        );
    }
    assert_eq!(running.since(&before).len(), 8);
    assert!(
        running
            .look(Answers::running(&running, |_, _| ()))
            .await
            .is_ok()
    );
}

/// The answer names what the write left and nothing it did not: a name it
/// calls kept has been read back whole (review e7385b4d F1). A part a failed
/// write leaves takes its place among the four, so a disk that fails every
/// write cannot fill the store either.
#[tokio::test]
async fn a_refusal_names_only_what_its_write_left() {
    let running = Running::new().await;
    let run = running.launch.request.run;
    let slot = |n: usize| format!("launch-refused-{run}-judged-{n}");
    let keep = async |look: u16, publish: Publish| {
        let reply = NativeReply {
            target: Target::ComputePods(JOB.to_string()),
            status: Some(look),
            headers: Vec::new(),
            body: b"a refused look".to_vec(),
            error: None,
        };
        let launched = running.group.launched().await.unwrap();
        running
            .group
            .keep_refused_with(launched, "judged", vec![reply], publish)
            .await
    };
    let nothing: Publish = |_, _, _, _, _| Err(Unpublished::Nothing);
    // The write stops after a prefix.
    let part: Publish = |root, staging, name, bytes, uid| {
        publish_new_with(root, staging, name, bytes, uid, |file, bytes| {
            file.write_all(&bytes[..9])?;
            Err(std::io::Error::other("the disk is full"))
        })
    };
    let unsynced: Publish = |root, staging, name, bytes, uid| {
        publish_new(root, staging, name, bytes, uid)?;
        Err(Unpublished::Unconfirmed)
    };
    // It says it is done, and what is there is not what was handed to it.
    let another: Publish =
        |root, staging, name, bytes, uid| publish_new(root, staging, name, &bytes[..9], uid);

    let empty = contents(&running.launch.root);
    assert_eq!(keep(1, nothing).await, Unretained::Nothing);
    assert_eq!(contents(&running.launch.root), empty);

    let name = format!("{}.staging", slot(0));
    assert_eq!(keep(1, part).await, Unretained::Staging(name.clone()));
    assert_eq!(running.since(&empty), [name]);

    let name = format!("{}.private", slot(1));
    assert_eq!(
        keep(1, unsynced).await,
        Unretained::Unconfirmed(name.clone())
    );
    // The same look again finds it whole, and syncs it before it is kept.
    let before = contents(&running.launch.root);
    assert_eq!(keep(1, nothing).await, Unretained::Kept(name));
    assert_eq!(contents(&running.launch.root), before);

    let name = format!("{}.private", slot(2));
    assert_eq!(keep(2, another).await, Unretained::Unconfirmed(name));

    // One place is left of the four, and after it none, however often the
    // write fails.
    let name = format!("{}.staging", slot(3));
    assert_eq!(keep(3, part).await, Unretained::Staging(name));
    let full = contents(&running.launch.root);
    for look in 4..7 {
        assert_eq!(keep(look, part).await, Unretained::Nothing);
        assert_eq!(keep(look, publish_new).await, Unretained::Nothing);
    }
    assert_eq!(contents(&running.launch.root), full);
    assert_eq!(running.since(&empty).len(), 4);
}

/// An admission refused after the group was seen running is kept as every
/// admission is, and no record is made. A group whose Job was never answered
/// has nothing to look for.
#[tokio::test]
async fn no_record_without_an_admission_or_a_created_job() {
    let running = Running::new().await;
    let native = Answers::running(&running, |_, _| ());
    let expired = running.launch.caller.expires_at;
    let answered = running.look_at(native.clone(), expired).await.err();
    let Some(Unobserved::Unadmitted(Unretained::Kept(name))) = &answered else {
        panic!("{answered:?}");
    };
    assert!(running.launch.root.join(name).exists());
    assert_eq!(native.log().len(), 6);
    assert!(running.kept().is_empty());

    let running = Running::reserved().await;
    let before = contents(&running.launch.root);
    let native = Answers::running(&running, |_, _| ());
    assert_eq!(
        running.look(native.clone()).await.err(),
        Some(Unobserved::Nothing)
    );
    assert!(native.log().is_empty());
    assert_eq!(contents(&running.launch.root), before);
}

/// The proof expires while the record is being judged: the admission stood,
/// the record does not, and the answer says which of them refused.
#[tokio::test]
async fn a_proof_that_expires_after_its_admission_keeps_no_record() {
    let running = Running::new().await;
    let expired = running.launch.caller.expires_at;
    let reads = Arc::new(Mutex::new(0));
    // The admission samples the clock twice; the record's judgement is next.
    let clock = move || {
        let mut reads = reads.lock().unwrap();
        *reads += 1;
        if *reads > 2 { expired } else { 0 }
    };
    let answered = running
        .group
        .clone()
        .record_running(
            Answers::running(&running, |_, _| ()),
            signed(&running.launch.caller),
            running.launch.metadata.clone(),
            clock,
        )
        .await;
    assert_eq!(
        answered.err(),
        Some(Unobserved::Unrecorded(Unrecorded::Nothing))
    );
    assert!(running.kept().is_empty());
}

/// A caller that stops waiting at its first poll still leaves the record.
#[tokio::test]
async fn a_look_outlives_the_caller_that_stops_waiting() {
    let running = Running::new().await;
    {
        let mut waiting = Box::pin(running.look(Answers::running(&running, |_, _| ())));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
    }
    let kept = async {
        while running.group.record().await.unwrap().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), kept)
        .await
        .expect("the record was kept");
}
