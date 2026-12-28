//! The first running record of a launch group (68e53553 S4). The group is a
//! reserved one (reservation.rs) whose two creates a fake cluster answered;
//! every file is a real one in a real protected root.
use super::super::super::tests::group_authority;
use super::super::records::{Observation, Round, Unrecorded};
use super::reservation::{Reserving, contents};
use super::*;
use boss_jobs::credentials::generation::GenerationAuthority;

pub(super) const JOB: &str = "00000000-0000-4000-8000-0000000000a1";
const WORKSPACE: &str = "00000000-0000-4000-8000-0000000000a2";

/// Answers each create with the object asked for, as a cluster creates it.
pub(super) struct Cluster;
#[async_trait]
impl NativeCreate for Cluster {
    async fn create(
        &self,
        object: Object,
        run: uuid::Uuid,
        request: Value,
    ) -> Result<NativeOriginal, Refused> {
        let target = object.target(&request, run)?;
        Ok(NativeOriginal {
            request: serde_json::to_vec(&request).unwrap(),
            reply: super::super::super::super::super::observer::NativeReply {
                target,
                status: Some(201),
                headers: Vec::new(),
                body: serde_json::to_vec(&native(object, request)).unwrap(),
                error: None,
            },
        })
    }
}
fn native(object: Object, mut request: Value) -> Value {
    request["metadata"]["uid"] = match object {
        Object::Workspace => json!(WORKSPACE),
        Object::Job => json!(JOB),
    };
    request["metadata"]["resourceVersion"] = json!("1");
    request
}

pub(super) struct Running {
    pub(super) launch: Reserving,
    pub(super) authority: Arc<dyn GenerationAuthority>,
    pub(super) group: Arc<Group>,
}
impl Running {
    pub(super) async fn new() -> Self {
        Self::reserved().await.created().await
    }
    /// The same group with both its creates answered.
    pub(super) async fn created(self) -> Self {
        for object in [Object::Workspace, Object::Job] {
            let sent = self.group.clone().perform(object, Arc::new(Cluster));
            assert!(sent.await.is_ok());
        }
        self
    }
    /// A group with nothing sent.
    pub(super) async fn reserved() -> Self {
        let mut launch = Reserving::new().await;
        let authority = group_authority(&launch.store).await;
        let retained = launch.admitted().await;
        let group = launch.reserve(retained, authority.clone()).await;
        Self {
            launch,
            authority,
            group: Arc::new(group.ok().unwrap()),
        }
    }
    pub(super) fn observed(&self) -> Observation {
        let original: Value = serde_json::from_slice(&self.group.original).unwrap();
        let creates = &original["intent"]["creates"];
        let job = native(Object::Job, creates["job"].clone());
        let template = &job["spec"]["template"];
        let pods = json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"7"},
            "items":[{"apiVersion":"v1","kind":"Pod","metadata":{"namespace":"boss-dev",
                "name":"agent-pod","uid":"agent-pod-uid","resourceVersion":"6",
                "labels":template["metadata"]["labels"],
                "ownerReferences":[{"apiVersion":"batch/v1","kind":"Job",
                    "name":job["metadata"]["name"],"uid":JOB,"controller":true}]},
                "spec":template["spec"],
                "status":{"phase":"Running","containerStatuses":[{"name":"agent",
                    "containerID":"containerd://one","restartCount":0,"ready":true,
                    "state":{"running":{"startedAt":"2026-12-25T10:00:00Z"}}}]}}]});
        let round = Round {
            workspace: native(Object::Workspace, creates["workspace"].clone()),
            job,
            pods,
        };
        Observation {
            first: round.clone(),
            last: round,
        }
    }
    /// The same group observed with one word of both reads changed.
    pub(super) fn observed_with(&self, pointer: &str, value: Value) -> Observation {
        let mut observation = self.observed();
        for round in [&mut observation.first, &mut observation.last] {
            *round.pods.pointer_mut(pointer).unwrap() = value.clone();
        }
        observation
    }
    pub(super) async fn keep(&self, observation: Observation) -> Result<scope::Record, Unrecorded> {
        let admitted = self.launch.admitted().await;
        let group = self.group.clone();
        group.keep_record(admitted, observation, || 0).await
    }
    pub(super) fn file(&self) -> String {
        format!("launch-record-{}.private", self.launch.request.run)
    }
    pub(super) fn observation(&self, observation: &Observation) -> String {
        format!(
            "launch-observation-{}-{}.private",
            self.launch.request.run,
            crate::launch_controller::hash(&serde_json::to_vec(observation).unwrap())
        )
    }
    /// The records and observations kept, by name and digest. Admissions are
    /// left out: every call keeps its own.
    pub(super) fn kept(&self) -> std::collections::BTreeMap<String, String> {
        let mut files = contents(&self.launch.root);
        files.retain(|name, _| {
            name.starts_with("launch-record-") || name.starts_with("launch-observation-")
        });
        files
    }
}
pub(super) fn value(record: &scope::Record) -> Value {
    serde_json::to_value(record).unwrap()
}

#[tokio::test]
async fn a_running_group_keeps_one_record_made_from_its_own_originals() {
    let running = Running::new().await;
    assert!(running.group.record().await.unwrap().is_none());
    let observation = running.observed();
    let record = running.keep(observation.clone()).await.unwrap();

    let launch = &running.launch;
    let original: Value = serde_json::from_slice(&running.group.original).unwrap();
    let intent = &original["intent"];
    let ipc::Phase::Acquire {
        execution: Some(execution),
        ..
    } = &launch.request.phase
    else {
        unreachable!()
    };
    assert_eq!(
        value(&record),
        json!({"prepared":intent["prepared"],"bindings":launch.binding,
            "installed":launch.binding,"controller_pod":"controller",
            "controller_pod_uid":launch.caller.pod_uid,
            "controller_sa_uid":launch.caller.service_account_uid,
            "original_job":observation.first.job,
            "original_pod":observation.first.pods["items"][0],
            "original_workspace":observation.first.workspace,
            "store_root":launch.root.join("store"),
            "owner":std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&launch.root).unwrap()),
            "prompt_sha256":execution.prompt_sha256})
    );
    let mut names = vec![running.observation(&observation), running.file()];
    names.sort();
    assert_eq!(running.kept().into_keys().collect::<Vec<_>>(), names);

    // The group reopened after a restart reads the same record.
    let resumed = Group::resume(
        launch.store.clone(),
        launch.owner.clone(),
        launch.request.run,
        launch.request.nonce,
        running.authority.clone(),
    )
    .await
    .ok()
    .unwrap();
    assert_eq!(
        value(&resumed.record().await.unwrap().unwrap()),
        value(&record)
    );
    // Bindings installed since are the next run's: this record stands.
    let mut next = launch.binding.clone();
    next.binary_version = "installed since".into();
    install(&launch.root, &next);
    assert_eq!(
        value(&resumed.record().await.unwrap().unwrap()),
        value(&record)
    );
}

/// The caller lost the answer and asks again, later: a new admission, and a
/// Pod whose own status has moved. The first record answers and nothing is
/// written. A Pod or container that is not the first one is refused.
#[tokio::test]
async fn a_lost_answer_is_given_again_and_another_incarnation_is_refused() {
    let running = Running::new().await;
    let record = running.keep(running.observed()).await.unwrap();
    let before = running.kept();
    let later = running.observed_with("/items/0/metadata/resourceVersion", json!("99"));
    let again = running.keep(later).await.unwrap();
    assert_eq!(value(&again), value(&record));
    assert_eq!(running.kept(), before);

    for (pointer, replaced) in [
        ("/items/0/metadata/uid", json!("another-pod")),
        (
            "/items/0/status/containerStatuses/0/containerID",
            json!("containerd://two"),
        ),
    ] {
        let other = running.observed_with(pointer, replaced);
        assert_eq!(
            running.keep(other).await.err(),
            Some(Unrecorded::Nothing),
            "{pointer}"
        );
        assert_eq!(running.kept(), before, "{pointer}");
    }
    assert_eq!(
        value(&running.group.record().await.unwrap().unwrap()),
        value(&record)
    );
}

/// Ends the write of the observation, or of the record, at one stage of
/// `publish_new`: 0 before anything, 1 part way through the staging file, 2
/// after the rename, 3 killed.
fn stopped<const RECORD: bool, const STAGE: u8>(
    root: &custody::ProtectedRoot,
    staging: &str,
    name: &str,
    bytes: &[u8],
    owner: u32,
) -> Result<(), Unpublished> {
    if name.starts_with("launch-record-") != RECORD {
        return publish_new(root, staging, name, bytes, owner);
    }
    match STAGE {
        0 => Err(Unpublished::Nothing),
        1 => publish_new_with(root, staging, name, bytes, owner, |file, bytes| {
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(std::io::Error::other("interrupted"))
        }),
        2 => {
            publish_new(root, staging, name, bytes, owner)?;
            Err(Unpublished::Unconfirmed)
        }
        _ => panic!("killed before the write"),
    }
}

/// A stop at each stage of each write leaves no part under a name anything
/// reads, is answered with what may be there, and the next call finishes the
/// one record.
#[tokio::test]
async fn a_stop_at_each_write_is_named_and_finished_by_the_next_call() {
    type Stop = fn(&custody::ProtectedRoot, &str, &str, &[u8], u32) -> Result<(), Unpublished>;
    let stops: [(&str, Stop, bool, bool); 8] = [
        ("observation, unwritten", stopped::<false, 0>, false, false),
        ("observation, staged", stopped::<false, 1>, false, false),
        ("observation, unconfirmed", stopped::<false, 2>, true, false),
        ("observation, killed", stopped::<false, 3>, false, false),
        ("record, unwritten", stopped::<true, 0>, true, false),
        ("record, staged", stopped::<true, 1>, true, false),
        ("record, unconfirmed", stopped::<true, 2>, true, true),
        ("record, killed", stopped::<true, 3>, true, false),
    ];
    for (what, stop, observed, recorded) in stops {
        let running = Running::new().await;
        let observation = running.observed();
        let names = (running.observation(&observation), running.file());
        let admitted = running.launch.admitted().await;
        let answered = running
            .group
            .clone()
            .keep_record_with(admitted, observation.clone(), || 0, stop)
            .await;
        let left = if what.starts_with("record") {
            Unrecorded::Record(names.1.clone())
        } else {
            Unrecorded::Observation(names.0.clone())
        };
        assert_eq!(answered.err(), Some(left), "{what}");
        assert_eq!(running.kept().contains_key(&names.0), observed, "{what}");
        assert_eq!(running.kept().contains_key(&names.1), recorded, "{what}");
        assert_eq!(
            running.group.record().await.unwrap().is_some(),
            recorded,
            "{what}"
        );

        let record = running.keep(observation).await.unwrap();
        assert_eq!(
            value(&running.group.record().await.unwrap().unwrap()),
            value(&record),
            "{what}"
        );
        let mut whole = running.kept();
        whole.retain(|name, _| name.ends_with(".private"));
        assert_eq!(whole.into_keys().collect::<Vec<_>>(), [names.0, names.1]);
    }
}

/// Two callers at once, who saw two containers: one record is kept, and the
/// caller who saw the other container is refused, never answered with it.
#[tokio::test]
async fn two_callers_at_once_keep_one_record() {
    for same in [true, false] {
        let running = Running::new().await;
        let container = "/items/0/status/containerStatuses/0/containerID";
        let second = if same { "one" } else { "two" };
        let second = running.observed_with(container, json!(format!("containerd://{second}")));
        let (first, second) = tokio::join!(running.keep(running.observed()), running.keep(second));
        let kept = running.group.record().await.unwrap().unwrap();
        let answers = [first, second];
        let won = answers.iter().flatten().collect::<Vec<_>>();
        assert_eq!(won.len(), if same { 2 } else { 1 });
        for record in won {
            assert_eq!(value(record), value(&kept));
        }
        for refused in answers.iter().filter_map(|answer| answer.as_ref().err()) {
            assert_eq!(refused, &Unrecorded::Nothing);
        }
        assert_eq!(running.kept().len(), 2);
    }
}

/// Who asks: only the caller this group was reserved for, with a kept, fresh
/// admission of its one command, under the installation it was made under.
#[tokio::test]
async fn an_admission_that_is_not_this_groups_own_keeps_no_record() {
    let mut running = Running::new().await;
    let foreign = uuid::Uuid::from_u128(77);
    for change in [
        "another nonce",
        "another Pod",
        "another account",
        "another observer",
        "an expired caller",
        "a changed admission",
        "a lost admission",
        "a name outside the store",
        "an installation replaced since",
        "a lost installation",
        "/installation",
        "/custody_sha256",
        "/eligible",
        "/schema",
        "/prepared/observer",
        "/authentication/caller/pod_name",
    ] {
        install(&running.launch.root, &running.launch.binding);
        let (request, caller, metadata) = (
            running.launch.request.clone(),
            ipc::Caller {
                pod_name: running.launch.caller.pod_name.clone(),
                ..running.launch.caller
            },
            running.launch.metadata.clone(),
        );
        let source = Arc::make_mut(&mut running.launch.metadata);
        match change {
            "another nonce" => running.launch.request.nonce = uuid::Uuid::new_v4(),
            // A caller the admission itself accepts: signed in, running, and
            // registered on the run now. The group was another's.
            "another Pod" => {
                running.launch.caller.pod_uid = foreign;
                source.objects[0].2["metadata"]["uid"] = json!(foreign);
                source.run["metadata"]["cluster_launch_intent"]["controller"]["pod_uid"] =
                    json!(foreign);
            }
            "another account" => {
                running.launch.caller.service_account_uid = foreign;
                source.objects[1].2["metadata"]["uid"] = json!(foreign);
            }
            // The run was given to another observer since the group was
            // reserved, so the same request now prepares another command
            // (review 52516d73 A1). A record kept for it would be the
            // group's, which that run's own readers then refuse.
            "another observer" => {
                source.run["steps"][0]["metadata"]["worker_start_expectation"]["observer"] =
                    json!("another-observer");
                source.run["metadata"]["cluster_launch_intent"]["launched_by"] =
                    json!("another-observer");
            }
            _ => (),
        }
        let mut now = 0;
        let mut admitted = running.launch.admitted().await;
        let path = running.launch.root.join(&admitted.name);
        match change {
            "an expired caller" => now = caller.expires_at,
            "a changed admission" => {
                let mut kept: Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                kept["clock_samples"] = json!([1, 1]);
                std::fs::write(&path, serde_json::to_vec(&kept).unwrap()).unwrap();
            }
            "a lost admission" => std::fs::remove_file(&path).unwrap(),
            "a name outside the store" => {
                admitted.name = format!("managed-metadata/../{}", admitted.name);
            }
            "an installation replaced since" => {
                let mut next = running.launch.binding.clone();
                next.binary_version = "installed since the admission".into();
                install(&running.launch.root, &next);
            }
            "a lost installation" => {
                let file = running
                    .launch
                    .root
                    .join("managed-metadata/installation.json");
                std::fs::remove_file(file).unwrap();
            }
            // Kept whole and named by its own sha256, but another
            // installation's, custody's or caller's, or not an admission.
            pointer if pointer.starts_with('/') => {
                let mut kept: Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                *kept.pointer_mut(pointer).unwrap() = json!(foreign);
                let kept = serde_json::to_vec(&kept).unwrap();
                admitted.sha256 = crate::launch_controller::hash(&kept);
                std::fs::write(&path, kept).unwrap();
            }
            _ => (),
        }
        let group = running.group.clone();
        assert_eq!(
            group
                .keep_record(admitted, running.observed(), move || now)
                .await
                .err(),
            Some(Unrecorded::Nothing),
            "{change}"
        );
        assert!(running.kept().is_empty(), "{change}");
        (
            running.launch.request,
            running.launch.caller,
            running.launch.metadata,
        ) = (request, caller, metadata);
    }
    // The control: what every case was refused with is otherwise accepted.
    install(&running.launch.root, &running.launch.binding);
    assert!(running.keep(running.observed()).await.is_ok());
}

/// What was seen: one running Pod of this group's own Job on its own
/// workspace, the same in both reads.
#[tokio::test]
async fn an_observation_that_is_not_this_groups_one_pod_keeps_no_record() {
    let running = Running::new().await;
    let foreign = json!(uuid::Uuid::from_u128(78));
    for change in [
        "a Job made again under the name",
        "a Job gone by the second read",
        "no Pod",
        "two Pods",
        "a Pod not running",
        "a Pod replaced between the reads",
        "a container replaced between the reads",
        "a workspace made again under the name",
        "a workspace replaced between the reads",
        "a record too large to read back",
        "an observation too large to keep",
    ] {
        let mut seen = running.observed();
        let pod = seen.first.pods["items"][0].clone();
        match change {
            "a Job made again under the name" => {
                for round in [&mut seen.first, &mut seen.last] {
                    round.job["metadata"]["uid"] = foreign.clone();
                    round.pods["items"][0]["metadata"]["ownerReferences"][0]["uid"] =
                        foreign.clone();
                }
            }
            "a Job gone by the second read" => {
                seen.last.job["metadata"]["deletionTimestamp"] = json!("2026-12-25T10:01:00Z");
            }
            "no Pod" => {
                for round in [&mut seen.first, &mut seen.last] {
                    round.pods["items"] = json!([]);
                }
            }
            "two Pods" => {
                for round in [&mut seen.first, &mut seen.last] {
                    round.pods["items"] = json!([pod, pod]);
                }
            }
            "a Pod not running" => {
                for round in [&mut seen.first, &mut seen.last] {
                    round.pods["items"][0]["status"]["phase"] = json!("Pending");
                }
            }
            "a Pod replaced between the reads" => {
                seen.last.pods["items"][0]["metadata"]["uid"] = foreign.clone();
            }
            "a container replaced between the reads" => {
                seen.last.pods["items"][0]["status"]["containerStatuses"][0]["containerID"] =
                    json!("containerd://two");
            }
            "a workspace made again under the name" => {
                for round in [&mut seen.first, &mut seen.last] {
                    round.workspace["metadata"]["uid"] = foreign.clone();
                }
            }
            "a workspace replaced between the reads" => {
                seen.last.workspace["metadata"]["uid"] = foreign.clone();
            }
            "a record too large to read back" => {
                seen.first.pods["items"][0]["status"]["message"] =
                    json!("a".repeat(LIMIT as usize));
            }
            _ => {
                seen.last.pods["metadata"]["note"] = json!("a".repeat(ADMISSION_LIMIT as usize));
            }
        }
        assert_eq!(
            running.keep(seen).await.err(),
            Some(Unrecorded::Nothing),
            "{change}"
        );
        assert!(running.kept().is_empty(), "{change}");
    }
    assert!(running.keep(running.observed()).await.is_ok());
}

/// Which group: one with both replies kept, still of the generation and the
/// custody it was reserved under.
#[tokio::test]
async fn an_unanswered_or_stale_group_keeps_no_record() {
    // Nothing sent, then only the workspace, then a Job sent with no reply.
    let running = Running::reserved().await;
    for sent in 0..3 {
        match sent {
            0 => (),
            1 => {
                let workspace = running.group.clone();
                let sent = workspace.perform(Object::Workspace, Arc::new(Cluster));
                assert!(sent.await.is_ok());
            }
            _ => running.group.reserve_attempt(Object::Job).await.unwrap(),
        }
        let answered = running.keep(running.observed()).await;
        assert_eq!(answered.err(), Some(Unrecorded::Nothing), "{sent}");
        assert!(running.group.record().await.is_err(), "{sent}");
    }
    assert!(running.kept().is_empty());

    let running = Running::new().await;
    let launch = &running.launch;
    let stale = Arc::new(Group {
        store: launch.store.clone(),
        owner: launch.owner.clone(),
        run: launch.request.run,
        original: running.group.original.clone(),
        authority: group_authority(&launch.store).await,
    });
    let admitted = launch.admitted().await;
    let answered = stale.keep_record(admitted, running.observed(), || 0).await;
    assert_eq!(
        answered.err(),
        Some(Unrecorded::Nothing),
        "another generation"
    );
    assert!(running.kept().is_empty());

    // The installation is lost after everything was judged: the first write
    // is refused, and the answer still names where it was going.
    let admitted = launch.admitted().await;
    let serving = launch.root.join("installation-serving.lock");
    let lose = move || {
        std::fs::remove_file(&serving).unwrap();
        0
    };
    let observation = running.observed();
    let name = running.observation(&observation);
    let group = running.group.clone();
    assert_eq!(
        group.keep_record(admitted, observation, lose).await.err(),
        Some(Unrecorded::Observation(name))
    );
    assert!(running.kept().is_empty());
    assert!(running.group.record().await.is_err());
}

/// A record is only as good as the originals it names. With any of them
/// changed or lost, it is refused to its reader and to a caller asking
/// again, and never made anew over what is there.
#[tokio::test]
async fn a_record_whose_originals_changed_is_refused_and_not_replaced() {
    let running = Running::new().await;
    let observation = running.observed();
    let own = running.launch.admitted().await;
    let admission = own.name.clone();
    let group = running.group.clone();
    group
        .keep_record(own, observation.clone(), || 0)
        .await
        .unwrap();
    let job = format!(
        "launch-group-{}-job-response.private",
        running.launch.request.run
    );
    let record = running.file();
    let changes: [(&str, &str, Value); 8] = [
        (&record, "/schema", json!(2)),
        (&record, "/group_sha256", json!("0".repeat(64))),
        (&record, "/record/original_pod/metadata/uid", json!("other")),
        (&record, "/record/store_root", json!("/another/store")),
        // The same bytes, by a path no admission is kept under.
        (
            &record,
            "/admission/name",
            json!(format!("managed-metadata/../{admission}")),
        ),
        (
            &running.observation(&observation),
            "/last/pods/metadata/resourceVersion",
            json!("8"),
        ),
        (&admission, "/clock_samples", json!([1, 1])),
        (&job, "/Original/reply/status", json!(202)),
    ];
    for (name, pointer, changed) in changes {
        let path = running.launch.root.join(name);
        let whole = std::fs::read(&path).unwrap();
        let mut file: Value = serde_json::from_slice(&whole).unwrap();
        *file.pointer_mut(pointer).unwrap() = changed;
        for left in [Some(serde_json::to_vec(&file).unwrap()), None] {
            // A lost record is no record: the crash test writes it again.
            if left.is_none() && name == record {
                continue;
            }
            match left {
                Some(bytes) => std::fs::write(&path, bytes).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }
            let before = running.kept();
            assert!(running.group.record().await.is_err(), "{pointer}");
            assert_eq!(
                running.keep(observation.clone()).await.err(),
                Some(Unrecorded::Nothing),
                "{pointer}"
            );
            assert_eq!(running.kept(), before, "{pointer}");
        }
        let _ = std::fs::remove_file(&path);
        let (run_file, held) = (name.to_owned(), running.launch.store.clone());
        held.filesystem(move |root, uid| {
            let staging = format!("restored-{}", uuid::Uuid::new_v4());
            publish_new(root, &staging, &run_file, &whole, uid).map_err(|_| Refused)
        })
        .await
        .unwrap();
    }
    assert!(running.group.record().await.unwrap().is_some());
}

/// A caller that stops waiting at its first poll still leaves the record.
#[tokio::test]
async fn a_record_outlives_the_caller_that_stops_waiting() {
    let running = Running::new().await;
    let admitted = running.launch.admitted().await;
    let group = running.group.clone();
    {
        let mut waiting = Box::pin(group.keep_record(admitted, running.observed(), || 0));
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
