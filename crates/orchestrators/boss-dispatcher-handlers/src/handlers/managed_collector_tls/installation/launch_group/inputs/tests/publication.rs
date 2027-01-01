//! What an ended group may be published by (68e53553 S4). The group is a real
//! one: reserved, answered, recorded, its collector launched by the real
//! `launch`, and its one read admitted by a signed token and ended in the
//! generation's own store.
use super::super::super::tests::signed_group_authority;
use super::super::publication::{PublicationContext, current_producer};
use super::records::{Running, value};
use super::reservation::{Reserving, contents};
use super::*;
use crate::launch_controller::managed_cache::{
    collection::tests::lifecycle::collector,
    ipc::tests::{signed_claims, trusted},
};
use boss_jobs::credentials::{
    broker_stage::Terms,
    generation::{ClockFact, GenerationAuthority, files::ServingAuthority},
};
use std::collections::BTreeMap;

fn terms() -> Terms {
    Terms {
        issuer: "https://issuer.invalid".into(),
        audience: "boss-managed-cache-collection".into(),
        namespace: "boss-dev".into(),
        service_account: "boss-managed-cache-collector".into(),
    }
}
/// A group and the generation it ran in.
pub(super) struct Collection {
    pub(super) running: Running,
    pub(super) serving: Arc<ServingAuthority>,
    /// The group's own nonce, which its collector is launched under.
    nonce: uuid::Uuid,
    pod: Value,
}
impl Collection {
    /// Launched and never read: what `end` then finishes.
    async fn launched() -> Self {
        Self::launched_with(|_| ()).await
    }
    /// The same, its group's intent changed before anything was kept of it.
    async fn launched_with(alter: impl FnOnce(&mut Value)) -> Self {
        let launch = Reserving::new().await;
        let serving = signed_group_authority(&launch.store, terms(), trusted()).await;
        let authority: Arc<dyn GenerationAuthority> = serving.clone();
        let (plan, _) = launch
            .admitted()
            .await
            .plan_group(authority.clone())
            .await
            .unwrap();
        let mut original: Value = serde_json::from_slice(&plan.0.original).unwrap();
        alter(&mut original["intent"]);
        let nonce = serde_json::from_value(original["intent"]["nonce"].clone()).unwrap();
        let group = Group::reserve(
            launch.store.clone(),
            launch.owner.clone(),
            launch.request.run,
            nonce,
            original["intent"].take(),
            authority.clone(),
        )
        .await
        .ok()
        .unwrap();
        let running = Running {
            launch,
            authority,
            group: Arc::new(group),
        }
        .created()
        .await;
        let record = running.keep(running.observed()).await.unwrap();
        running.group.write_run_file().await.unwrap();
        let reader = running.reader().await;
        let launched = collector(&reader, &record, nonce, serving.as_ref(), false).await;
        let pod = launched.value()["original_pod"].clone();
        Self {
            running,
            serving,
            nonce,
            pod,
        }
    }
    pub(super) async fn ended() -> Self {
        let collection = Self::launched().await;
        collection.end().await;
        collection
    }
    /// The collector's one read, admitted by its own token and finished.
    async fn end(&self) {
        let permit = uuid::Uuid::new_v4();
        self.begin(permit).await;
        let completion = json!({"invocation":permit,"body_finished":true});
        self.serving.finish(permit, completion).await.unwrap();
    }
    async fn begin(&self, permit: uuid::Uuid) {
        let (terms, now) = (terms(), ClockFact::authentication_wall().unwrap());
        let (now, account) = (now.unix_seconds, uuid::Uuid::from_u128(12));
        let token = signed_claims(&json!({"iss":terms.issuer,"aud":[terms.audience],
            "sub":format!("system:serviceaccount:{}:{}", terms.namespace, terms.service_account),
            "iat":now,"nbf":now,"exp":now+300,
            "kubernetes.io":{"namespace":terms.namespace,
                "serviceaccount":{"name":terms.service_account,"uid":account},
                "pod":{"uid":self.pod["metadata"]["uid"]}}}));
        let original = json!({"invocation":permit,"token":token});
        let (serving, launch) = (&self.serving, self.nonce);
        serving.admit(launch, permit, original).await.unwrap();
        serving.begin(launch, permit, permit).await.unwrap();
    }
    pub(super) async fn context(&self) -> Result<PublicationContext, Unretained> {
        self.context_of(
            self.serving.clone(),
            self.running.launch.metadata.clone(),
            || 0,
        )
        .await
    }
    async fn context_of(
        &self,
        serving: Arc<ServingAuthority>,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64,
    ) -> Result<PublicationContext, Unretained> {
        self.context_for(&self.running.launch.caller, serving, metadata, clock)
            .await
    }
    async fn context_for(
        &self,
        caller: &ipc::Caller,
        serving: Arc<ServingAuthority>,
        metadata: Arc<dyn crate::launch_metadata::Metadata>,
        clock: impl Fn() -> i64,
    ) -> Result<PublicationContext, Unretained> {
        let launch = &self.running.launch;
        launch
            .store
            .publication_context(
                launch.owner.clone(),
                serving,
                signed(caller),
                launch.request.run,
                metadata,
                clock,
            )
            .await
    }
    /// Every file of the protected root and its metadata directory.
    fn files(&self) -> [BTreeMap<String, String>; 2] {
        [
            contents(&self.running.launch.root),
            contents(&self.running.metadata()),
        ]
    }
    /// Refused with nothing written. Answers what it was refused with.
    async fn refused_unwritten(&self, why: &str) {
        let before = self.files();
        assert_eq!(
            self.context().await.err(),
            Some(Unretained::Nothing),
            "{why}"
        );
        assert_eq!(self.files(), before, "{why}");
    }
}

/// The capability used as today's serving owner must have today's producer:
/// a broker that restarted is another incarnation, in both directions.
#[tokio::test]
async fn publication_active_generation_requires_the_current_producer_incarnation() {
    let store = crate::handlers::managed_collector_tls::tests::launch_group_fixture().await;
    let owner = store.serving_owner().await.unwrap();
    let producer = store.owner_incarnation(&owner).await.unwrap();
    let mut next = producer.pod().clone();
    let ended = (boss_clock_client::wall_now() + chrono::Duration::seconds(1)).to_rfc3339();
    let status = &mut next["status"]["containerStatuses"][0];
    let first = status.clone();
    status["restartCount"] = json!(1);
    status["containerID"] = json!("synthetic://successor");
    status["state"]["running"]["startedAt"] = json!(ended);
    status["lastState"] = json!({"terminated":{"containerID":first["containerID"],
        "startedAt":first["state"]["running"]["startedAt"],"finishedAt":ended,"exitCode":0}});
    let successor = producer.successor(next).unwrap();
    current_producer(&producer, &producer).unwrap();
    assert!(current_producer(&producer, &successor).is_err());
    assert!(current_producer(&successor, &producer).is_err());
}

/// The whole group is read back, one admission is kept, and nothing else is
/// written or changed. While the context is held, so is the installation.
#[tokio::test]
async fn an_ended_group_is_read_back_whole_beside_one_fresh_admission() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let before = collection.files();
    let context = collection.context().await.unwrap();

    let kept = collection.running.group.record().await.unwrap().unwrap();
    assert_eq!(value(&context.ended.record), value(&kept));
    assert_eq!(context.ended.completed.group(), launch.request.run);
    assert_eq!(context.ended.completed.collector(), launch.request.nonce);
    assert_eq!(
        context.ended.original.generation,
        collection.serving.generation()
    );

    let mut after = collection.files();
    let admission = after[0].remove(&context.qualification.name);
    assert_eq!(admission.as_ref(), Some(&context.qualification.sha256));
    assert_eq!(after, before);

    // It answers for its caller only until that caller's token expires.
    let expires_at = launch.caller.expires_at;
    context.check_fresh(expires_at - 1).unwrap();
    assert!(context.check_fresh(expires_at).is_err());

    // Held, it keeps the installation and the generation from anyone else.
    let store = launch.store.clone();
    let generation = collection.serving.generation();
    drop(collection);
    let served = async || {
        let generation = store.generation_authority(generation).await.unwrap();
        generation.serving(terms(), trusted()).is_ok()
    };
    assert!(store.serving_owner().await.is_err());
    assert!(!served().await);
    drop(context);
    store.serving_owner().await.unwrap();
    assert!(served().await);
}

/// A collection that was only launched, and one still being read, have not
/// ended.
#[tokio::test]
async fn a_group_whose_read_has_not_ended_is_refused_unwritten() {
    let collection = Collection::launched().await;
    collection.refused_unwritten("never read").await;
    let permit = uuid::Uuid::new_v4();
    collection.begin(permit).await;
    collection.refused_unwritten("being read").await;
    let completion = json!({"invocation":permit,"body_finished":true});
    collection.serving.finish(permit, completion).await.unwrap();
    collection.context().await.unwrap();
}

/// The group's generation is history. The one that must be served now is any
/// this installation's broker reserved, and no other's.
#[tokio::test]
async fn a_later_generation_of_this_installation_serves_and_a_foreign_one_does_not() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let later = signed_group_authority(&launch.store, terms(), trusted()).await;
    let context = collection
        .context_of(later.clone(), launch.metadata.clone(), || 0)
        .await
        .unwrap();
    assert_ne!(context.ended.original.generation, later.generation());

    let foreign = Reserving::new().await;
    let foreign = signed_group_authority(&foreign.store, terms(), trusted()).await;
    let before = collection.files();
    let refused = collection
        .context_of(foreign, launch.metadata.clone(), || 0)
        .await;
    assert_eq!(refused.err(), Some(Unretained::Nothing));
    assert_eq!(collection.files(), before);
}

/// Any part of the group lost or changed is a refusal, and nothing is
/// written for it.
#[tokio::test]
async fn a_group_with_a_part_lost_or_changed_is_refused_unwritten() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let run = launch.request.run;
    let kept = contents(&launch.root);
    let mut parts = kept
        .into_keys()
        .filter(|name| name.contains(&run.to_string()))
        .map(|name| launch.root.join(name))
        .collect::<Vec<_>>();
    // The intent, two attempts, two replies, the observation, the record.
    assert_eq!(parts.len(), 7, "{parts:?}");
    parts.push(collection.running.metadata().join(format!("{run}.json")));
    for part in &parts {
        let whole = std::fs::read(part).unwrap();
        let aside = part.with_extension("aside");
        std::fs::rename(part, &aside).unwrap();
        collection
            .refused_unwritten(&format!("{part:?} lost"))
            .await;
        std::fs::rename(&aside, part).unwrap();
        std::fs::write(part, &whole[..whole.len() - 1]).unwrap();
        collection
            .refused_unwritten(&format!("{part:?} cut short"))
            .await;
        std::fs::write(part, &whole).unwrap();
    }
    let file = parts.last().unwrap();
    let mut other: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    other["prompt_sha256"] = json!("f".repeat(64));
    let whole = std::fs::read(file).unwrap();
    std::fs::write(file, serde_json::to_vec(&other).unwrap()).unwrap();
    collection
        .refused_unwritten("another record's run file")
        .await;
    std::fs::write(file, whole).unwrap();
    collection.context().await.unwrap();
}

/// Rewritten whole, so that every file agrees with every other, a group is
/// still not the one its generation registered.
#[tokio::test]
async fn a_group_rewritten_consistently_is_refused_by_its_generation() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let run = launch.request.run;
    let mut group: Value = serde_json::from_slice(&collection.running.group.original).unwrap();
    group["intent"]["admission"]["sha256"] = json!("f".repeat(64));
    let group = serde_json::to_vec(&group).unwrap();
    for name in ["", "-workspace-attempt", "-job-attempt"] {
        std::fs::write(
            launch.root.join(format!("launch-group-{run}{name}.json")),
            &group,
        )
        .unwrap();
    }
    let record = launch.root.join(collection.running.file());
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    kept["group_sha256"] = json!(crate::launch_controller::hash(&group));
    std::fs::write(&record, serde_json::to_vec(&kept).unwrap()).unwrap();
    collection.refused_unwritten("rewritten").await;
}

/// A group whose nonce is not the one its command was asked for under.
#[tokio::test]
async fn a_group_under_another_nonce_than_its_request_is_refused_unwritten() {
    let other = json!(uuid::Uuid::from_u128(77));
    let collection = Collection::launched_with(|intent| intent["nonce"] = other).await;
    collection.end().await;
    collection.refused_unwritten("nonce").await;
}

/// A lease its own request does not make, though every kept file agrees.
#[tokio::test]
async fn a_group_whose_intent_names_another_lease_is_refused_unwritten() {
    for key in ["cache_generation", "principal", "nonce"] {
        let altered = |intent: &mut Value| intent["lease_binding"][key] = json!("another");
        let collection = Collection::launched_with(altered).await;
        collection.end().await;
        collection.refused_unwritten(key).await;
    }
}

/// Today's admission is of the command the group ran, in full. A refusal
/// here comes after the admission was kept, and says so.
#[tokio::test]
async fn an_admission_that_is_not_the_groups_own_is_kept_and_named() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let kept = async |metadata: Arc<Metadata>, clock: &dyn Fn() -> i64, why: &str| {
        let mut before = collection.files();
        let refused = collection
            .context_of(collection.serving.clone(), metadata, clock)
            .await;
        let Some(Unretained::Kept(name)) = refused.err() else {
            panic!("{why}");
        };
        let after = collection.files();
        let sha256 = after[0].get(&name).unwrap().clone();
        assert!(before[0].insert(name.clone(), sha256).is_none(), "{why}");
        assert_eq!(after, before, "{why}");
        let bytes = std::fs::read(launch.root.join(name)).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["eligible"].clone()
    };
    let expires_at = launch.caller.expires_at;

    // Admitted, but the run names another observer since.
    let mut metadata = (*launch.metadata).clone();
    let expectation = "/steps/0/metadata/worker_start_expectation/observer";
    *metadata.run.pointer_mut(expectation).unwrap() = json!("another-observer");
    metadata.run["metadata"]["cluster_launch_intent"]["launched_by"] = json!("another-observer");
    let eligible = kept(Arc::new(metadata), &|| 0, "observer").await;
    assert_eq!(eligible, json!(true));

    // Admitted, and the caller's token ran out right after.
    let reads = std::cell::Cell::new(0);
    let clock = || {
        reads.set(reads.get() + 1);
        if reads.get() > 2 { expires_at } else { 0 }
    };
    let eligible = kept(launch.metadata.clone(), &clock, "expired after").await;
    assert_eq!((eligible, reads.get()), (json!(true), 3));

    // Not admitted at all.
    let eligible = kept(launch.metadata.clone(), &|| expires_at, "expired").await;
    assert_eq!(eligible, json!(false));
    let mut metadata = (*launch.metadata).clone();
    metadata.run["status"] = json!("closed");
    let eligible = kept(Arc::new(metadata), &|| 0, "closed run").await;
    assert_eq!(eligible, json!(false));

    // Admitted under bindings installed since the group ran.
    let mut next = launch.binding.clone();
    next.binary_version = "installed since".into();
    install(&launch.root, &next);
    let eligible = kept(launch.metadata.clone(), &|| 0, "bindings").await;
    assert_eq!(eligible, json!(true));
}

/// Another Pod of the dev session, or the same Pod under another account,
/// is admitted for this run when the cluster and the run both say so. It is
/// not the caller this group ran for.
#[tokio::test]
async fn a_caller_that_is_not_the_groups_own_is_refused() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let other = uuid::Uuid::from_u128(99);
    for (index, resource) in [(0, "pod"), (1, "account")] {
        let mut metadata = (*launch.metadata).clone();
        metadata.objects[index].2["metadata"]["uid"] = json!(other);
        let mut caller = ipc::Caller {
            pod_name: launch.caller.pod_name.clone(),
            ..launch.caller
        };
        if index == 0 {
            caller.pod_uid = other;
            metadata.run["metadata"]["cluster_launch_intent"]["controller"]["pod_uid"] =
                json!(other);
        } else {
            caller.service_account_uid = other;
        }
        let refused = collection
            .context_for(
                &caller,
                collection.serving.clone(),
                Arc::new(metadata),
                || 0,
            )
            .await;
        let Some(Unretained::Kept(name)) = refused.err() else {
            panic!("{resource}");
        };
        let bytes = std::fs::read(launch.root.join(name)).unwrap();
        let admission: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(admission["eligible"], json!(true), "{resource}");
    }
}

/// Replaces the generation's serving lock during the admission's reads.
struct Displacing {
    base: Arc<Metadata>,
    lock: std::path::PathBuf,
}
#[async_trait]
impl crate::launch_metadata::Metadata for Displacing {
    async fn run(&self, id: uuid::Uuid) -> Result<Value, CacheError> {
        self.base.run(id).await
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        let bytes = std::fs::read(&self.lock).unwrap();
        let next = self.lock.with_extension("next");
        std::fs::copy(&self.lock, &next).unwrap();
        std::fs::write(&next, bytes).unwrap();
        std::fs::rename(next, &self.lock).unwrap();
        self.base.credential(id).await
    }
    async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError> {
        self.base.native(resource, name).await
    }
}

/// The generation's served lock is the live one, judged again after the
/// cluster was read: an owner displaced meanwhile gets no context.
#[tokio::test]
async fn a_serving_owner_displaced_during_the_admission_is_refused() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let generation = format!("generation-{}", collection.serving.generation());
    let lock = launch.root.join(generation).join("serving.lock");
    let base = launch.metadata.clone();
    let refused = collection
        .context_of(
            collection.serving.clone(),
            Arc::new(Displacing { base, lock }),
            || 0,
        )
        .await;
    assert!(matches!(refused.err(), Some(Unretained::Kept(_))));
    // Displaced already, it is refused before anything is written.
    collection.refused_unwritten("displaced").await;
}

/// The lease the group's intent names, bound to the Pod its record keeps.
fn leased(context: &PublicationContext) -> Value {
    let named = &context.ended.original.intent["lease_binding"];
    let pod = &context.ended.record.original_pod;
    json!({"installed":{"credential":named["credential"],"issuer":named["issuer"],
            "principal":named["principal"],"generation":named["cache_generation"],
            "renewal_owner":context.ended.record.bindings.renewal_owner},
        "run":named["run"],"nonce":named["nonce"],
        "binding":{"job_uid":context.ended.record.original_job["metadata"]["uid"],
            "pod":pod["metadata"]["name"],"pod_uid":pod["metadata"]["uid"],
            "container_id":pod["status"]["containerStatuses"][0]["containerID"]}})
}

/// Any one word of the lease changed, and it is another group's or nobody's.
#[tokio::test]
async fn only_the_groups_own_bound_lease_is_its_lease() {
    let collection = Collection::ended().await;
    let context = collection.context().await.unwrap();
    let judged = |lease: Value| {
        let lease: crate::launch_controller::managed_cache::Lease =
            serde_json::from_value(lease).unwrap();
        context.ended.check_lease(&lease)
    };
    judged(leased(&context)).unwrap();
    let other = json!(uuid::Uuid::from_u128(77));
    for pointer in [
        "/run",
        "/nonce",
        "/installed/credential",
        "/installed/issuer",
        "/installed/principal",
        "/installed/generation",
        "/binding/job_uid",
        "/binding/pod",
        "/binding/pod_uid",
        "/binding/container_id",
        "/binding",
    ] {
        let mut altered = leased(&context);
        *altered.pointer_mut(pointer).unwrap() = match pointer {
            "/binding" => Value::Null,
            _ => other.clone(),
        };
        assert!(judged(altered).is_err(), "{pointer}");
    }
}

/// Asked again after a wait, the same group answers under a second kept
/// admission, and holds what the first one held.
#[tokio::test]
async fn a_context_is_judged_again_whole_for_a_caller_that_presents_its_token_again() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let context = collection.context().await.unwrap();
    let first = context.qualification.name.clone();
    let lease = leased(&context);
    let before = collection.files();
    let again = context
        .requalify(signed(&launch.caller), launch.metadata.clone(), || 0)
        .await
        .unwrap();
    assert_ne!(again.qualification.name, first);
    let mut after = collection.files();
    let admission = after[0].remove(&again.qualification.name);
    assert_eq!(admission.as_ref(), Some(&again.qualification.sha256));
    assert_eq!(after, before);
    let lease = serde_json::from_value(lease).unwrap();
    again.ended.check_lease(&lease).unwrap();

    let store = launch.store.clone();
    drop(collection);
    assert!(store.serving_owner().await.is_err());
    drop(again);
    store.serving_owner().await.unwrap();
}

/// What changed during the wait is seen: the run closed, the token ran out,
/// the generation's serving owner displaced.
#[tokio::test]
async fn a_context_that_no_longer_holds_is_refused_when_asked_again() {
    let collection = Collection::ended().await;
    let launch = &collection.running.launch;
    let mut closed = (*launch.metadata).clone();
    closed.run["status"] = json!("closed");
    let expires_at = launch.caller.expires_at;
    for (metadata, now, why) in [
        (Arc::new(closed), 0, "closed run"),
        (launch.metadata.clone(), expires_at, "expired"),
    ] {
        let context = collection.context().await.unwrap();
        let refused = context
            .requalify(signed(&launch.caller), metadata, || now)
            .await;
        assert!(matches!(refused.err(), Some(Unretained::Kept(_))), "{why}");
    }
    let context = collection.context().await.unwrap();
    let generation = format!("generation-{}", collection.serving.generation());
    let lock = launch.root.join(generation).join("serving.lock");
    let next = lock.with_extension("next");
    std::fs::copy(&lock, &next).unwrap();
    std::fs::rename(next, &lock).unwrap();
    let before = collection.files();
    let refused = context
        .requalify(signed(&launch.caller), launch.metadata.clone(), || 0)
        .await;
    assert_eq!(refused.err(), Some(Unretained::Nothing));
    assert_eq!(collection.files(), before);
}

/// The run's record and file replaced during the wait by ones that agree
/// with everything kept but name another container: a group a first asking
/// would take, and not the one this context was made of.
#[tokio::test]
async fn a_group_recorded_anew_during_the_wait_is_not_the_contexts_group() {
    let collection = Collection::ended().await;
    let running = &collection.running;
    let launch = &running.launch;
    let context = collection.context().await.unwrap();
    let run = launch.request.run;
    std::fs::remove_file(launch.root.join(running.file())).unwrap();
    std::fs::remove_file(running.metadata().join(format!("{run}.json"))).unwrap();
    let container = "/items/0/status/containerStatuses/0/containerID";
    let observed = running.observed_with(container, json!("containerd://two"));
    running.keep(observed).await.unwrap();
    running.group.write_run_file().await.unwrap();
    let refused = context
        .requalify(signed(&launch.caller), launch.metadata.clone(), || 0)
        .await;
    assert!(matches!(refused.err(), Some(Unretained::AnotherGroup(_))));
    collection.context().await.unwrap();
}

/// The generation's kept words about this group, changed as `alter` says.
fn regenerated(collection: &Collection, alter: impl FnOnce(&mut Value)) {
    let generation = format!("generation-{}", collection.serving.generation());
    let root = collection.running.launch.root.join(generation);
    let json = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap()
    };
    let mut pointer = json("state.json");
    let snapshot = format!("snapshot-{}.json", pointer["revision"].as_str().unwrap());
    let mut state = json(&snapshot);
    alter(&mut state);
    let bytes = serde_json::to_vec(&state).unwrap();
    pointer["sha256"] = json!(crate::launch_controller::hash(&bytes));
    std::fs::write(root.join(snapshot), bytes).unwrap();
    std::fs::write(
        root.join("state.json"),
        serde_json::to_vec(&pointer).unwrap(),
    )
    .unwrap();
}

/// The intent, the permit and the finished read each changed alone during the
/// wait, with every kept file agreeing with the change: a first asking takes
/// the group, and the context made before says it is another (review ba0d76b7
/// A1, A4).
#[tokio::test]
async fn a_group_whose_read_is_told_otherwise_since_is_not_the_contexts_group() {
    for change in ["intent", "permit", "completion"] {
        let collection = Collection::ended().await;
        let launch = &collection.running.launch;
        let run = launch.request.run;
        let context = collection.context().await.unwrap();
        let mut group: Value = serde_json::from_slice(&collection.running.group.original).unwrap();
        if change == "intent" {
            group["intent"]["admission"]["sha256"] = json!("f".repeat(64));
            let group = serde_json::to_vec(&group).unwrap();
            for name in ["", "-workspace-attempt", "-job-attempt"] {
                let name = format!("launch-group-{run}{name}.json");
                std::fs::write(launch.root.join(name), &group).unwrap();
            }
            let record = launch.root.join(collection.running.file());
            let mut kept: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
            kept["group_sha256"] = json!(crate::launch_controller::hash(&group));
            std::fs::write(&record, serde_json::to_vec(&kept).unwrap()).unwrap();
        }
        regenerated(&collection, |state| {
            let known = &mut state["compute_groups"][run.to_string()];
            let ended = &mut known["resolution"]["CollectionEnded"]["permit"];
            let permit = ended.as_str().unwrap().to_owned();
            match change {
                "intent" => known["intent"] = group.clone(),
                "permit" => {
                    let other = uuid::Uuid::from_u128(77).to_string();
                    *ended = json!(other);
                    let admissions = state["admissions"].as_object_mut().unwrap();
                    let admission = admissions.remove(&permit).unwrap();
                    admissions.insert(other, admission);
                }
                _ => state["admissions"][&permit]["completion"]["body_finished"] = json!(false),
            }
        });
        let now = collection.context().await.unwrap();
        for (what, same) in [
            (
                "intent",
                now.ended.completed.intent() == context.ended.completed.intent(),
            ),
            (
                "permit",
                now.ended.completed.permit() == context.ended.completed.permit(),
            ),
            (
                "completion",
                now.ended.completed.completion() == context.ended.completed.completion(),
            ),
        ] {
            assert_eq!(same, what != change, "{change}: {what}");
        }
        assert_eq!(value(&now.ended.record), value(&context.ended.record));
        let refused = context
            .requalify(signed(&launch.caller), launch.metadata.clone(), || 0)
            .await;
        assert!(
            matches!(refused.err(), Some(Unretained::AnotherGroup(_))),
            "{change}"
        );
    }
}
