//! A launch group's first running record (68e53553 S4; ported from the saved
//! ref feat/verify-managed-issuer-publication at 4409719770,
//! launch_group/inputs/records.rs). It says which Pod first ran a group's own
//! Job on its own workspace, for which admitted caller. Publication is judged
//! against it later, so it is made here from what the group already keeps:
//! its durable intent, the two whole 201 replies to its creates, a kept
//! admission of the same command, and one observation read twice. No caller
//! hands in a record. The Pod in it is the one the caller's observation
//! names, judged against the group's Job, until the reads are made here.
//!
//! A run has one record. It is renamed into place whole and never replaced:
//! a caller that lost the answer, and one that raced it, get the kept record
//! back when they saw the same Pod and container, and a refusal when not.
//! Reading it judges every original it names again (`judged`), the way the
//! writer did.
//!
//! This reads no cluster and sends nothing. inputs/running.rs makes the
//! `Observation` from the broker's own reads, and inputs/run_file.rs writes
//! the kept record to the `<run>.json` that scope::FileRecords reads.
//! inputs/publication.rs asks for the kept record once the collection has
//! ended. Nothing in production calls this.
use super::*;
use crate::launch_binding::{JobBinding, RunningBinding};

/// The Job, the Pods its fixed selector lists and the workspace, each a whole
/// native object as one read answered it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Round {
    pub(super) job: Value,
    pub(super) pods: Value,
    pub(super) workspace: Value,
}
/// The running group seen twice, so nothing replaced between the reads is
/// recorded.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub(super) first: Round,
    pub(super) last: Round,
}

/// The kept record beside the originals it was made from, each by sha256. It
/// is history, not a publication capability.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordOriginal {
    schema: u32,
    group_sha256: String,
    observation_sha256: String,
    admission: Admission,
    record: scope::Record,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    name: String,
    sha256: String,
}

/// What a call that answers no record may have written (builder rule 21.7).
/// Nothing was sent, and no kept file was replaced or removed. An interrupted
/// write may also leave a part under a `.staging` name, which nothing reads.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unrecorded {
    /// This call wrote nothing. A record an earlier call kept stays.
    Nothing,
    /// The observation may be under this name; no record was written.
    Observation(String),
    /// The observation is kept and the whole record may be under this name.
    /// `Group::record` answers whether it is.
    Record(String),
}

pub(super) fn record_file(run: uuid::Uuid) -> String {
    format!("launch-record-{run}.private")
}
/// Named by what it holds, so keeping the same observation again is one file.
fn observation_file(run: uuid::Uuid, sha256: &str) -> String {
    format!("launch-observation-{run}-{sha256}.private")
}
/// The one shape `CapturedCommand::retain` names an admission in.
fn admission_named(name: &str) -> bool {
    name.strip_prefix("launch-admission-")
        .and_then(|name| name.strip_suffix(".private"))
        .is_some_and(|id| {
            uuid::Uuid::parse_str(id)
                .is_ok_and(|parsed| !parsed.is_nil() && parsed.to_string() == id)
        })
}

/// A group whose two creates were both answered with the exact objects its
/// intent asked for. The originals are immutable, so they are read once.
pub(super) struct Launched {
    original: Vec<u8>,
    pub(super) intent: OriginalIntent,
    workspace: Value,
    job: Value,
}
impl Launched {
    /// The Job this group created: the kept 201 is the Job, and a later GET
    /// is only compared with it.
    pub(super) fn binding(&self) -> Result<JobBinding, Refused> {
        let prepared: crate::launch_controller::Prepared =
            serde_json::from_value(self.intent.intent["prepared"].clone()).map_err(|_| Refused)?;
        job_binding(&self.job, &prepared)
    }
    /// The one Pod `job` ran in both rounds, on this group's own workspace,
    /// or a refusal. Whoever makes an observation asks this before it spends
    /// an admission on it, and `judged` asks it again.
    pub(super) fn running(
        &self,
        job: &JobBinding,
        observation: &Observation,
    ) -> Result<RunningBinding, Refused> {
        let Observation { first, last } = observation;
        let running = job
            .observe_running(&first.job, &first.pods)
            .map_err(|_| Refused)?;
        running
            .recheck(&last.job, &last.pods)
            .map_err(|_| Refused)?;
        for round in [first, last] {
            crate::launch_controller::workspace_identity(
                &round.workspace,
                &self.intent.intent["creates"][Object::Workspace.name()],
            )
            .map_err(|_| Refused)?;
            if round.workspace["metadata"]["uid"] != self.workspace["metadata"]["uid"] {
                return Err(Refused);
            }
        }
        Ok(running)
    }
    /// The record these originals make, or a refusal. The writer and every
    /// reader ask this one function, so a kept record is what it was when it
    /// was written or it is refused.
    fn judged(
        &self,
        observation: &Observation,
        admission: &[u8],
        store_root: &Path,
        owner: u32,
    ) -> Result<(scope::Record, RunningBinding), Refused> {
        let (original, intent) = (&self.intent, &self.intent.intent);
        let admission: Value = serde_json::from_slice(admission).map_err(|_| Refused)?;
        let caller = &admission["authentication"]["caller"];
        let controller = &intent["controller"]["metadata"];
        let account = &intent["controller_account"]["metadata"];
        // The command admitted is this group's own, word for word, asked for
        // by the Pod and account that reserved it, under this custody. What
        // it prepared is compared too: the same request prepares another
        // command once its run names another observer (review 52516d73 A1).
        if admission["schema"] != 1
            || admission["eligible"] != true
            || admission["installation"] != original.installation.to_string()
            || admission["custody_sha256"] != original.custody_sha256
            || admission["request"] != intent["request"]
            || admission["prepared"] != intent["prepared"]
            || caller["pod_name"] != controller["name"]
            || caller["pod_uid"] != controller["uid"]
            || caller["service_account_uid"] != account["uid"]
        {
            return Err(Refused);
        }
        let request: ipc::Request =
            serde_json::from_value(intent["request"].clone()).map_err(|_| Refused)?;
        let ipc::Phase::Acquire {
            execution: Some(execution),
            ..
        } = request.phase
        else {
            return Err(Refused);
        };
        let prepared: crate::launch_controller::Prepared =
            serde_json::from_value(intent["prepared"].clone()).map_err(|_| Refused)?;
        let bindings: crate::launch_installation::Bindings =
            serde_json::from_value(intent["bindings"].clone()).map_err(|_| Refused)?;
        let running = self.running(&self.binding()?, observation)?;
        let id = |object: &Value| {
            uuid::Uuid::parse_str(object["uid"].as_str().ok_or(Refused)?).map_err(|_| Refused)
        };
        let record = scope::Record {
            prompt_sha256: execution.prompt_sha256,
            prepared,
            installed: bindings.clone(),
            bindings,
            controller_pod: controller["name"].as_str().ok_or(Refused)?.to_owned(),
            controller_pod_uid: id(controller)?,
            controller_sa_uid: id(account)?,
            original_job: self.job.clone(),
            original_pod: observation.first.pods["items"][0].clone(),
            original_workspace: self.workspace.clone(),
            store_root: store_root.to_owned(),
            owner,
        };
        scope::protected_record(&record).map_err(|_| Refused)?;
        // The record reader takes a run's record at LIMIT. One it could never
        // read is refused before anything is written.
        if serde_json::to_vec(&record).map_err(|_| Refused)?.len() as u64 > LIMIT {
            return Err(Refused);
        }
        Ok((record, running))
    }
    /// The group's kept record, judged again whole, or None when it has none.
    /// Any part of it lost or changed is a refusal, never None: None is what
    /// lets a first record be written.
    fn kept(
        &self,
        root: &File,
        uid: u32,
        installation: &scope::Installation,
    ) -> Result<Option<(RecordOriginal, RunningBinding)>, Refused> {
        let run = self.intent.run;
        match open(root, &record_file(run), OFlags::RDONLY) {
            Err(error) if error == rustix::io::Errno::NOENT => return Ok(None),
            Err(_) => return Err(Refused),
            Ok(_) => (),
        }
        let kept: RecordOriginal =
            serde_json::from_slice(&read(root, &record_file(run), uid, ADMISSION_LIMIT)?)
                .map_err(|_| Refused)?;
        if kept.schema != 1 || kept.group_sha256 != crate::launch_controller::hash(&self.original) {
            return Err(Refused);
        }
        let observation = exactly(
            root,
            &observation_file(run, &kept.observation_sha256),
            &kept.observation_sha256,
            uid,
        )?;
        let (record, running) = self.judged(
            &serde_json::from_slice(&observation).map_err(|_| Refused)?,
            &admission(root, &kept.admission, uid)?,
            &installation.store_root,
            installation.owner,
        )?;
        let value = |record| serde_json::to_value(record).map_err(|_| Refused);
        if value(&record)? != value(&kept.record)? {
            return Err(Refused);
        }
        Ok(Some((kept, running)))
    }
}
/// The Job `prepared` asked for, as its kept 201 answered it.
pub(super) fn job_binding(
    job: &Value,
    prepared: &crate::launch_controller::Prepared,
) -> Result<JobBinding, Refused> {
    let spec = crate::launch_job::Spec {
        run_id: &prepared.run,
        image: &prepared.image,
        login_secret: &prepared.login,
        bound: prepared.bound,
        grace: prepared.grace,
    };
    JobBinding::from_created(job, &spec).map_err(|_| Refused)
}
/// One kept original, only when it is the bytes its sha256 names.
fn exactly(root: &File, name: &str, sha256: &str, uid: u32) -> Result<Vec<u8>, Refused> {
    let bytes = read(root, name, uid, ADMISSION_LIMIT)?;
    if crate::launch_controller::hash(&bytes) != sha256 {
        return Err(Refused);
    }
    Ok(bytes)
}
fn admission(root: &File, named: &Admission, uid: u32) -> Result<Vec<u8>, Refused> {
    if !admission_named(&named.name) {
        return Err(Refused);
    }
    exactly(root, &named.name, &named.sha256, uid)
}
/// Sync what is already under `name`: an earlier call may have stopped
/// between its rename and the directory sync after it.
pub(super) fn confirm(root: &custody::ProtectedRoot, name: &str) -> Result<(), Refused> {
    open(root, name, OFlags::RDONLY)
        .map_err(|_| Refused)?
        .sync_all()
        .map_err(|_| Refused)?;
    root.sync_all().map_err(|_| Refused)
}

/// How the two files are put in place: `publish_new`, or a test's version of
/// it that stops part way.
pub(super) type Publish =
    fn(&custody::ProtectedRoot, &str, &str, &[u8], u32) -> Result<(), Unpublished>;

impl Group {
    /// Keep this group's first running record, or answer the one it has. The
    /// admission is what lets the caller ask: only `CapturedCommand::retain`
    /// makes one, and it must be of this group's command and caller.
    ///
    /// The work is its own task: a caller that stops waiting does not stop it
    /// between its two writes.
    pub(super) async fn keep_record(
        self: Arc<Self>,
        admitted: RetainedCommand,
        observation: Observation,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<scope::Record, Unrecorded> {
        self.keep_record_with(admitted, observation, clock, publish_new)
            .await
    }
    pub(super) async fn keep_record_with(
        self: Arc<Self>,
        admitted: RetainedCommand,
        observation: Observation,
        clock: impl Fn() -> i64 + Send + 'static,
        publish: Publish,
    ) -> Result<scope::Record, Unrecorded> {
        use tracing::instrument::WithSubscriber;
        let name = record_file(self.run);
        tokio::spawn(
            self.keep_record_owned(admitted, observation, clock, publish)
                .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .unwrap_or(Err(Unrecorded::Record(name)))
    }
    async fn keep_record_owned(
        self: Arc<Self>,
        admitted: RetainedCommand,
        observation: Observation,
        clock: impl Fn() -> i64 + Send + 'static,
        publish: Publish,
    ) -> Result<scope::Record, Unrecorded> {
        let nothing = |_: Refused| Unrecorded::Nothing;
        let observed = serde_json::to_vec(&observation).map_err(|_| Unrecorded::Nothing)?;
        if observed.len() as u64 > ADMISSION_LIMIT {
            return Err(Unrecorded::Nothing);
        }
        let launched = self.launched().await.map_err(nothing)?;
        // Still this generation's group, under the custody that reserved it.
        let current = Self::resume(
            self.store.clone(),
            self.owner.clone(),
            self.run,
            launched.intent.nonce,
            self.authority.clone(),
        )
        .await
        .map_err(nothing)?;
        if current.original != self.original {
            return Err(Unrecorded::Nothing);
        }
        let installed = self
            .store
            .metadata_directory(self.owner.clone())
            .await
            .map_err(nothing)?;
        let expires_at = admitted.authentication.caller().expires_at;
        let named = Admission {
            name: admitted.name.clone(),
            sha256: admitted.sha256.clone(),
        };
        let run = self.run;
        let observation_sha256 = crate::launch_controller::hash(&observed);
        let observation_name = observation_file(run, &observation_sha256);
        // How far the writes got (0 none, 1 the observation, 2 the record),
        // read after the closure: a refusal there or in the installation's
        // own check once it returns must still name what it left.
        let progress = Arc::new(AtomicU8::new(0));
        let (seen, saved) = (progress.clone(), observation_name.clone());
        let custody = self.owner.clone();
        self.store
            .filesystem(move |root, uid| {
                let _operation = held(root, uid, &custody, &launched)?;
                let installation = installation(&installed)?;
                let (candidate, _) = launched.judged(
                    &observation,
                    &admission(root, &named, uid)?,
                    &installation.store_root,
                    installation.owner,
                )?;
                // Judged last, whether the record is new or kept already.
                if expires_at <= clock() {
                    return Err(Refused);
                }
                if let Some((kept, running)) = launched.kept(root, uid, &installation)? {
                    // The Pod's own status moves on; its incarnation may not.
                    // All else in both records is made from the same originals.
                    running
                        .recheck(&observation.last.job, &observation.last.pods)
                        .map_err(|_| Refused)?;
                    confirm(root, &observation_file(run, &kept.observation_sha256))?;
                    confirm(root, &record_file(run))?;
                    return Ok(kept.record);
                }
                // A first record is made only under the bindings installed
                // now. A kept one stays what it was when they change.
                if installation.bindings != candidate.bindings {
                    return Err(Refused);
                }
                let bytes = serde_json::to_vec(&RecordOriginal {
                    schema: 1,
                    group_sha256: crate::launch_controller::hash(&launched.original),
                    observation_sha256: observation_sha256.clone(),
                    admission: named,
                    record: candidate,
                })
                .map_err(|_| Refused)?;
                let staging = || format!("launch-record-{run}-{}.staging", uuid::Uuid::new_v4());
                seen.store(1, Ordering::SeqCst);
                match open(root, &saved, OFlags::RDONLY) {
                    Err(error) if error == rustix::io::Errno::NOENT => {
                        publish(root, &staging(), &saved, &observed, uid).map_err(|_| Refused)?;
                    }
                    // Left by a call that stopped before its record.
                    _ => confirm(root, &saved)?,
                }
                exactly(root, &saved, &observation_sha256, uid)?;
                seen.store(2, Ordering::SeqCst);
                publish(root, &staging(), &record_file(run), &bytes, uid).map_err(|_| Refused)?;
                let (kept, _) = launched.kept(root, uid, &installation)?.ok_or(Refused)?;
                Ok(kept.record)
            })
            .await
            .map_err(|_| match progress.load(Ordering::SeqCst) {
                0 => Unrecorded::Nothing,
                1 => Unrecorded::Observation(observation_name),
                _ => Unrecorded::Record(record_file(run)),
            })
    }

    /// The record this group keeps, every original it names judged again, or
    /// None when it has none.
    pub(super) async fn record(&self) -> Result<Option<scope::Record>, Refused> {
        let installed = self.store.metadata_directory(self.owner.clone()).await?;
        let (custody, launched) = (self.owner.clone(), self.launched().await?);
        self.store
            .filesystem(move |root, uid| {
                let _operation = held(root, uid, &custody, &launched)?;
                let kept = launched.kept(root, uid, &installation(&installed)?)?;
                Ok(kept.map(|(kept, _)| kept.record))
            })
            .await
    }
    pub(super) async fn launched(&self) -> Result<Launched, Refused> {
        let intent: OriginalIntent = serde_json::from_slice(&self.original).map_err(|_| Refused)?;
        Ok(Launched {
            workspace: self.created(Object::Workspace, &intent).await?,
            job: self.created(Object::Job, &intent).await?,
            original: self.original.clone(),
            intent,
        })
    }
    /// The object a create's kept 201 names. A create never sent, or sent
    /// with no reply kept, is a refusal: UNKNOWN supplies no object.
    async fn created(&self, object: Object, intent: &OriginalIntent) -> Result<Value, Refused> {
        let (request, target) = object.requested(&intent.intent, self.run)?;
        let reply = self.response(object).await?.ok_or(Refused)?;
        Completion::original(&reply, &request, &target)?.created_object(object, self.run, &request)
    }
}
/// Hold the one lock the installation's originals are written under, with
/// this owner's custody and the group's intent both still what they were.
pub(super) fn held(
    root: &custody::ProtectedRoot,
    uid: u32,
    owner: &ServingOwner,
    launched: &Launched,
) -> Result<custody::Held, Refused> {
    let operation = custody::operation_lock(root, uid)?;
    custody::owner_at(root, uid, owner)?;
    custody::resolve(root, uid, &owner.custody)?;
    if read(root, &Group::file(launched.intent.run), uid, LIMIT)? != launched.original {
        return Err(Refused);
    }
    Ok(operation)
}

#[path = "collection_file.rs"]
pub(super) mod collection_file;
#[path = "run_file.rs"]
pub(super) mod run_file;
