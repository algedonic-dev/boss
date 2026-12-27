//! One collector's native life against a cluster that loses replies and a
//! broker that dies at every step (68e53553). No test here reaches a cluster.
use super::super::super::collector::{Spec, lifecycle, stop::StopProof};
use super::*;
use crate::launch_controller::journal::FileJournal;
use crate::launch_controller::{Effect, Journal, Native, Transport};
use boss_jobs::credentials::generation::{
    ClockFact, Closure, Collector, Deletion, Generation, GenerationAuthority, Policy, Refused,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

type Launched = Result<(Value, Value), String>;

/// Where this attempt goes wrong. Every durable or native effect has one
/// boundary before it and one after it, so an index names one exact moment.
struct Fault {
    at: Option<usize>,
    /// The answer is lost and the caller goes on; otherwise the broker dies.
    reply_only: bool,
    crossed: AtomicUsize,
    died: tokio::sync::Notify,
}
impl Fault {
    fn at(at: Option<usize>, reply_only: bool) -> Arc<Self> {
        Arc::new(Self {
            at,
            reply_only,
            crossed: AtomicUsize::new(0),
            died: tokio::sync::Notify::new(),
        })
    }
    async fn loses(&self) -> bool {
        if Some(self.crossed.fetch_add(1, Ordering::SeqCst)) != self.at {
            return false;
        }
        if self.reply_only {
            return true;
        }
        self.died.notify_one();
        std::future::pending().await
    }
    /// Run until the answer, or drop everything at the moment of death.
    async fn run<T>(&self, operation: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.died.notified() => None,
            answer = operation => Some(answer),
        }
    }
}

/// The real generation state machine, saved whole after each operation and
/// read back before the next one, as the private file store does.
#[derive(Clone)]
struct Disk(Arc<Mutex<Vec<u8>>>);
struct Durable {
    disk: Disk,
    generation: Uuid,
    fault: Arc<Fault>,
}
impl Durable {
    async fn change<T: Send>(
        &self,
        operation: impl FnOnce(&mut Generation) -> Result<T, Refused> + Send,
    ) -> Result<T, Refused> {
        if self.fault.loses().await {
            return Err(Refused);
        }
        let answer = {
            let mut disk = self.disk.0.lock().unwrap();
            let mut state: Generation = serde_json::from_slice(&disk).unwrap();
            let answer = operation(&mut state);
            *disk = serde_json::to_vec(&state).unwrap();
            answer
        };
        if self.fault.loses().await {
            return Err(Refused);
        }
        answer
    }
}
#[async_trait::async_trait]
impl GenerationAuthority for Durable {
    fn installation(&self) -> Uuid {
        Uuid::from_u128(1)
    }
    fn generation(&self) -> Uuid {
        self.generation
    }
    fn policy(&self) -> Policy {
        Policy {
            artifact_sha256: "a".repeat(64),
            verifier_sha256: "b".repeat(64),
            issuer: "https://issuer.invalid".into(),
            audience: "private".into(),
            namespace: "boss-dev".into(),
            service_account: "collector".into(),
            max_lifetime_seconds: 600,
            future_tolerance_seconds: 30,
            expiry_grace_seconds: 0,
        }
    }
    async fn register_compute_group(&self, group: Uuid, intent: Value) -> Result<(), Refused> {
        self.change(|s| s.register_compute_group(group, intent))
            .await
    }
    async fn start_compute_group(&self, group: Uuid) -> Result<(), Refused> {
        self.change(|s| s.start_compute_group(group)).await
    }
    async fn cancel_compute_group(&self, group: Uuid) -> Result<(), Refused> {
        self.change(|s| s.cancel_compute_group(group)).await
    }
    async fn register_group_collector(
        &self,
        group: Uuid,
        launch: Uuid,
        intent: Value,
    ) -> Result<(), Refused> {
        self.change(|s| s.register_group_collector(group, launch, intent))
            .await
    }
    async fn reserve_create(&self, launch: Uuid) -> Result<(), Refused> {
        self.change(|s| s.reserve_create(launch)).await
    }
    async fn job_created(&self, launch: Uuid, job: Value) -> Result<Value, Refused> {
        self.change(|s| s.job_created(launch, job)).await
    }
    async fn start_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        request: Value,
    ) -> Result<Deletion, Refused> {
        self.change(|s| s.start_delete(launch, invocation, request))
            .await
    }
    async fn finish_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        completion: Value,
    ) -> Result<(), Refused> {
        self.change(|s| s.finish_delete(launch, invocation, completion))
            .await
    }
    async fn delete_reply(
        &self,
        launch: Uuid,
        invocation: Uuid,
        reply: Value,
    ) -> Result<(), Refused> {
        self.change(|s| s.delete_reply(launch, invocation, reply))
            .await
    }
    async fn created(&self, launch: Uuid, job: Value, pod: Value) -> Result<(), Refused> {
        self.change(|s| s.created(launch, job, pod)).await
    }
    async fn collector(&self, launch: Uuid) -> Result<Option<Collector>, Refused> {
        self.change(|s| s.collector(launch)).await
    }
    async fn admit(&self, launch: Uuid, permit: Uuid, original: Value) -> Result<(), Refused> {
        self.change(|s| s.admit(launch, permit, original)).await
    }
    async fn begin(&self, launch: Uuid, permit: Uuid, invocation: Uuid) -> Result<(), Refused> {
        self.change(|s| s.begin(launch, permit, invocation)).await
    }
    async fn finish(&self, permit: Uuid, completion: Value) -> Result<(), Refused> {
        self.change(|s| s.finish(permit, completion)).await
    }
    async fn seal(&self) -> Result<(), Refused> {
        let (policy, clock) = (self.policy(), ClockFact::authentication_wall()?);
        self.change(|s| s.seal(&policy, &clock)).await
    }
    async fn closure(&self) -> Result<Closure, Refused> {
        self.change(|s| s.closure().cloned()).await
    }
}

/// What the cluster holds. It outlives every broker.
#[derive(Default)]
struct Cluster {
    job: Option<Value>,
    pod: Option<Value>,
    creates_sent: usize,
    deletes_sent: usize,
    /// What the native reader answers of this one resource, where a test says.
    says: Option<(scope::Resource, Value)>,
}
/// The cluster's 404 for one name, as boss-dev answered one that does not
/// exist (v1.36.2, read 2026-12-27). A core Pod has no group.
pub(super) fn not_found(name: &str, plural: &str) -> Value {
    let mut status = json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure",
        "message":format!("{plural} \"{name}\" not found"),"reason":"NotFound",
        "details":{"name":name,"kind":plural},"code":404});
    if plural == "jobs" {
        status["message"] = json!(format!("jobs.batch \"{name}\" not found"));
        status["details"]["group"] = json!("batch");
    }
    status
}
fn answer(value: &Value) -> Result<Native, String> {
    Ok(Native {
        stdout: serde_json::to_vec(value).unwrap(),
        stderr: vec![],
        exit: Some(0),
    })
}
/// The native list shape: the type is on the list and not on its items.
fn list(version: &str, kind: &str, items: Vec<Value>) -> Value {
    let items = items
        .into_iter()
        .map(|mut item| {
            let fields = item.as_object_mut().unwrap();
            fields.remove("apiVersion");
            fields.remove("kind");
            item
        })
        .collect::<Vec<_>>();
    json!({"apiVersion":version,"kind":kind,"metadata":{"resourceVersion":"9"},"items":items})
}
/// `perform`'s answer to each list of Pods in turn, where a test says one.
type Lists = std::collections::VecDeque<Option<Result<Native, String>>>;
struct Port {
    lists: Lists,
    cluster: Arc<Mutex<Cluster>>,
    /// The objects this attempt's CREATE makes when it lands.
    originals: (Value, Value),
    fault: Arc<Fault>,
    /// Asked to close while CREATE and DELETE are unresolved.
    seals: Option<Arc<dyn GenerationAuthority>>,
}
impl Port {
    async fn refuses_to_close(&self) {
        if let Some(authority) = &self.seals {
            assert!(
                authority.seal().await.is_err(),
                "an effect in flight must already be durable and unresolved"
            );
        }
    }
}
#[async_trait::async_trait]
impl Transport for Port {
    async fn perform(&mut self, effect: Effect, _: std::time::Duration) -> Result<Native, String> {
        let lost = || Err("synthetic lost reply".to_owned());
        match effect {
            Effect::CreateJob(intent) => {
                // The selector is the cluster's to add, never the intent's.
                let mut asked = self.originals.0["spec"].clone();
                asked.as_object_mut().unwrap().remove("selector");
                assert_eq!(intent["spec"], asked);
                self.cluster.lock().unwrap().creates_sent += 1;
                self.refuses_to_close().await;
                if self.fault.loses().await {
                    return lost();
                }
                {
                    let mut cluster = self.cluster.lock().unwrap();
                    if cluster.job.is_some() {
                        return Ok(Native {
                            stdout: vec![],
                            stderr: b"Error from server (AlreadyExists)".to_vec(),
                            exit: Some(1),
                        });
                    }
                    cluster.job = Some(self.originals.0.clone());
                    cluster.pod = Some(self.originals.1.clone());
                }
                if self.fault.loses().await {
                    return lost();
                }
                answer(&self.originals.0)
            }
            Effect::ReadJob(name) => {
                let found = self.cluster.lock().unwrap().job.clone();
                let found = found.filter(|job| job["metadata"]["name"] == name.as_str());
                if self.fault.loses().await {
                    return lost();
                }
                answer(&list("batch/v1", "JobList", found.into_iter().collect()))
            }
            Effect::ListPods(uid) => {
                if let Some(said) = self.lists.pop_front().flatten() {
                    return said;
                }
                let found = self.cluster.lock().unwrap().pod.clone();
                let found = found
                    .filter(|pod| pod["metadata"]["ownerReferences"][0]["uid"] == uid.as_str());
                if self.fault.loses().await {
                    return lost();
                }
                answer(&list("v1", "PodList", found.into_iter().collect()))
            }
            Effect::DeleteJob { name, options } => {
                let uid = {
                    let mut cluster = self.cluster.lock().unwrap();
                    cluster.deletes_sent += 1;
                    let Some(job) = cluster.job.as_ref() else {
                        return Ok(Native {
                            stdout: vec![],
                            stderr: b"Error from server (NotFound)".to_vec(),
                            exit: Some(1),
                        });
                    };
                    assert_eq!(job["metadata"]["name"], name.as_str());
                    job["metadata"]["uid"].clone()
                };
                assert_eq!(options["preconditions"]["uid"], uid);
                self.refuses_to_close().await;
                if self.fault.loses().await {
                    return lost();
                }
                {
                    let mut cluster = self.cluster.lock().unwrap();
                    cluster.job = None;
                    cluster.pod = None;
                }
                if self.fault.loses().await {
                    return lost();
                }
                answer(&json!({"apiVersion":"v1","kind":"Status","status":"Success"}))
            }
            _ => Err("unexpected effect".into()),
        }
    }
}

/// The compute facts stay as the fixture has them; the collector's own names
/// answer from the cluster.
struct Reader {
    compute: Metadata,
    cluster: Arc<Mutex<Cluster>>,
    names: (String, String),
}
#[async_trait::async_trait]
impl scope::Metadata for Reader {
    async fn run(&self, run: Uuid) -> Result<Value, CacheError> {
        self.compute.run(run).await
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        self.compute.credential(id).await
    }
    async fn native(&self, resource: scope::Resource, name: &str) -> Result<Value, CacheError> {
        let said = self.cluster.lock().unwrap().says.clone();
        if let Some((of, said)) = said
            && of == resource
            && (name == self.names.0 || name == self.names.1)
        {
            return Ok(said);
        }
        let cluster = self.cluster.lock().unwrap();
        match resource {
            scope::Resource::StoppedJob if name == self.names.0 => {
                return Ok(cluster
                    .job
                    .clone()
                    .unwrap_or_else(|| not_found(name, "jobs")));
            }
            scope::Resource::StoppedPod if name == self.names.1 => {
                return Ok(cluster
                    .pod
                    .clone()
                    .unwrap_or_else(|| not_found(name, "pods")));
            }
            _ => {}
        }
        drop(cluster);
        self.compute.native(resource, name).await
    }
}

/// The product's own journal, which writes a record key once and refuses a
/// second value, with a fault boundary round each write.
struct Retained(FileJournal, Arc<Fault>);
impl Retained {
    async fn create(fault: &Arc<Fault>) -> Self {
        let root = boss_testing::scratch_dir("collector-lifecycle-journal");
        let root = root.join(Uuid::new_v4().to_string());
        Self(FileJournal::create(&root).await.unwrap(), fault.clone())
    }
    fn kinds(&self) -> Vec<String> {
        std::fs::read_dir(self.0.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}
#[async_trait::async_trait]
impl Journal for Retained {
    async fn append(&mut self, kind: &str, bytes: &[u8]) -> Result<(), String> {
        if self.1.loses().await {
            return Err("synthetic journal loss".into());
        }
        self.0.append(kind, bytes).await?;
        if self.1.loses().await {
            return Err("synthetic journal loss".into());
        }
        Ok(())
    }
    async fn record(&mut self, key: &str, value: &Value) -> Result<(), String> {
        self.0.record(key, value).await
    }
}

struct Case {
    record: scope::Record,
    plan: Plan,
    compute: Metadata,
    cluster: Arc<Mutex<Cluster>>,
    disk: Disk,
}
impl Case {
    fn new() -> Self {
        let (record, plan, _, _, compute) = fixture();
        // The run's own launch group, admitted and sent as `Group` does it.
        let mut state = Generation::new(Uuid::from_u128(1), plan.trust_generation);
        state
            .register_compute_group(plan.run, json!({"run":plan.run,"nonce":plan.nonce}))
            .unwrap();
        state.start_compute_group(plan.run).unwrap();
        Self {
            record,
            compute,
            cluster: Arc::default(),
            disk: Disk(Arc::new(Mutex::new(serde_json::to_vec(&state).unwrap()))),
            plan,
        }
    }
    fn originals(&self) -> (Value, Value) {
        (
            self.plan.original_job.clone(),
            self.plan.original_pod.clone(),
        )
    }
    fn spec(&self) -> Spec<'_> {
        Spec {
            run: self.plan.run,
            nonce: self.plan.nonce,
            workspace_uid: &self.plan.workspace_uid,
            image_witness: &self.plan.image_witness,
            trust_generation: self.plan.trust_generation,
        }
    }
    fn reader(&self) -> Arc<dyn scope::Metadata> {
        let name = |object: &Value| object["metadata"]["name"].as_str().unwrap().to_owned();
        Arc::new(Reader {
            compute: self.compute.clone(),
            cluster: self.cluster.clone(),
            names: (name(&self.plan.original_job), name(&self.plan.original_pod)),
        })
    }
    fn authority(&self, fault: &Arc<Fault>) -> Durable {
        Durable {
            disk: self.disk.clone(),
            generation: self.plan.trust_generation,
            fault: fault.clone(),
        }
    }
    fn port(&self, fault: &Arc<Fault>) -> Port {
        Port {
            lists: Lists::new(),
            cluster: self.cluster.clone(),
            originals: self.originals(),
            fault: fault.clone(),
            seals: None,
        }
    }
    /// One broker's attempt: new handles over the same disk and cluster.
    async fn launch(&self, fault: &Arc<Fault>) -> Option<Launched> {
        let authority = self.authority(fault);
        self.launch_with(&authority, &mut self.port(fault), fault)
            .await
    }
    async fn launch_with(
        &self,
        authority: &dyn GenerationAuthority,
        port: &mut Port,
        fault: &Arc<Fault>,
    ) -> Option<Launched> {
        let mut journal = Retained::create(fault).await;
        let launched = fault
            .run(lifecycle::launch(
                &self.record,
                self.plan.compute_stop.as_ref(),
                self.reader(),
                authority,
                &self.spec(),
                port,
                &mut journal,
                soon(),
            ))
            .await
            .map(|answer| answer.map(|made| (made.0.original_job, made.0.original_pod)));
        if matches!(launched, Some(Ok(_))) {
            assert!(
                journal
                    .kinds()
                    .iter()
                    .any(|kind| kind.ends_with("-collector.preflight.originals")),
                "the preflight originals are retained before they are judged"
            );
        }
        launched
    }
    /// The collector of a broker lost before its Pod was seen to run: created,
    /// its Job pinned, and no Pod with it.
    async fn unpinned() -> Self {
        let case = Self::new();
        let mut port = case.port(&steady());
        // The label the cluster's Job controller lists its Pods by, which it
        // writes on each Job it takes (read from boss-dev, 2026-12-26).
        let uid = port.originals.0["metadata"]["uid"].clone();
        port.originals.0["spec"]["selector"] =
            json!({"matchLabels":{"batch.kubernetes.io/controller-uid":uid}});
        port.originals.1["status"] = json!({"phase":"Pending"});
        let made = case
            .launch_with(&case.authority(&steady()), &mut port, &steady())
            .await;
        assert!(made.unwrap().is_err() && case.exists());
        let launch = &case.state()["launches"][case.plan.nonce.to_string()];
        assert!(launch["original_job"].is_object() && case.pinned().is_null());
        case
    }
    async fn stop(&self, fault: &Arc<Fault>) -> Option<Result<Value, String>> {
        let authority = self.authority(fault);
        self.stop_with(&authority, &mut self.port(fault), fault)
            .await
    }
    async fn stop_with(
        &self,
        authority: &dyn GenerationAuthority,
        port: &mut Port,
        fault: &Arc<Fault>,
    ) -> Option<Result<Value, String>> {
        let mut journal = Retained::create(fault).await;
        fault
            .run(lifecycle::stop(
                &self.spec(),
                self.reader(),
                authority,
                port,
                &mut journal,
                soon(),
            ))
            .await
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&self.disk.0.lock().unwrap()).unwrap()
    }
    /// The generation as `change` leaves it, for a state no launch made.
    fn put(&self, change: impl FnOnce(&mut Value)) {
        let mut state = self.state();
        change(&mut state);
        *self.disk.0.lock().unwrap() = serde_json::to_vec(&state).unwrap();
    }
    /// The collector the generation holds for this run's group.
    fn linked(&self) -> Value {
        self.state()["compute_groups"][self.plan.run.to_string()]["collector"].clone()
    }
    /// How the generation says this run's group ended, or null.
    fn ended(&self) -> Value {
        self.state()["compute_groups"][self.plan.run.to_string()]["resolution"].clone()
    }
    /// The Job and Pod the generation pinned, or null.
    fn pinned(&self) -> Value {
        self.state()["launches"][self.plan.nonce.to_string()]["originals"].clone()
    }
    /// The cluster writes on this collector's Pod, as a kubelet does.
    fn pod_becomes(&self, change: impl FnOnce(&mut Value)) {
        let mut cluster = self.cluster.lock().unwrap();
        if let Some(pod) = &mut cluster.pod {
            pod["metadata"]["resourceVersion"] = json!("3");
            change(pod);
        }
    }
    fn sent(&self) -> (usize, usize) {
        let cluster = self.cluster.lock().unwrap();
        (cluster.creates_sent, cluster.deletes_sent)
    }
    fn exists(&self) -> bool {
        self.cluster.lock().unwrap().job.is_some()
    }
}
/// One reader of `launch`'s collector admitted, started and ended, as the
/// collection channel does it.
async fn read_once(authority: &dyn GenerationAuthority, launch: Uuid) {
    let permit = Uuid::new_v4();
    let original = json!({"invocation":permit,"serving_policy":authority.policy(),
        "authentication_clock":ClockFact::authentication_wall().unwrap()});
    authority.admit(launch, permit, original).await.unwrap();
    authority.begin(launch, permit, permit).await.unwrap();
    let ended = json!({"invocation":permit,"authority_end":"reader joined"});
    authority.finish(permit, ended).await.unwrap();
}
fn soon() -> tokio::time::Instant {
    tokio::time::Instant::now() + std::time::Duration::from_secs(60)
}
fn steady() -> Arc<Fault> {
    Fault::at(None, false)
}

/// Every moment at which a broker can die or an answer can be lost, with a new
/// broker finishing the work afterwards. The lost answer is never read as a
/// refusal to create, and never as permission to create again.
#[tokio::test]
async fn a_broker_lost_at_any_step_never_creates_a_second_collector() {
    for reply_only in [false, true] {
        let (mut unresolved, mut late) = (0, 0);
        let mut at = 0;
        loop {
            let case = Case::new();
            let fault = Fault::at(Some(at), reply_only);
            let first = case.launch(&fault).await;
            if fault.crossed.load(Ordering::SeqCst) <= at {
                assert_eq!(first.unwrap().unwrap(), case.originals());
                break;
            }
            let moment = format!("step {at}, reply_only {reply_only}");
            assert!(first.is_none() || reply_only, "{moment}");
            if case.sent().0 == 1 {
                assert_eq!(case.linked(), json!(case.plan.nonce), "{moment}");
                let launch = &case.state()["launches"][case.plan.nonce.to_string()];
                assert_eq!(launch["creation_started"], true, "{moment}");
            }
            for _ in 0..2 {
                let again = case.launch(&steady()).await.unwrap();
                assert!(case.sent().0 <= 1, "{moment}: a second CREATE was sent");
                if case.exists() {
                    assert_eq!(again.unwrap(), case.originals(), "{moment}");
                } else {
                    let why = again.expect_err(&moment);
                    assert!(why.contains("unresolved"), "{moment}: {why}");
                    unresolved += 1;
                }
            }
            if !case.exists() {
                let authority = case.authority(&steady());
                assert_eq!(authority.seal().await, Err(Refused), "{moment}");
                if case.sent().0 == 1 {
                    // The one CREATE was only slow. It is found, not repeated.
                    let (job, pod) = case.originals();
                    {
                        let mut cluster = case.cluster.lock().unwrap();
                        cluster.job = Some(job);
                        cluster.pod = Some(pod);
                    }
                    let found = case.launch(&steady()).await.unwrap().unwrap();
                    assert_eq!(found, case.originals(), "{moment}");
                    late += 1;
                }
            }
            assert!(case.sent().0 <= 1, "{moment}: a second CREATE was sent");
            at += 1;
        }
        assert!(at > 20, "only {at} steps were crossed");
        assert!(unresolved > 0 && late > 0, "{unresolved} {late}");
    }
}

/// The same for the end: one DELETE at most, and completion only from absence
/// that was read. A DELETE that was never sent leaves the collector to its own
/// deadline, and that end is accepted when it is observed.
#[tokio::test]
async fn a_broker_lost_at_any_step_of_a_stop_deletes_once_and_completes_only_on_absence() {
    for (reply_only, read, seen) in [
        (false, true, true),
        (true, true, true),
        (false, false, true),
        (true, false, true),
        (false, false, false),
        (true, false, false),
    ] {
        let mut unproven = 0;
        let mut at = 0;
        loop {
            let case = if seen {
                let case = Case::new();
                case.launch(&steady()).await.unwrap().unwrap();
                case
            } else {
                Case::unpinned().await
            };
            // Read, the collection is over and only the stop holds the seal.
            // Not read, the group is still open and the stop must end it.
            if read {
                read_once(&case.authority(&steady()), case.plan.nonce).await;
            }
            let collected = case.ended();
            assert_eq!(collected.is_null(), !read);
            let fault = Fault::at(Some(at), reply_only);
            let first = case.stop(&fault).await;
            if fault.crossed.load(Ordering::SeqCst) <= at {
                first.unwrap().unwrap();
                break;
            }
            let moment = format!("step {at}, reply_only {reply_only}, read {read}, seen {seen}");
            if case.exists() {
                assert_eq!(case.ended(), collected, "{moment}: ended a live one");
            }
            let again = case.stop(&steady()).await.unwrap();
            if case.exists() {
                assert!(again.is_err(), "{moment}: completed a live collector");
                assert_eq!(case.ended(), collected, "{moment}: ended a live one");
                assert_eq!(
                    case.authority(&steady()).seal().await,
                    Err(Refused),
                    "{moment}"
                );
                let mut cluster = case.cluster.lock().unwrap();
                cluster.job = None;
                cluster.pod = None;
                unproven += 1;
            }
            let ended = case.stop(&steady()).await.unwrap().expect(&moment);
            assert_eq!(ended["absence_rounds"].as_array().unwrap().len(), 2);
            assert_eq!(ended["original_pod_uid"].is_null(), !seen, "{moment}");
            assert_eq!(case.stop(&steady()).await.unwrap().unwrap(), ended);
            assert!(case.sent().1 <= 1, "{moment}: a second DELETE was sent");
            if read {
                assert_eq!(case.ended(), collected, "{moment}: the read is the end");
            } else {
                let gone = json!({"CollectorGone":{"deletion":ended["invocation"]}});
                assert_eq!(case.ended(), gone, "{moment}");
            }
            let authority = case.authority(&steady());
            authority.seal().await.expect(&moment);
            let closure = authority.closure().await.unwrap();
            closure.validate_bound(&authority.policy()).expect(&moment);
            at += 1;
        }
        assert!(at > 15, "only {at} steps were crossed");
        assert!(unproven > 0);
    }
}

/// The native name holds the run and not the nonce, so a lost or refused
/// CREATE can read back the Job of an earlier attempt.
#[tokio::test]
async fn a_job_left_by_an_earlier_attempt_is_never_taken_for_this_one() {
    let case = Case::new();
    let earlier = Spec {
        nonce: Uuid::new_v4(),
        ..case.spec()
    };
    let mut job = super::super::super::collector::manifest(&earlier).unwrap();
    job["metadata"]["uid"] = json!("earlier-job");
    job["metadata"]["resourceVersion"] = json!("1");
    assert_eq!(
        job["metadata"]["name"],
        case.plan.original_job["metadata"]["name"]
    );
    case.cluster.lock().unwrap().job = Some(job);
    for _ in 0..2 {
        assert!(case.launch(&steady()).await.unwrap().is_err());
        assert_eq!(case.sent().0, 1);
    }
    let state: Value = serde_json::from_slice(&case.disk.0.lock().unwrap()).unwrap();
    let launch = &state["launches"][case.plan.nonce.to_string()];
    assert_eq!(launch["creation_started"], true);
    assert_eq!(launch["original_job"], Value::Null, "nothing was pinned");
    // The name is free again, and the spent CREATE is still spent.
    case.cluster.lock().unwrap().job = None;
    let why = case.launch(&steady()).await.unwrap().unwrap_err();
    assert!(why.contains("never sent again"), "{why}");
    assert_eq!(case.sent().0, 1);
}

/// Pinned originals are evidence. The same Pod written on since is answered
/// with the originals, so a broker that stopped before its plan was written
/// can still write it. Any other Pod, or one that is over, is never planned:
/// its launch is ended by its stop, and its group with it (68e53553, S4).
#[tokio::test]
async fn a_changed_pod_is_answered_by_its_pinned_original_or_is_over() {
    type Change = fn(&mut Value);
    let terminated: Change = |pod| {
        pod["status"]["phase"] = json!("Failed");
        let container = &mut pod["status"]["containerStatuses"][0];
        container["ready"] = json!(false);
        container["state"] = json!({"terminated":{"exitCode":1}});
    };
    for (what, same, change) in [
        ("written on", true, (|_| {}) as Change),
        ("a new condition", true, |pod| {
            pod["status"]["conditions"] = json!([{"type":"Ready","status":"True"}])
        }),
        ("another Pod", false, |pod| {
            pod["metadata"]["uid"] = json!("another")
        }),
        ("another name", false, |pod| {
            pod["metadata"]["name"] = json!("another")
        }),
        ("another container", false, |pod| {
            pod["status"]["containerStatuses"][0]["containerID"] = json!("another")
        }),
        ("restarted", false, |pod| {
            pod["status"]["containerStatuses"][0]["restartCount"] = json!(1)
        }),
        ("being deleted", false, |pod| {
            pod["metadata"]["deletionTimestamp"] = json!("2026-12-26T00:00:00Z")
        }),
        ("terminated", false, terminated),
    ] {
        let case = Case::new();
        case.launch(&steady()).await.unwrap().unwrap();
        let kept = case.state();
        case.pod_becomes(change);
        for _ in 0..2 {
            let again = case.launch(&steady()).await.unwrap();
            if same {
                assert_eq!(again.unwrap(), case.originals(), "{what}");
            } else {
                let why = again.unwrap_err();
                assert!(why.contains("only its stop is left"), "{what}: {why}");
            }
            assert_eq!(case.state(), kept, "{what}");
            assert_eq!(case.sent().0, 1, "{what}");
        }
    }
}

/// A broker that dies at any step of a launch, and the Pod it left changes
/// before the next broker looks. Still running, the Pod is planned as it is
/// pinned, and every later look has that same answer. Over, it is never
/// planned; once pinned, its stop ends its group and the generation closes,
/// and until then nothing is ended on a guess (68e53553, S4).
#[tokio::test]
async fn a_broker_lost_before_the_plan_finds_its_own_changed_pod_or_ends_the_launch() {
    for over in [false, true] {
        let (mut planned, mut ended, mut held) = (0, 0, 0);
        let mut at = 0;
        loop {
            let mut case = Case::new();
            let uid = case.plan.original_job["metadata"]["uid"].clone();
            case.plan.original_job["spec"]["selector"] =
                json!({"matchLabels":{"batch.kubernetes.io/controller-uid":uid}});
            let fault = Fault::at(Some(at), false);
            let first = case.launch(&fault).await;
            let last = fault.crossed.load(Ordering::SeqCst) <= at;
            assert!(first.is_none() || last);
            let moment = format!("step {at}, over {over}");
            let pinned = case.pinned();
            case.pod_becomes(|pod| {
                if over {
                    pod["status"]["phase"] = json!("Succeeded");
                }
            });
            if !case.exists() {
                // A CREATE that was reserved and did not land is held as
                // before. One that never was is still this launch's to send.
                let launch = &case.state()["launches"][case.plan.nonce.to_string()];
                let spent = launch["creation_started"] == true;
                let again = case.launch(&steady()).await.unwrap();
                assert_eq!(again.is_err(), spent, "{moment}");
                if spent {
                    assert!(case.stop(&steady()).await.unwrap().is_err(), "{moment}");
                    assert_eq!(case.ended(), Value::Null, "{moment}");
                    held += 1;
                }
            } else if !over {
                for _ in 0..2 {
                    let (job, pod) = case.launch(&steady()).await.unwrap().expect(&moment);
                    assert_eq!(case.pinned(), json!([job, pod]), "{moment}");
                    assert_eq!(
                        pod["metadata"]["uid"],
                        case.originals().1["metadata"]["uid"]
                    );
                    if !pinned.is_null() {
                        assert_eq!(case.pinned(), pinned, "{moment}");
                    }
                }
                planned += 1;
            } else {
                assert!(case.launch(&steady()).await.unwrap().is_err(), "{moment}");
                assert_eq!(case.pinned(), pinned, "{moment}");
                // Its Pod pinned or not, its Job is, and the stop ends it.
                let stopped = case.stop(&steady()).await.unwrap().expect(&moment);
                let unseen = stopped["original_pod_uid"].is_null();
                assert_eq!(unseen, pinned.is_null(), "{moment}");
                let gone = json!({"CollectorGone":{"deletion":stopped["invocation"]}});
                assert_eq!(case.ended(), gone, "{moment}");
                case.authority(&steady()).seal().await.expect(&moment);
                let why = case.launch(&steady()).await.unwrap().unwrap_err();
                assert!(why.contains("only its stop is left"), "{moment}: {why}");
                ended += 1;
            }
            assert!(case.sent().0 <= 1, "{moment}: a second CREATE was sent");
            if last {
                break;
            }
            at += 1;
        }
        assert!(held > 0 && (planned > 0) != over && (ended > 0) == over);
    }
}

/// A Job whose Pod was never pinned names no Pod to prove gone. Its stop ends
/// it once the Job is read absent and its Pods are listed whole and empty,
/// twice. Every other answer leaves the group open and says why, and the same
/// stop asked again, with nothing left, ends it (68e53553, S4).
#[tokio::test]
async fn a_collector_never_seen_running_is_ended_only_by_two_empty_lists_of_its_pods() {
    let pod = |uid: &str, owner: &str| json!({"metadata":{"name":uid,"uid":uid,"ownerReferences":[{"uid":owner}]},"status":{"phase":"Succeeded"}});
    let own = Case::new().plan.original_job["metadata"]["uid"].clone();
    let own = own.as_str().unwrap();
    let empty = || list("v1", "PodList", vec![]);
    let with = |pointer: &str, word: Value| {
        let mut list = empty();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        list.pointer_mut(parent).unwrap()[field] = word;
        answer(&list)
    };
    let pods = |pods: Vec<Value>| answer(&list("v1", "PodList", pods));
    let failed = |stdout: Vec<u8>| {
        Ok(Native {
            stdout,
            stderr: b"Error from server (Forbidden)".to_vec(),
            exit: Some(1),
        })
    };
    let whole = serde_json::to_vec(&empty()).unwrap();
    let listed = "still listed";
    let partial = "not a whole list";
    for (what, why, first, second) in [
        (
            "its one finished Pod",
            listed,
            Some(pods(vec![pod("a", own)])),
            None,
        ),
        (
            "two Pods",
            listed,
            Some(pods(vec![pod("a", own), pod("b", own)])),
            None,
        ),
        (
            "a Pod of another Job",
            listed,
            Some(pods(vec![pod("a", "another")])),
            None,
        ),
        (
            "a Pod on the second read",
            listed,
            None,
            Some(pods(vec![pod("a", own)])),
        ),
        (
            "no reply",
            "lost",
            Some(Err("synthetic lost reply".into())),
            None,
        ),
        (
            "no second reply",
            "lost",
            None,
            Some(Err("synthetic lost reply".into())),
        ),
        ("a refusal", "native exit", Some(failed(vec![])), None),
        (
            "a refusal over a whole list",
            "native exit",
            None,
            Some(failed(whole.clone())),
        ),
        (
            "cut short",
            "not JSON",
            Some(Ok(Native {
                stdout: whole[..whole.len() - 3].to_vec(),
                stderr: vec![],
                exit: Some(0),
            })),
            None,
        ),
        (
            "a first page",
            partial,
            Some(with("/metadata/continue", json!("next"))),
            None,
        ),
        (
            "items left over",
            partial,
            None,
            Some(with("/metadata/remainingItemCount", json!(1))),
        ),
        (
            "no revision",
            partial,
            Some(with("/metadata/resourceVersion", json!(""))),
            None,
        ),
        (
            "null items",
            partial,
            Some(with("/items", json!(null))),
            None,
        ),
        (
            "another kind",
            partial,
            None,
            Some(with("/kind", json!("JobList"))),
        ),
        (
            "a Status",
            partial,
            Some(answer(&not_found("pods", "pods"))),
            None,
        ),
    ] {
        let case = Case::unpinned().await;
        let authority = case.authority(&steady());
        let mut port = case.port(&steady());
        port.lists = [first, second].into();
        let said = case.stop_with(&authority, &mut port, &steady()).await;
        let said = said.unwrap().expect_err(what);
        assert!(said.contains(why), "{what}: {said}");
        assert!(said.contains("remains unproven"), "{what}: {said}");
        assert_eq!((case.ended(), case.sent()), (Value::Null, (1, 1)), "{what}");
        assert_eq!(authority.seal().await, Err(Refused), "{what}");
        let again = case.launch(&steady()).await.unwrap().unwrap_err();
        assert!(again.contains("only its stop is left"), "{what}: {again}");

        let ended = case.stop(&steady()).await.unwrap().expect(what);
        let gone = json!({"CollectorGone":{"deletion":ended["invocation"]}});
        assert_eq!((case.ended(), case.sent()), (gone, (1, 1)), "{what}");
        authority.seal().await.expect(what);
        let closure = authority.closure().await.unwrap();
        closure.validate_bound(&authority.policy()).expect(what);
        assert!(closure.collectors[0].pod.is_none());
    }

    // Empty lists prove nothing while the Job is there, its own or another
    // attempt's under the one name the run gives.
    for another in [false, true] {
        let case = Case::unpinned().await;
        let mut port = case.port(&Fault::at(Some(0), true));
        port.lists = [Some(answer(&empty())), Some(answer(&empty()))].into();
        if another {
            let mut cluster = case.cluster.lock().unwrap();
            cluster.job.as_mut().unwrap()["metadata"]["labels"] = json!({"another":"attempt"});
        }
        let said = case
            .stop_with(&case.authority(&steady()), &mut port, &steady())
            .await;
        let said = said.unwrap().unwrap_err();
        assert!(said.contains("remains unproven"), "{said}");
        assert_eq!(case.ended(), Value::Null);
        assert_eq!(port.lists.len(), 2, "listed before the Job was gone");
    }
}

/// The stop deletes, and then proves gone, one Job by the name and in the
/// namespace this launch declared. A kept Job of another one is refused before
/// its deletion is reserved, with its Pod pinned or not, and a launch pins no
/// such Job in the first place (review 6f4e7314 F1).
#[tokio::test]
async fn a_job_this_launch_did_not_declare_is_never_pinned_or_stopped() {
    for (field, wrong) in [
        ("/metadata/namespace", "elsewhere"),
        ("/metadata/name", "another"),
        ("/apiVersion", "batch/v2"),
        ("/kind", "CronJob"),
    ] {
        for pinned in [false, true] {
            let what = format!("{field}, Pod pinned: {pinned}");
            let case = if pinned {
                let case = Case::new();
                case.launch(&steady()).await.unwrap().unwrap();
                case
            } else {
                Case::unpinned().await
            };
            let nonce = case.plan.nonce.to_string();
            case.put(|state| {
                let launch = &mut state["launches"][&nonce];
                *launch["original_job"].pointer_mut(field).unwrap() = json!(wrong);
                if pinned {
                    *launch["originals"][0].pointer_mut(field).unwrap() = json!(wrong);
                }
            });
            let before = case.state();
            let why = case.stop(&steady()).await.unwrap().unwrap_err();
            assert!(why.contains("declared intent"), "{what}: {why}");
            assert_eq!(case.state(), before, "{what}: a deletion was reserved");
            assert_eq!((case.sent(), case.exists()), ((1, 0), true), "{what}");
        }

        let case = Case::new();
        let mut port = case.port(&steady());
        *port.originals.0.pointer_mut(field).unwrap() = json!(wrong);
        let made = case
            .launch_with(&case.authority(&steady()), &mut port, &steady())
            .await;
        let why = made.unwrap().unwrap_err();
        assert!(why.contains("declared intent"), "{field}: {why}");
        let launch = &case.state()["launches"][case.plan.nonce.to_string()];
        assert_eq!(launch["original_job"], Value::Null, "{field}");
    }
}

/// A 404 that is of something else, or that does not say of what it is, leaves
/// the group open and says so, and the same stop asked again ends it (review
/// 6f4e7314 F2).
#[tokio::test]
async fn a_404_that_does_not_name_the_collector_leaves_its_group_open() {
    for pinned in [false, true] {
        for (resource, plural) in [
            (scope::Resource::StoppedJob, "jobs"),
            (scope::Resource::StoppedPod, "pods"),
        ] {
            if !pinned && plural == "pods" {
                continue;
            }
            for (field, word) in [
                ("/details/name", json!("another")),
                ("/details/name", Value::Null),
                ("/details/kind", json!("secrets")),
                ("/details/group", json!("apps")),
                ("/apiVersion", Value::Null),
                ("/kind", json!("Job")),
                ("/status", json!("Success")),
            ] {
                let what = format!("{plural}{field} {word}, Pod pinned: {pinned}");
                let case = if pinned {
                    let case = Case::new();
                    case.launch(&steady()).await.unwrap().unwrap();
                    case
                } else {
                    Case::unpinned().await
                };
                let own = if plural == "jobs" {
                    &case.plan.original_job
                } else {
                    &case.plan.original_pod
                };
                let mut said = not_found(own["metadata"]["name"].as_str().unwrap(), plural);
                let (parent, last) = field.rsplit_once('/').unwrap();
                said.pointer_mut(parent).unwrap()[last] = word;
                case.cluster.lock().unwrap().says = Some((resource, said));
                let why = case.stop(&steady()).await.unwrap().unwrap_err();
                assert!(why.contains("remains unproven: "), "{what}: {why}");
                assert!(why.contains("404"), "{what}: {why}");
                assert_eq!((case.ended(), case.sent()), (Value::Null, (1, 1)), "{what}");
                let sealed = case.authority(&steady()).seal().await;
                assert_eq!(sealed, Err(Refused), "{what}");

                case.cluster.lock().unwrap().says = None;
                let ended = case.stop(&steady()).await.unwrap().expect(&what);
                let gone = json!({"CollectorGone":{"deletion":ended["invocation"]}});
                assert_eq!((case.ended(), case.sent()), (gone, (1, 1)), "{what}");
            }
        }
    }
}

/// The broker was away until the cluster had removed the finished Job. The Job
/// it pinned is gone and never planned, and its stop finds nothing to delete
/// and ends it. With no Job pinned the CREATE may still land, and nothing ends.
#[tokio::test]
async fn a_pinned_job_the_cluster_removed_is_over_and_its_stop_ends_it() {
    let case = Case::unpinned().await;
    *case.cluster.lock().unwrap() = Cluster {
        creates_sent: 1,
        ..Cluster::default()
    };
    let why = case.launch(&steady()).await.unwrap().unwrap_err();
    assert!(why.contains("only its stop is left"), "{why}");
    assert_eq!(case.ended(), Value::Null);
    let ended = case.stop(&steady()).await.unwrap().unwrap();
    let gone = json!({"CollectorGone":{"deletion":ended["invocation"]}});
    assert_eq!((case.ended(), case.sent()), (gone, (1, 1)));

    let unseen = Case::new();
    let mut port = unseen.port(&Fault::at(Some(0), true));
    let lost = unseen
        .launch_with(&unseen.authority(&steady()), &mut port, &steady())
        .await;
    assert!(lost.unwrap().is_err() && !unseen.exists());
    let why = unseen.stop(&steady()).await.unwrap().unwrap_err();
    assert!(why.contains("may still land"), "{why}");
    assert_eq!((unseen.ended(), unseen.sent()), (Value::Null, (1, 0)));
}

/// A collector whose stop was reserved is never planned, though its DELETE was
/// lost and its Pod still runs. Its own time limit ends the Pod, the cluster
/// removes the Job, and the stop ends the launch without a second DELETE.
#[tokio::test]
async fn a_collector_whose_stop_began_is_never_planned() {
    let case = Case::new();
    case.launch(&steady()).await.unwrap().unwrap();
    let mut port = case.port(&Fault::at(Some(0), true));
    let lost = case
        .stop_with(&case.authority(&steady()), &mut port, &steady())
        .await
        .unwrap();
    assert!(lost.is_err() && case.exists());
    for _ in 0..2 {
        let why = case.launch(&steady()).await.unwrap().unwrap_err();
        assert!(why.contains("only its stop is left"), "{why}");
        assert_eq!((case.ended(), case.sent()), (Value::Null, (1, 1)));
    }
    {
        let mut cluster = case.cluster.lock().unwrap();
        cluster.job = None;
        cluster.pod = None;
    }
    let ended = case.stop(&steady()).await.unwrap().unwrap();
    let gone = json!({"CollectorGone":{"deletion":ended["invocation"]}});
    assert_eq!((case.ended(), case.sent()), (gone, (1, 1)));
}

/// The plan's account is the cluster's own answer, read before the one CREATE
/// is spent: without one whole live account nothing is sent, and what is
/// answered afterwards names that account (68e53553 S4).
#[tokio::test]
async fn a_collector_without_its_live_account_is_never_created() {
    let mut case = Case::new();
    let own = case.compute.objects.clone();
    let account = |case: &mut Case, pointer: &str, word: Value| {
        for (resource, _, value) in &mut case.compute.objects {
            if *resource == scope::Resource::CollectorAccount {
                *value.pointer_mut(pointer).unwrap() = word.clone();
            }
        }
    };
    for (pointer, word) in [
        ("/metadata/name", json!("another-account")),
        ("/kind", json!("Pod")),
        ("/metadata/uid", json!("not-a-uid")),
        ("/metadata/uid", json!(Uuid::nil())),
        ("", json!(null)),
    ] {
        account(&mut case, pointer, word);
        assert!(case.launch(&steady()).await.unwrap().is_err(), "{pointer}");
        assert_eq!(case.sent().0, 0, "{pointer}");
        case.compute.objects = own.clone();
    }
    case.compute
        .objects
        .retain(|(resource, _, _)| *resource != scope::Resource::CollectorAccount);
    assert!(case.launch(&steady()).await.unwrap().is_err());
    assert_eq!(case.sent().0, 0);
    case.compute.objects = own;
    let fault = steady();
    let made = lifecycle::launch(
        &case.record,
        case.plan.compute_stop.as_ref(),
        case.reader(),
        &case.authority(&fault),
        &case.spec(),
        &mut case.port(&fault),
        &mut Retained::create(&fault).await,
        soon(),
    )
    .await
    .unwrap();
    assert_eq!(made.value(), serde_json::to_value(&case.plan).unwrap());
}

/// The proof that `record`'s writer stopped, as the real capture keeps it in
/// `records`, for the launch group's own tests.
pub(crate) async fn kept_stop(
    records: &scope::FileRecords,
    record: &scope::Record,
    nonce: Uuid,
) -> Value {
    let (job, pod) = super::stop::stopped(record);
    let name = |object: &Value| object["metadata"]["name"].as_str().unwrap().to_owned();
    let terminal = Metadata {
        run: Value::Null,
        credential: Value::Null,
        objects: vec![
            (scope::Resource::Job, name(&job), job),
            (scope::Resource::Pod, name(&pod), pod),
        ],
    };
    let proof = records
        .capture_stop(record, nonce, Arc::new(super::stop::Http(terminal)))
        .await
        .unwrap();
    serde_json::to_value(proof).unwrap()
}
/// The collector of `record`'s run, launched by the real `launch` against a
/// fake cluster and the caller's own generation. `again` finds the Job and Pod
/// an earlier call created, with a stop proof of its own.
pub(crate) async fn collector(
    records: &scope::FileRecords,
    record: &scope::Record,
    nonce: Uuid,
    authority: &dyn GenerationAuthority,
    again: bool,
) -> super::Launched {
    let proof: StopProof = serde_json::from_value(kept_stop(records, record, nonce).await).unwrap();
    let witness = image_witness();
    let spec = Spec {
        run: Uuid::parse_str(&record.prepared.run).unwrap(),
        nonce,
        workspace_uid: record.original_workspace["metadata"]["uid"]
            .as_str()
            .unwrap(),
        image_witness: &witness,
        trust_generation: authority.generation(),
    };
    let originals = collector_objects(&spec, Uuid::from_u128(12));
    let name = |object: &Value| object["metadata"]["name"].as_str().unwrap().to_owned();
    let (job, pod) = (name(&record.original_job), name(&record.original_pod));
    let workspace = record.original_workspace.clone();
    let metadata = Metadata {
        run: Value::Null,
        credential: Value::Null,
        objects: vec![
            (
                scope::Resource::StoppedJob,
                job.clone(),
                not_found(&job, "jobs"),
            ),
            (
                scope::Resource::StoppedPod,
                pod.clone(),
                not_found(&pod, "pods"),
            ),
            (scope::Resource::Workspace, name(&workspace), workspace),
            collector_account(),
        ],
    };
    let fault = steady();
    let mut cluster = Cluster::default();
    if again {
        cluster.job = Some(originals.0.clone());
        let mut pod = originals.1.clone();
        // The kubelet has written on it since it was pinned.
        pod["metadata"]["resourceVersion"] = json!("3");
        cluster.pod = Some(pod);
    }
    lifecycle::launch(
        record,
        Some(&proof),
        Arc::new(metadata),
        authority,
        &spec,
        &mut Port {
            lists: Lists::new(),
            cluster: Arc::new(Mutex::new(cluster)),
            originals,
            fault: fault.clone(),
            seals: None,
        },
        &mut Retained::create(&fault).await,
        soon(),
    )
    .await
    .unwrap()
}

/// Nothing is sent, so the one CREATE is not spent either.
#[tokio::test]
async fn a_spent_deadline_or_a_closed_generation_reserves_no_create() {
    let case = Case::new();
    let fault = steady();
    let late = lifecycle::launch(
        &case.record,
        case.plan.compute_stop.as_ref(),
        case.reader(),
        &case.authority(&fault),
        &case.spec(),
        &mut case.port(&fault),
        &mut Retained::create(&fault).await,
        tokio::time::Instant::now(),
    )
    .await;
    assert!(late.is_err());
    assert_eq!(case.sent().0, 0);
    let launched = case.launch(&fault).await.unwrap().unwrap();
    assert_eq!(launched, case.originals());
    assert_eq!(case.sent().0, 1);

    let closed = Case::new();
    closed.put(|state| state["closing"] = json!(true));
    assert!(closed.launch(&fault).await.unwrap().is_err());
    assert_eq!(closed.sent().0, 0);
}

/// The one CREATE is sent for the group the generation holds, or not at all
/// (68e53553, S4). Each row is a generation that cannot take this link.
#[tokio::test]
async fn a_collector_its_group_cannot_take_is_never_created() {
    let (run, other) = (Case::new().plan.run.to_string(), Uuid::from_u128(77));
    let group = |pointer: &str| format!("/compute_groups/{run}{pointer}");
    for (what, pointer, word) in [
        ("no group", "/compute_groups".to_owned(), json!({})),
        ("a group not sent", group("/attempt_started"), json!(false)),
        ("another nonce", group("/intent/nonce"), json!(other)),
        ("no nonce", group("/intent"), json!({})),
        ("another collector", group("/collector"), json!(other)),
        (
            "a group that ended",
            group("/resolution"),
            json!({"CollectionEnded":{"permit":other}}),
        ),
    ] {
        let case = Case::new();
        case.put(|state| *state.pointer_mut(&pointer).unwrap() = word);
        let before = case.state();
        for _ in 0..2 {
            let why = case.launch(&steady()).await.unwrap().unwrap_err();
            assert!(why.contains("link of the collector"), "{what}: {why}");
            assert_eq!(case.sent().0, 0, "{what}");
            assert_eq!(case.state(), before, "{what}");
        }
    }
    // The control: the same case unchanged is linked and created.
    let case = Case::new();
    case.launch(&steady()).await.unwrap().unwrap();
    assert_eq!((case.linked(), case.sent().0), (json!(case.plan.nonce), 1));
}

/// Two attempts at once make one link and one CREATE, and an attempt under
/// another nonce makes neither.
#[tokio::test]
async fn raced_and_foreign_attempts_leave_one_collector_to_the_group() {
    let mut case = Case::new();
    let fault = steady();
    let _ = tokio::join!(case.launch(&fault), case.launch(&fault));
    assert_eq!((case.linked(), case.sent().0), (json!(case.plan.nonce), 1));

    // The same run, its own stop proof and all, under a nonce of the caller's.
    case = Case::new();
    let (own, other) = (case.plan.nonce, Uuid::from_u128(78));
    let mut proof = serde_json::to_value(&case.plan.compute_stop).unwrap();
    proof["nonce"] = json!(other);
    case.plan.compute_stop = serde_json::from_value(proof).unwrap();
    case.plan.nonce = other;
    assert!(case.launch(&fault).await.unwrap().is_err());
    assert_eq!((case.linked(), case.sent().0), (Value::Null, 0));
    assert_ne!(own, other);
}

/// Why the link is made (68e53553, S4). A generation asked to close while a
/// run still owes its login takes that run's collector and no other, and once
/// its reader ended the group is over and the generation closes. A collector
/// the generation does not know as the group's leaves it open for ever.
#[tokio::test]
async fn a_generation_asked_to_close_still_collects_and_then_closes() {
    let case = Case::new();
    let authority = case.authority(&steady());
    assert_eq!(authority.seal().await, Err(Refused));
    case.launch(&steady()).await.unwrap().unwrap();
    assert_eq!(authority.seal().await, Err(Refused), "still to be read");
    read_once(&authority, case.plan.nonce).await;
    authority.seal().await.unwrap();
    let closure = authority.closure().await.unwrap();
    closure.validate_bound(&authority.policy()).unwrap();
    let groups = serde_json::to_value(&closure.compute_groups).unwrap();
    let group = &groups[case.plan.run.to_string()];
    assert_eq!(group["collector"], json!(case.plan.nonce));
    assert!(group["resolution"]["CollectionEnded"]["permit"].is_string());
}

/// The whole life in order, with the CREATE reply and the DELETE both lost.
/// Each authority is a new broker over the same saved state. The file store
/// itself is boss-jobs' to test: its serving owner digests the running
/// executable and refuses one over 512 MiB, which this crate's test binary
/// nearly is (497 MB, 2026-12-15).
#[tokio::test]
async fn native_collector_creation_is_durable_and_lost_reply_reentry_never_posts_twice() {
    for closes_during_create in [false, true] {
        let mut case = Case::new();
        let authority: Arc<dyn GenerationAuthority> = Arc::new(case.authority(&steady()));

        // A live original writer refuses before anything is registered or sent.
        let stopped = case.compute.clone();
        for (resource, _, value) in &mut case.compute.objects {
            if *resource == scope::Resource::StoppedPod {
                *value = case.record.original_pod.clone();
            }
        }
        let live = case
            .launch_with(authority.as_ref(), &mut case.port(&steady()), &steady())
            .await
            .unwrap();
        assert!(live.is_err());
        assert_eq!(case.sent().0, 0);
        case.compute = stopped;

        // CREATE lands and its reply is lost, with the Pod still Pending.
        let running = case.plan.original_pod["status"].clone();
        let mut port = case.port(&Fault::at(Some(1), true));
        port.originals.1["status"] = json!({"phase":"Pending"});
        port.seals = closes_during_create.then(|| authority.clone());
        let pending = case
            .launch_with(authority.as_ref(), &mut port, &steady())
            .await
            .unwrap();
        assert!(
            pending.is_err(),
            "a Pending Pod is not an original running one"
        );
        assert!(case.exists());
        assert_eq!(case.sent().0, 1);
        drop((port, authority));

        // A new broker reads the same state and finds the one Job. Closing the
        // generation during CREATE ends new authority, not this reconciliation.
        let authority: Arc<dyn GenerationAuthority> = Arc::new(case.authority(&steady()));
        case.cluster.lock().unwrap().pod.as_mut().unwrap()["status"] = running;
        for _ in 0..2 {
            let found = case
                .launch_with(authority.as_ref(), &mut case.port(&steady()), &steady())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(found, case.originals());
            assert_eq!(case.sent().0, 1);
        }

        // The collection is over, so only the stop holds the seal from here.
        read_once(authority.as_ref(), case.plan.nonce).await;

        // DELETE is sent and lost before it lands: no absence, no completion.
        let mut port = case.port(&Fault::at(Some(0), true));
        port.seals = Some(authority.clone());
        let unknown = case
            .stop_with(authority.as_ref(), &mut port, &steady())
            .await
            .unwrap();
        assert!(unknown.is_err());
        assert_eq!(case.sent(), (1, 1));
        assert!(authority.seal().await.is_err());
        {
            let mut cluster = case.cluster.lock().unwrap();
            cluster.job = None;
            cluster.pod = None;
        }
        let mut port = case.port(&steady());
        let ended = case
            .stop_with(authority.as_ref(), &mut port, &steady())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended["absence_rounds"].as_array().unwrap().len(), 2);
        let again = case
            .stop_with(authority.as_ref(), &mut port, &steady())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again, ended, "the protected completion is the answer");
        assert_eq!(case.sent(), (1, 1));
        authority.seal().await.unwrap();
        assert_eq!(authority.closure().await.unwrap().collectors.len(), 1);
    }
}

#[tokio::test]
async fn compute_absence_without_its_retained_termination_cannot_admit_collection() {
    let (record, mut plan, caller, identity, metadata) = fixture();
    plan.compute_stop = None;
    assert!(
        attest(&record, &plan, &caller, &identity, &metadata)
            .await
            .is_err(),
        "a Job and Pod 404 alone cannot prove the original writer stopped"
    );
    let mut older = serde_json::to_value(&plan).unwrap();
    older.as_object_mut().unwrap().remove("compute_stop");
    let older: Plan = serde_json::from_value(older).unwrap();
    assert!(older.compute_stop.is_none());
}

#[tokio::test]
async fn native_terminal_proof_requires_complete_matching_http_originals() {
    use base64::Engine;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let (record, mut plan, caller, identity, metadata) = fixture();
    let mut proof = serde_json::to_value(plan.compute_stop.as_ref().unwrap()).unwrap();
    for key in ["job", "pod"] {
        let body = serde_json::to_vec(&proof[key]["result"]["Ok"]).unwrap();
        proof[key]["original"] = json!({"kind":"http","status":200,"complete":true,"error":null,
            "headers":[{"name":"content-type","value_base64":encode(b"application/json")}],
            "body_base64":encode(&body)});
    }
    let parsed = |proof: &Value| serde_json::from_value::<StopProof>(proof.clone()).unwrap();
    plan.compute_stop = Some(parsed(&proof));
    assert!(
        attest(&record, &plan, &caller, &identity, &metadata)
            .await
            .is_ok()
    );
    for (path, value) in [
        ("/job/original/status", json!(403)),
        ("/job/original/complete", json!(false)),
        ("/job/original/error", json!("synthetic read refusal")),
        ("/job/original/headers", Value::Null),
        ("/job/original/headers", json!([{"name":"x-original"}])),
        ("/job/original/body_base64", json!("e30=")),
        ("/pod/original/body_base64", json!("not base64")),
        ("/pod/original/kind", json!("port-result")),
        ("/pod/result", json!({"Err":"Unavailable"})),
        ("/schema", json!(2)),
        ("/run", json!(Uuid::new_v4())),
        ("/nonce", json!(Uuid::new_v4())),
        ("/workspace_uid", json!("another-workspace")),
        ("/clock", Value::Null),
        ("/clock/boot_id", json!("another-boot")),
    ] {
        let mut invalid = proof.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        plan.compute_stop = Some(parsed(&invalid));
        assert!(
            attest(&record, &plan, &caller, &identity, &metadata)
                .await
                .is_err(),
            "{path}"
        );
    }
}

/// Review 56999fb4 F1 (68e53553, S4): a port-result original is only the
/// judged value written down twice, with no bytes the cluster sent, so it can
/// never prove the original writer stopped. The same Job and Pod judged from
/// complete HTTP originals pass; with port-result originals whose recorded
/// result matches exactly, the proof is refused.
#[tokio::test]
async fn a_stop_proof_is_refused_unless_both_originals_are_real_http_responses() {
    use base64::Engine;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let (record, mut plan, caller, identity, metadata) = fixture();
    let mut proof = serde_json::to_value(plan.compute_stop.as_ref().unwrap()).unwrap();
    let parsed = |proof: &Value| serde_json::from_value::<StopProof>(proof.clone()).unwrap();
    for key in ["job", "pod"] {
        let body = serde_json::to_vec(&proof[key]["result"]["Ok"]).unwrap();
        proof[key]["original"] = json!({"kind":"http","status":200,"complete":true,"error":null,
            "headers":[{"name":"content-type","value_base64":encode(b"application/json")}],
            "body_base64":encode(&body)});
    }
    plan.compute_stop = Some(parsed(&proof));
    assert!(
        attest(&record, &plan, &caller, &identity, &metadata)
            .await
            .is_ok(),
        "control: the same Job and Pod from complete HTTP originals prove the stop"
    );
    for keys in [&["job"][..], &["pod"], &["job", "pod"]] {
        let mut ported = proof.clone();
        for key in keys {
            let result = ported[*key]["result"].clone();
            ported[*key]["original"] = json!({"kind":"port-result","result":result});
        }
        plan.compute_stop = Some(parsed(&ported));
        assert!(
            attest(&record, &plan, &caller, &identity, &metadata)
                .await
                .is_err(),
            "a port-result original for {keys:?} carries no cluster response"
        );
    }
}
