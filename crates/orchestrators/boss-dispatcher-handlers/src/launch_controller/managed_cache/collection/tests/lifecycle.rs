//! One collector's native life against a cluster that loses replies and a
//! broker that dies at every step (68e53553). No test here reaches a cluster.
use super::super::super::collector::{Spec, lifecycle, stop::StopProof};
use super::*;
use crate::launch_controller::journal::FileJournal;
use crate::launch_controller::{Effect, Journal, Native, Transport};
use boss_jobs::credentials::generation::{
    ClockFact, Closure, Deletion, Generation, GenerationAuthority, Policy, Refused,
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
    async fn register(&self, launch: Uuid, intent: Value) -> Result<(), Refused> {
        self.change(|s| s.register(launch, intent)).await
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
}
fn not_found(name: &str, plural: &str) -> Value {
    json!({"apiVersion":"v1","kind":"Status","reason":"NotFound","code":404,"details":{"name":name,"kind":plural}})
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
struct Port {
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
                assert_eq!(intent["spec"], self.originals.0["spec"]);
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
                    let job = cluster.job.as_ref().unwrap();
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
        let state = Generation::new(Uuid::from_u128(1), plan.trust_generation);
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
            .await;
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
        let (job, pod) = self.originals();
        fault
            .run(lifecycle::stop(
                &self.spec(),
                &job,
                &pod,
                self.reader(),
                authority,
                port,
                &mut journal,
                soon(),
            ))
            .await
    }
    fn sent(&self) -> (usize, usize) {
        let cluster = self.cluster.lock().unwrap();
        (cluster.creates_sent, cluster.deletes_sent)
    }
    fn exists(&self) -> bool {
        self.cluster.lock().unwrap().job.is_some()
    }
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
    for reply_only in [false, true] {
        let mut unproven = 0;
        let mut at = 0;
        loop {
            let case = Case::new();
            case.launch(&steady()).await.unwrap().unwrap();
            let fault = Fault::at(Some(at), reply_only);
            let first = case.stop(&fault).await;
            if fault.crossed.load(Ordering::SeqCst) <= at {
                first.unwrap().unwrap();
                break;
            }
            let moment = format!("step {at}, reply_only {reply_only}");
            let again = case.stop(&steady()).await.unwrap();
            if case.exists() {
                assert!(again.is_err(), "{moment}: completed a live collector");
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
            assert_eq!(case.stop(&steady()).await.unwrap().unwrap(), ended);
            assert!(case.sent().1 <= 1, "{moment}: a second DELETE was sent");
            case.authority(&steady()).seal().await.expect(&moment);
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

/// Pinned originals are evidence. A Pod that moved on is refused, not adopted.
#[tokio::test]
async fn a_changed_pod_never_replaces_the_pinned_original() {
    let case = Case::new();
    case.launch(&steady()).await.unwrap().unwrap();
    let pinned = case.disk.0.lock().unwrap().clone();
    case.cluster.lock().unwrap().pod.as_mut().unwrap()["metadata"]["resourceVersion"] = json!("3");
    assert!(case.launch(&steady()).await.unwrap().is_err());
    assert!(*case.disk.0.lock().unwrap() == pinned);
    assert_eq!(case.sent().0, 1);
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
    closed.authority(&fault).seal().await.unwrap();
    assert!(closed.launch(&fault).await.unwrap().is_err());
    assert_eq!(closed.sent().0, 0);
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
