//! The stop proof's capture: the original writer's Job and Pod read as the
//! cluster answered them and kept whole under the held installation before
//! anyone judges them (68e53553 S4). Ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770 (collection.rs
//! broker_retains_original_terminal_proof_before_retirement and
//! terminal_capture_keeps_custody_and_originals_after_its_waiter_is_cancelled),
//! onto main's reader, which holds its installation's serving owner.
use super::*;
use crate::handlers::managed_collector_tls::tests::installed_records;

/// Answers every read as the complete HTTP response a cluster sends, the only
/// original a stop proof accepts (review 56999fb4 F1): a 200 carrying the
/// object, or a 404 when the object is gone. `observe` is overridden, as the
/// real reader does, because the default wraps only the judged value
/// (review 4aca1959 F2).
pub(super) struct Http<M>(pub(super) M);
#[async_trait::async_trait]
impl<M: scope::Metadata> scope::Metadata for Http<M> {
    async fn run(&self, run: uuid::Uuid) -> Result<Value, CacheError> {
        self.0.run(run).await
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        self.0.credential(id).await
    }
    async fn native(&self, resource: scope::Resource, name: &str) -> Result<Value, CacheError> {
        self.0.native(resource, name).await
    }
    async fn observe(&self, query: scope::Query) -> scope::Observation {
        use base64::Engine;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let result = match &query {
            scope::Query::Run(run) => self.0.run(*run).await,
            scope::Query::Credential(id) => self.0.credential(id).await,
            scope::Query::Native(resource, name) => self.0.native(*resource, name).await,
        };
        let (status, body) = match &result {
            Ok(value) => (200, serde_json::to_vec(value).unwrap()),
            Err(_) => (404, br#"{"kind":"Status","code":404}"#.to_vec()),
        };
        scope::Observation {
            original: json!({"kind":"http","status":status,"complete":true,"error":null,
                "headers":[{"name":"content-type","value_base64":encode(b"application/json")}],
                "body_base64":encode(&body)}),
            result,
        }
    }
}

/// The original writer's Job and Pod as they read once it has stopped.
pub(super) fn stopped(record: &scope::Record) -> (Value, Value) {
    let mut job = record.original_job.clone();
    job["status"] =
        json!({"active":0,"succeeded":1,"conditions":[{"type":"Complete","status":"True"}]});
    let mut pod = record.original_pod.clone();
    pod["status"]["phase"] = json!("Succeeded");
    pod["status"]["containerStatuses"][0]["ready"] = json!(false);
    let container = &record.original_pod["status"]["containerStatuses"][0];
    pod["status"]["containerStatuses"][0]["state"] = json!({"terminated":{
        "containerID":container["containerID"],
        "startedAt":container["state"]["running"]["startedAt"],
        "finishedAt":"2026-12-25T18:00:00Z","exitCode":0}});
    (job, pod)
}

fn entries(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut entries = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[tokio::test]
async fn broker_retains_original_terminal_proof_before_retirement() {
    use std::os::unix::fs::MetadataExt;
    let (record, plan, _, _, mut metadata) = fixture();
    let (job, pod) = stopped(&record);
    let job_name = job["metadata"]["name"].as_str().unwrap().to_owned();
    let pod_name = pod["metadata"]["name"].as_str().unwrap().to_owned();
    metadata.objects.extend([
        (scope::Resource::Job, job_name.clone(), job.clone()),
        (scope::Resource::Pod, pod_name, pod.clone()),
    ]);
    let (_bound, records, directory) = installed_records("birth:terminal-originals").await;
    assert!(entries(&directory).is_empty());

    let proof = records
        .capture_stop(&record, plan.nonce, Arc::new(Http(metadata.clone())))
        .await
        .unwrap();
    proof.validate(&record, plan.nonce).unwrap();
    let first = entries(&directory);
    assert_eq!(first.len(), 1);
    let retained: Value = serde_json::from_slice(&std::fs::read(&first[0]).unwrap()).unwrap();
    assert_eq!(retained["job"]["result"]["Ok"], job);
    assert_eq!(retained["pod"]["result"]["Ok"], pod);
    assert_eq!(retained["job"]["original"]["kind"], "http");
    assert_eq!(serde_json::to_value(&proof).unwrap(), retained);
    assert_eq!(std::fs::metadata(&first[0]).unwrap().mode() & 0o777, 0o600);

    // A nil nonce, or a record that is not a protected launch record, is
    // refused before anything is read or kept.
    assert_eq!(
        records
            .capture_stop(&record, uuid::Uuid::nil(), Arc::new(Http(metadata.clone())))
            .await
            .err(),
        Some(CacheError::InvalidBinding)
    );
    let mut unprotected = record.clone();
    unprotected.controller_pod_uid = uuid::Uuid::nil();
    assert!(
        records
            .capture_stop(&unprotected, plan.nonce, Arc::new(Http(metadata.clone())))
            .await
            .is_err()
    );
    assert_eq!(entries(&directory), first);

    // A failed read is kept whole before the capture refuses: the proof is
    // done, then judged, never judged instead of kept.
    let valid = metadata.clone();
    metadata
        .objects
        .retain(|(resource, name, _)| !(*resource == scope::Resource::Job && *name == job_name));
    assert!(
        records
            .capture_stop(&record, plan.nonce, Arc::new(Http(metadata)))
            .await
            .is_err()
    );
    let failed = entries(&directory)
        .into_iter()
        .filter(|path| *path != first[0])
        .collect::<Vec<_>>();
    assert_eq!(
        failed.len(),
        1,
        "a failed native original is kept privately before the refusal"
    );
    let failure: Value = serde_json::from_slice(&std::fs::read(&failed[0]).unwrap()).unwrap();
    assert_eq!(failure["job"]["result"]["Err"], json!("Unavailable"));
    assert_eq!(failure["job"]["original"]["status"], 404);
    assert_eq!(failure["pod"]["result"]["Ok"], pod);

    // The proof goes into the directory the held installation handed back,
    // never into one put at its path during the capture: that is where the
    // launch records it was captured for are read from too.
    struct MovesDirectory {
        inner: Http<Metadata>,
        directory: std::path::PathBuf,
        moved: std::path::PathBuf,
        done: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl scope::Metadata for MovesDirectory {
        async fn run(&self, run: uuid::Uuid) -> Result<Value, CacheError> {
            self.inner.run(run).await
        }
        async fn credential(&self, id: &str) -> Result<Value, CacheError> {
            self.inner.credential(id).await
        }
        async fn native(&self, r: scope::Resource, n: &str) -> Result<Value, CacheError> {
            self.inner.native(r, n).await
        }
        async fn observe(&self, query: scope::Query) -> scope::Observation {
            use std::os::unix::fs::PermissionsExt;
            if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::fs::rename(&self.directory, &self.moved).unwrap();
                // mode-bits-ok: same-owner replacement fixture, never an executable.
                std::fs::create_dir(&self.directory).unwrap();
                // mode-bits-ok: same-owner replacement fixture, never an executable.
                std::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            self.inner.observe(query).await
        }
    }
    let moved = directory.with_file_name("moved-managed-metadata");
    let moves = MovesDirectory {
        inner: Http(valid),
        directory: directory.clone(),
        moved: moved.clone(),
        done: std::sync::atomic::AtomicBool::new(false),
    };
    records
        .capture_stop(&record, plan.nonce, Arc::new(moves))
        .await
        .unwrap();
    assert!(
        entries(&directory).is_empty(),
        "a directory put at the path during the capture received the proof"
    );
    assert_eq!(entries(&moved).len(), 3);
}

#[tokio::test]
async fn terminal_capture_keeps_custody_and_originals_after_its_waiter_is_cancelled() {
    let (record, plan, _, _, mut metadata) = fixture();
    let (job, pod) = stopped(&record);
    let pod_name = pod["metadata"]["name"].as_str().unwrap().to_owned();
    metadata.objects.extend([
        (
            scope::Resource::Job,
            job["metadata"]["name"].as_str().unwrap().into(),
            job,
        ),
        (scope::Resource::Pod, pod_name.clone(), pod),
    ]);
    /// Holds the Pod's read open until the test releases it, after the Job's
    /// original has already been received.
    struct PausesPod {
        inner: Http<Metadata>,
        name: String,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl scope::Metadata for PausesPod {
        async fn run(&self, run: uuid::Uuid) -> Result<Value, CacheError> {
            self.inner.run(run).await
        }
        async fn credential(&self, id: &str) -> Result<Value, CacheError> {
            self.inner.credential(id).await
        }
        async fn native(&self, r: scope::Resource, n: &str) -> Result<Value, CacheError> {
            self.inner.native(r, n).await
        }
        async fn observe(&self, query: scope::Query) -> scope::Observation {
            if matches!(&query, scope::Query::Native(scope::Resource::Pod, name) if *name == self.name)
            {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.observe(query).await
        }
    }
    let metadata = Arc::new(PausesPod {
        inner: Http(metadata),
        name: pod_name,
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let (bound, records, directory) = installed_records("birth:terminal-owned-capture").await;
    let source = metadata.clone();
    let nonce = plan.nonce;
    let waiter = tokio::spawn(async move { records.capture_stop(&record, nonce, source).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        metadata.entered.notified(),
    )
    .await
    .unwrap();
    waiter.abort();
    match waiter.await {
        Err(error) => assert!(error.is_cancelled()),
        Ok(_) => panic!("the capture's waiter completed before its native response"),
    };
    // The waiter and its reader are gone; the capture is not.
    assert!(
        bound.serving_owner().await.is_err(),
        "a dropped waiter freed the installation while its capture was still running"
    );
    metadata.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while bound.serving_owner().await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        entries(&directory).len(),
        1,
        "the owned capture keeps the whole original after its caller disappears"
    );
}
