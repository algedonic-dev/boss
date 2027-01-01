//! A launch command's admission (68e53553 S4; ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770, launch_group/inputs.rs).
//! A command is data. It is judged against the registered run, the installed
//! bindings, the credential row and the caller's own Pod and ServiceAccount,
//! each read now and read again before the answer, and every read is kept,
//! refused or not, so a refusal names what it saw. What one admission saw is
//! kept whole under the held installation before its command is handed on.
//! The bindings come from the held installation itself (`admit_command`),
//! every word of the command from the run's registered launch intent and the
//! compiled harness row, and the calling Pod must be the one that intent
//! names (reviews 0a90b3ca A1 to A3 and f08fc664 A1).
//! The caller arrives as the proof `ipc::authenticate` made of its signed
//! token, and that proof is kept with the admission and handed on beside the
//! command. A signature is not permission: everything above is still judged.
//! An admitted command reserves its launch group here (`reserve_group`): the
//! selected login is leased to its run (managed_cache/issuer.rs), and the
//! lease is written into the group's intent before anything can be sent.
//! Everything that can be judged without the lease is judged before it is
//! taken, because nothing here gives one back.
//! This sends nothing, and nothing calls it yet.
//!
//! What the group then ran as is read from the cluster in inputs/running.rs
//! and recorded in inputs/records.rs; inputs/run_file.rs puts that record
//! where the run's reader looks for it, and inputs/collection_file.rs puts the
//! plan of the collector that follows beside it. Once that collection has
//! ended, inputs/publication.rs reads the whole group back for a publisher,
//! inputs/publish.rs publishes the renewed login it collected, and
//! inputs/acknowledge.rs puts that login in use; inputs/broker.rs answers the
//! two messages that ask for them. A broker that restarted
//! before that was whole makes itself a new proof in inputs/recover.rs.
use super::*;
use crate::launch_controller::managed_cache::{
    collection::Captured, files::FileStore, ipc, issuer, scope, verification::Verified,
};
use crate::launch_metadata::{Metadata as _, Resource};
use std::sync::atomic::{AtomicU8, Ordering};

#[path = "inputs/acknowledge.rs"]
mod acknowledge;
#[path = "inputs/broker.rs"]
mod broker;
#[path = "inputs/publication.rs"]
mod publication;
#[path = "inputs/publish.rs"]
mod publish;
#[path = "inputs/records.rs"]
mod records;
#[path = "inputs/recover.rs"]
mod recover;
#[path = "inputs/running.rs"]
mod running;

/// The most one kept admission may hold. It keeps every original the
/// admission read, twice over, so it is larger than the protected store's
/// LIMIT; it is a bound on what is kept, never permission to keep a part.
const ADMISSION_LIMIT: u64 = 4 * 1024 * 1024;

/// The harness row the command must have been registered under, compiled in
/// so its sha256 is the one the installed bindings name.
const HARNESS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../infra/platform/harnesses/codex-exec.toml"
));

#[derive(Deserialize)]
struct HarnessFacts {
    id: String,
    actor: String,
    argv: Vec<String>,
    /// The sandbox each profile runs under; a profile with none is refused.
    sandbox: std::collections::BTreeMap<String, String>,
    started: EventFact,
    completed: EventFact,
    transcript: TranscriptFact,
}
#[derive(Deserialize)]
struct EventFact {
    event: String,
    key: Option<String>,
}
#[derive(Deserialize)]
struct TranscriptFact {
    home_env: String,
    runtime_glob: String,
}

/// A qualified command. It is not a private lease or native send authority:
/// the owning producer must retain every original before using it.
struct Command {
    prepared: crate::launch_controller::Prepared,
    bindings: crate::launch_installation::Bindings,
    controller: Value,
    account: Value,
}
/// What one admission saw and what it answered. The originals are kept
/// whether or not the command was admitted.
struct CapturedCommand {
    request: ipc::Request,
    /// The installed bindings this admission was judged against, kept
    /// whether or not it admitted the command (review 81c4633a F1).
    bindings: crate::launch_installation::Bindings,
    /// Who asked, as their signature proved it. The fields the admission
    /// judged are inside its original, so the record holds them once.
    authentication: ipc::AuthenticatedCaller,
    clock_samples: Vec<i64>,
    originals: Value,
    result: Result<Command, Refused>,
}
/// An admitted command beside the kept record of its admission and the
/// installation that keeps it. Only `CapturedCommand::retain` makes one, and
/// it holds the owner, so no other broker takes the installation while the
/// command is in hand (ported from the saved ref at 4409719770, 68e53553 S4).
struct RetainedCommand {
    /// The proof the kept record holds, still opaque, for the producer that
    /// spends this command.
    authentication: ipc::AuthenticatedCaller,
    command: Command,
    request: ipc::Request,
    store: Arc<FileBoundStore>,
    owner: ServingOwner,
    name: String,
    sha256: String,
}

/// What a retain that hands on no command left in the protected root, so a
/// refusal names any state it leaves behind (review 81c4633a F2, builder
/// rule 21.7). Only a whole `launch-admission-<uuid>.private` is a kept
/// admission; a `.staging` name is never read as one, and its uuid is never
/// used again.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Unretained {
    /// No admission file was written. The empty managed-metadata directory
    /// may have been created on the way (`metadata_directory`).
    Nothing,
    /// A part may remain under this staging name. The final name was never
    /// written.
    Staging(String),
    /// The whole record was published under this final name, but its
    /// confirmation (the directory sync, the read-back, or the installation
    /// judged again afterwards) failed: whether it is durable is unknown.
    Unconfirmed(String),
    /// The whole record is kept and confirmed under this name, and no command
    /// is handed on: the admission was refused, or its bindings are not the
    /// held installation's.
    Kept(String),
    /// Kept and confirmed the same, and admitted; but the run's kept group is
    /// no longer the one asked about. Asking again answers the same (review
    /// ba0d76b7 A4). Only `PublicationContext::requalify` says it.
    AnotherGroup(String),
}

/// How far `publish_new` got before it refused.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum Unpublished {
    /// Refused before the staging name was created: nothing was written.
    Nothing,
    /// The staging name was created and may hold a part. The final name was
    /// never written, and is never replaced.
    Staging,
    /// The whole synced payload is under the final name, but the directory
    /// sync after it failed.
    Unconfirmed,
}

/// Publish `bytes` whole under `name`, which must not exist yet: written and
/// synced under `staging` first, then renamed into place without
/// replacement, then the directory synced. A failed or interrupted write
/// leaves at most a part under `staging`, never under `name` (review
/// 81c4633a F2; the first version created `name` before writing to it).
pub(in super::super) fn publish_new(
    root: &custody::ProtectedRoot,
    staging: &str,
    name: &str,
    bytes: &[u8],
    owner: u32,
) -> Result<(), Unpublished> {
    publish_new_with(root, staging, name, bytes, owner, |file, bytes| {
        file.write_all(bytes)
    })
}
/// `publish_new` with the write itself handed in, so a test can fail it
/// after a prefix.
fn publish_new_with(
    root: &custody::ProtectedRoot,
    staging: &str,
    name: &str,
    bytes: &[u8],
    owner: u32,
    write: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<(), Unpublished> {
    root.check(owner).map_err(|_| Unpublished::Nothing)?;
    if bytes.len() as u64 > ADMISSION_LIMIT {
        return Err(Unpublished::Nothing);
    }
    publish_in(root, staging, name, bytes, write)
}
/// The publication itself, in a directory its caller holds and has judged:
/// the protected root above, or the metadata directory inside it
/// (inputs/run_file.rs).
fn publish_in(
    directory: &File,
    staging: &str,
    name: &str,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<(), Unpublished> {
    let mut file = open(
        directory,
        staging,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
    )
    .map_err(|_| Unpublished::Nothing)?;
    write(&mut file, bytes).map_err(|_| Unpublished::Staging)?;
    file.sync_all().map_err(|_| Unpublished::Staging)?;
    drop(file);
    rustix::fs::renameat_with(
        directory,
        staging,
        directory,
        name,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|_| Unpublished::Staging)?;
    directory.sync_all().map_err(|_| Unpublished::Unconfirmed)?;
    Ok(())
}

impl CapturedCommand {
    /// Keep what this admission saw, whole, under the held installation, and
    /// only then hand on its command. The bindings it judged are kept
    /// exactly, beside the held installation's own (its
    /// managed-metadata/installation.json, by sha256) and whether the two
    /// agree; a command whose bindings are not the installation's is kept
    /// and refused (review 81c4633a F1). A refused admission is kept too,
    /// marked not eligible, and yields nothing. An admission too large to
    /// keep whole is refused before anything is written, and an owner that
    /// no longer holds the installation keeps nothing.
    async fn retain(
        self,
        store: Arc<FileBoundStore>,
        owner: ServingOwner,
    ) -> Result<RetainedCommand, Unretained> {
        self.retain_with(store, owner, publish_new).await
    }
    /// `retain` with the publication handed in, so a test can end it at each
    /// stage and see that the refusal names what was left there (review
    /// f08fc664 A3).
    async fn retain_with(
        self,
        store: Arc<FileBoundStore>,
        owner: ServingOwner,
        publish: impl FnOnce(&custody::ProtectedRoot, &str, &str, &[u8], u32) -> Result<(), Unpublished>
        + Send
        + 'static,
    ) -> Result<RetainedCommand, Unretained> {
        store
            .owner_incarnation(&owner)
            .await
            .map_err(|_| Unretained::Nothing)?;
        let installed = store
            .metadata_directory(owner.clone())
            .await
            .map_err(|_| Unretained::Nothing)?;
        let id = uuid::Uuid::new_v4();
        let name = format!("launch-admission-{id}.private");
        let staging = format!("launch-admission-{id}.staging");
        let admitted = self.result.is_ok();
        let record = serde_json::json!({
            "schema":1,"installation":owner.original.installation,
            "custody_sha256":owner.custody,"request":self.request,
            // What the request was judged to prepare. The run names its
            // observer, so the request alone does not say it.
            "prepared":self.result.as_ref().ok().map(|command| &command.prepared),
            "originals":self.originals,"bindings":self.bindings,
            "authentication":self.authentication.original(),
            "clock_samples":self.clock_samples,
        });
        // How far the write got, read after the closure: the installation
        // is judged again once it returns, and a refusal there must still
        // name what the closure left (0 nothing, 1 staging, 2 unconfirmed,
        // 3 kept and confirmed).
        let progress = Arc::new(AtomicU8::new(0));
        let (saved, written, seen) = (name.clone(), staging.clone(), progress.clone());
        let (custody, judged) = (owner.clone(), self.bindings.clone());
        let outcome = store
            .filesystem(move |root, uid| {
                let reached = |stage: u8| seen.store(stage, Ordering::SeqCst);
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                // The bindings judged, proven against the held installation's
                // own, read under the same operation lock as the write. An
                // absent or unreadable installation.json, or one the record
                // reader would refuse, proves nothing.
                let original = installed
                    .read(|directory| read(directory, scope::INSTALLATION, uid, LIMIT).ok())?;
                let belongs = original
                    .as_deref()
                    .and_then(|bytes| scope::Installation::judged(bytes, uid).ok())
                    .is_some_and(|installation| installation.bindings == judged);
                let eligible = admitted && belongs;
                let mut record = record;
                record["installed_bindings"] = serde_json::json!({
                    "name":"managed-metadata/installation.json",
                    "sha256":original.as_deref().map(crate::launch_controller::hash),
                    "belongs":belongs,
                });
                record["eligible"] = Value::Bool(eligible);
                let bytes = serde_json::to_vec(&record).map_err(|_| Refused)?;
                let published = publish(root, &written, &saved, &bytes, uid);
                match published {
                    Ok(()) | Err(Unpublished::Unconfirmed) => reached(2),
                    Err(Unpublished::Staging) => reached(1),
                    Err(Unpublished::Nothing) => (),
                }
                if published.is_err() || read(root, &saved, uid, ADMISSION_LIMIT)? != bytes {
                    return Err(Refused);
                }
                reached(3);
                Ok((eligible, crate::launch_controller::hash(&bytes)))
            })
            .await;
        let (eligible, sha256) = outcome.map_err(|_| match progress.load(Ordering::SeqCst) {
            0 => Unretained::Nothing,
            1 => Unretained::Staging(staging),
            _ => Unretained::Unconfirmed(name.clone()),
        })?;
        match self.result {
            Ok(command) if eligible => Ok(RetainedCommand {
                authentication: self.authentication,
                command,
                request: self.request,
                store,
                owner,
                name,
                sha256,
            }),
            _ => Err(Unretained::Kept(name)),
        }
    }
}

/// Bounds on the requested generation's spelling only. Equality and
/// availability need the verified selected artifact; this grants neither.
fn generation_metadata_valid(generation: &str) -> bool {
    !generation.is_empty()
        && generation.len() <= 128
        && !generation
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

/// Admit one launch command under the held installation. This is the
/// admission's one way in: it takes the bindings from the installation the
/// owner holds, never from its caller, and `retain` reads them again under
/// the operation lock before a command is handed on (review 0a90b3ca A1).
/// An installation that declares no bindings the record reader accepts has
/// nothing to judge a command against: nothing is read for it or written.
async fn admit_command(
    request: &ipc::Request,
    authentication: ipc::AuthenticatedCaller,
    metadata: Arc<dyn crate::launch_metadata::Metadata>,
    clock: impl Fn() -> i64,
    store: Arc<FileBoundStore>,
    owner: ServingOwner,
) -> Result<RetainedCommand, Unretained> {
    let bindings = installed_bindings(&store, &owner)
        .await
        .map_err(|_| Unretained::Nothing)?;
    capture_command(request, &bindings, authentication, metadata, clock)
        .await
        .retain(store, owner)
        .await
}

/// The bindings the held installation declares now, judged as the record
/// reader judges them.
async fn installed_bindings(
    store: &FileBoundStore,
    owner: &ServingOwner,
) -> Result<crate::launch_installation::Bindings, Refused> {
    let directory = store.metadata_directory(owner.clone()).await?;
    tokio::task::spawn_blocking(move || Ok(installation(&directory)?.bindings))
        .await
        .map_err(|_| Refused)?
}
/// The held installation.json, judged as the record reader judges it.
/// Blocking: it reads the root.
fn installation(directory: &MetadataDirectory) -> Result<scope::Installation, Refused> {
    let uid = directory.owner();
    let bytes = directory.read(|directory| read(directory, scope::INSTALLATION, uid, LIMIT))??;
    scope::Installation::judged(&bytes, uid).map_err(|_| Refused)
}

/// What a reservation that answers no group may have left behind (builder
/// rule 21.7). Whatever it left, nothing was sent, and nothing here returns
/// the login to Ready or takes a file away.
#[derive(Debug, PartialEq, Eq)]
enum Unreserved {
    /// Refused before the login store was asked: no lease and no intent. The
    /// kept admission stays, and the selected login is as it was.
    Nothing,
    /// The login store was asked and no intent was written. The store may
    /// hold the lease for this run and nonce; its state.json says. Nothing
    /// leases that login again, to this run or another, until a recovery
    /// that is not ported settles it.
    Lease,
    /// The login is leased and the whole intent may be under this name, or
    /// absent. `Group::resume` finishes one that is there; with none, the
    /// login is left as `Lease` says.
    Group(String),
}

impl RetainedCommand {
    /// Lease the selected login to this command's run and write the lease
    /// into its launch group's one durable intent. The lease is taken by this
    /// command's own words and bindings, never handed in, so it can be no
    /// other launch's; and it is asked for last, because a refusal after it
    /// leaves the login unavailable (the saved ref took a lease its caller
    /// already held, and every refusal here stranded it).
    ///
    /// The work is its own task: a caller that stops waiting does not stop it
    /// between the lease and the intent. A process killed there leaves what
    /// `Unreserved` names.
    async fn reserve_group(
        self,
        logins: FileStore<Verified>,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Group, Unreserved> {
        use tracing::instrument::WithSubscriber;
        let name = Group::file(self.request.run);
        tokio::spawn(
            self.reserve_owned(logins, authority, clock)
                .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .unwrap_or(Err(Unreserved::Group(name)))
    }
    async fn reserve_owned(
        self,
        logins: FileStore<Verified>,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Result<Group, Unreserved> {
        let (plan, binding) = self
            .plan_group(authority)
            .await
            .map_err(|_| Unreserved::Nothing)?;
        if self.authentication.caller().expires_at <= clock() {
            return Err(Unreserved::Nothing);
        }
        let Self {
            command, request, ..
        } = self;
        let name = Group::file(request.run);
        let held = tokio::task::spawn_blocking(move || {
            let mut held =
                issuer::acquire_verified(&request, &command.prepared, &command.bindings, logins)
                    .map_err(|_| Refused)?;
            // The lease, the login and its proof judged again, and exactly
            // what the plan says of them.
            if held.intent_binding().map_err(|_| Refused)? != binding {
                return Err(Refused);
            }
            Ok(held)
        })
        .await
        .map_err(|_| Unreserved::Lease)?
        .map_err(|_: Refused| Unreserved::Lease)?;
        let group = plan.keep().await.map_err(|_| Unreserved::Group(name))?;
        // No other broker opens the login store until the intent is kept and
        // registered. Closing it here releases no lease: the disk says Leased.
        drop(held);
        Ok(group)
    }
    /// The group this command reserves and the lease binding its intent
    /// names, with nothing written. The admission must still be, byte for
    /// byte, the record `retain` kept, its bindings still the installation's,
    /// and its run without a group.
    async fn plan_group(
        &self,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
    ) -> Result<(Plan, Value), Refused> {
        let (request, command) = (&self.request, &self.command);
        let installed = &command.bindings;
        if installed_bindings(&self.store, &self.owner).await? != *installed {
            return Err(Refused);
        }
        let (name, sha256) = (self.name.clone(), self.sha256.clone());
        let (custody, run) = (self.owner.clone(), request.run);
        self.store
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                if crate::launch_controller::hash(&read(root, &name, uid, ADMISSION_LIMIT)?)
                    != sha256
                {
                    return Err(Refused);
                }
                match open(root, &Group::file(run), OFlags::RDONLY) {
                    Err(error) if error == rustix::io::Errno::NOENT => Ok(()),
                    _ => Err(Refused),
                }
            })
            .await?;
        let prepared = &command.prepared;
        let spec = crate::launch_job::Spec {
            run_id: &prepared.run,
            image: &prepared.image,
            login_secret: &prepared.login,
            bound: prepared.bound,
            grace: prepared.grace,
        };
        let binding = lease_binding(request, installed)?;
        // Which Pod and ServiceAccount asked, by name and uid. Both originals
        // are whole in the admission this intent names; the generation copies
        // every intent into each of its snapshots, so they are not repeated.
        let identity = |object: &Value| {
            let from = &object["metadata"];
            serde_json::json!({"kind":object["kind"],"metadata":{"namespace":from["namespace"],
                "name":from["name"],"uid":from["uid"]}})
        };
        let intent = serde_json::json!({"run":request.run,"nonce":request.nonce,
            "request":request,"prepared":prepared,"bindings":installed,
            "admission":{"name":self.name,"sha256":self.sha256},
            "controller":identity(&command.controller),
            "controller_account":identity(&command.account),
            "lease_binding":binding,
            "creates":{"workspace":crate::launch_job::workspace_manifest(&spec),
                "job":crate::launch_job::manifest(&spec).map_err(|_| Refused)?}});
        for object in [Object::Workspace, Object::Job] {
            object.requested(&intent, request.run)?;
        }
        let plan = Group::plan(
            self.store.clone(),
            self.owner.clone(),
            request.run,
            request.nonce,
            intent,
            authority,
        )
        .await?;
        Ok((plan, binding))
    }
}

/// The lease a group's intent names: `request`'s own login, under `bindings`.
fn lease_binding(
    request: &ipc::Request,
    bindings: &crate::launch_installation::Bindings,
) -> Result<Value, Refused> {
    let ipc::Phase::Acquire { generation, .. } = &request.phase else {
        return Err(Refused);
    };
    Ok(
        serde_json::json!({"schema":1,"run":request.run,"nonce":request.nonce,
        "credential":bindings.credential,"issuer":bindings.issuer,
        "principal":bindings.principal,
        "issuer_storage_generation":bindings.storage_generation,
        "cache_generation":generation}),
    )
}

/// Judge a command against `bindings`, which `admit_command` read from the
/// held installation.
async fn capture_command(
    request: &ipc::Request,
    bindings: &crate::launch_installation::Bindings,
    authentication: ipc::AuthenticatedCaller,
    metadata: Arc<dyn crate::launch_metadata::Metadata>,
    clock: impl Fn() -> i64,
) -> CapturedCommand {
    let caller = authentication.caller();
    let captured = Captured::new(metadata);
    let mut clock_samples = Vec::new();
    let result = {
        let mut sampled_clock = || {
            let now = clock();
            clock_samples.push(now);
            now
        };
        async {
            let name = caller
                .pod_name
                .as_deref()
                .filter(|name| super::super::pod_name(name))
                .ok_or(Refused)?;
            if caller.pod_uid.is_nil()
                || caller.service_account_uid.is_nil()
                || caller.expires_at <= sampled_clock()
            {
                return Err(Refused);
            }
            let run = captured.run(request.run).await.map_err(|_| Refused)?;
            let prepared = prepare_command(request, bindings, &run)?;
            launched_from(&run, name, caller.pod_uid)?;
            let credential_original = captured
                .credential(&bindings.credential)
                .await
                .map_err(|_| Refused)?;
            let row = scope::credential_row(&credential_original).map_err(|_| Refused)?;
            if !crate::launch_installation::credential_matches(&row, bindings) {
                return Err(Refused);
            }
            let controller = captured
                .native(Resource::Pod, name)
                .await
                .map_err(|_| Refused)?;
            let account = captured
                .native(Resource::ControllerAccount, "dev-session")
                .await
                .map_err(|_| Refused)?;
            scope::native_identity(&controller, "Pod", name).map_err(|_| Refused)?;
            scope::native_identity(&account, "ServiceAccount", "dev-session")
                .map_err(|_| Refused)?;
            if controller["metadata"]["uid"] != caller.pod_uid.to_string()
                || controller["spec"]["serviceAccountName"] != "dev-session"
                || controller["status"]["phase"] != "Running"
                || account["metadata"]["uid"] != caller.service_account_uid.to_string()
            {
                return Err(Refused);
            }
            // Every input read again, and the caller's expiry judged again,
            // so nothing that changed during the admission is admitted.
            if captured.run(request.run).await.map_err(|_| Refused)? != run
                || captured
                    .credential(&bindings.credential)
                    .await
                    .map_err(|_| Refused)?
                    != credential_original
                || captured
                    .native(Resource::Pod, name)
                    .await
                    .map_err(|_| Refused)?
                    != controller
                || captured
                    .native(Resource::ControllerAccount, "dev-session")
                    .await
                    .map_err(|_| Refused)?
                    != account
                || caller.expires_at <= sampled_clock()
            {
                return Err(Refused);
            }
            Ok(Command {
                prepared,
                bindings: bindings.clone(),
                controller,
                account,
            })
        }
        .await
    };
    CapturedCommand {
        request: request.clone(),
        bindings: bindings.clone(),
        clock_samples,
        originals: captured.originals().await,
        result,
        authentication,
    }
}

/// The run's registered launch, written by its launcher before it asks for
/// anything (`launch_controller::launch_intent`).
fn registered_launch(run: &Value) -> &Value {
    &run["metadata"]["cluster_launch_intent"]
}

/// The caller must be the Pod the run's registered launch names, by name and
/// uid. The dev session has a standby Pod under the same ServiceAccount, and
/// each holds a valid signed identity of its own, so an identity alone does
/// not say whose launch this is (review 0a90b3ca A3). A run whose launch
/// names no Pod admits nobody.
fn launched_from(run: &Value, name: &str, uid: uuid::Uuid) -> Result<(), Refused> {
    let controller = &registered_launch(run)["controller"];
    if controller["pod_name"] != name || controller["pod_uid"] != uid.to_string() {
        return Err(Refused);
    }
    Ok(())
}

/// The requested command, word for word, must be the one the run registered:
/// its launch intent holds the snapshot, the bounds and the model, the run
/// itself the effort and profile it was dispatched with, and the compiled
/// harness row the argv they fill (review 0a90b3ca A2).
fn registered_command(
    prepared: &crate::launch_controller::Prepared,
    bindings: &crate::launch_installation::Bindings,
    prompt_sha256: &str,
    row: &HarnessFacts,
    run: &Value,
) -> Result<(), Refused> {
    let word = |value: &Value| {
        value
            .as_str()
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .ok_or(Refused)
    };
    let intent = registered_launch(run);
    let model = word(&intent["declared_model"])?;
    let effort = word(&run["metadata"]["effort"])?;
    let sandbox = row
        .sandbox
        .get(&word(&run["metadata"]["profile"])?)
        .ok_or(Refused)?;
    // Every key the launcher and this admission share must be there and
    // equal; the keys only the launcher uses are not judged.
    let expected =
        crate::launch_controller::launch_intent(prepared, bindings, &model, prompt_sha256);
    if !expected.as_object().is_some_and(|keys| {
        keys.iter()
            .all(|(key, value)| intent.get(key) == Some(value))
    }) {
        return Err(Refused);
    }
    let mut argv = crate::launch_job::fill_argv(
        &row.argv,
        &model,
        &effort,
        sandbox,
        crate::launch_job::LAST_MESSAGE,
    );
    *argv.first_mut().ok_or(Refused)? = bindings.binary.clone();
    if prepared.argv != argv {
        return Err(Refused);
    }
    Ok(())
}

/// The command a registered run may launch, from the installed bindings, the
/// run's registered launch and the compiled harness row, never from the
/// request alone.
fn prepare_command(
    request: &ipc::Request,
    bindings: &crate::launch_installation::Bindings,
    run: &Value,
) -> Result<crate::launch_controller::Prepared, Refused> {
    let ipc::Phase::Acquire {
        generation,
        execution: Some(execution),
    } = &request.phase
    else {
        return Err(Refused);
    };
    let row: HarnessFacts =
        toml::from_str(std::str::from_utf8(HARNESS).map_err(|_| Refused)?).map_err(|_| Refused)?;
    let digest = |value: &str, length| {
        value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    if request.schema != 1
        || request.run.is_nil()
        || request.nonce.is_nil()
        || request.credential != bindings.credential
        // A requested private cache generation, not the issuer's immutable
        // credential timestamp. Only the verified lease can match it to the
        // selected private artifact.
        || !generation_metadata_valid(generation)
        || chrono::DateTime::parse_from_rfc3339(&bindings.storage_generation).is_err()
        || bindings.schema != 1
        || bindings.harness != row.id
        || bindings.harness_sha256 != crate::launch_controller::hash(HARNESS)
        || !digest(&bindings.generation, 40)
        || !crate::launch_job::is_pinned(&bindings.image)
        || bindings.image_platform != "linux/amd64"
        || bindings.login_file != "auth.json"
        || !crate::launch_job::is_name(&bindings.secret)
        || crate::launch_job::DEV_POD_SECRETS.contains(&bindings.secret.as_str())
        || !bindings.binary.starts_with("/usr/local/bin/")
        || bindings.issuer.is_empty()
        || bindings.principal.is_empty()
        || bindings.storage_generation.is_empty()
        || bindings.renewal_owner.is_empty()
        || bindings.scopes.is_empty()
        || execution.bound_seconds == 0
        || execution.argv.is_empty()
        || execution.argv.len() > 64
        || execution.argv.first() != Some(&bindings.binary)
        || execution
            .argv
            .iter()
            .any(|word| word.len() > 16 * 1024 || word.contains('\0'))
        || row.transcript.home_env != "CODEX_HOME"
        || !row.transcript.runtime_glob.contains("{runtime}")
        || row.started.event.is_empty()
        || row.completed.event.is_empty()
        || !digest(&execution.prompt_sha256, 64)
        || !digest(&execution.snapshot.commit, 40)
        || !digest(&execution.snapshot.main, 40)
        || !digest(&execution.snapshot.tree, 40)
        || !digest(&execution.snapshot.sha256, 64)
        || !digest(&execution.snapshot.members_sha256, 64)
        || execution.snapshot.bytes == 0
        || execution.snapshot.members_bytes == 0
    {
        return Err(Refused);
    }
    // Read bare, as every registry row in this crate is (backlog f2eac973):
    // an envelope the jobs API never sends is refused, not unwrapped.
    let current =
        crate::handlers::common::row_or_refuse(run.clone(), "the run read").map_err(|_| Refused)?;
    let building = current["steps"]
        .as_array()
        .ok_or(Refused)?
        .iter()
        .filter(|step| step["spec_slug"] == "building")
        .collect::<Vec<_>>();
    let [building] = building.as_slice() else {
        return Err(Refused);
    };
    let observer = building["metadata"]["worker_start_expectation"]["observer"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(Refused)?;
    let bound = std::time::Duration::from_secs(execution.bound_seconds);
    let grace = std::time::Duration::from_secs(execution.grace_seconds);
    crate::launch_job::deadline_seconds(bound, grace).map_err(|_| Refused)?;
    let prepared = crate::launch_controller::Prepared {
        run: request.run.to_string(),
        observer: observer.into(),
        actor: row.actor.clone(),
        image: bindings.image.clone(),
        login: bindings.secret.clone(),
        bound,
        grace,
        snapshot: execution.snapshot.clone(),
        bundle: Vec::new(),
        prompt: Vec::new(),
        argv: execution.argv.clone(),
        home_env: row.transcript.home_env.clone(),
        login_file: bindings.login_file.clone(),
        runtime_event: row.started.event.clone(),
        runtime_key: row
            .started
            .key
            .clone()
            .filter(|value| !value.is_empty())
            .ok_or(Refused)?,
        completed_event: row.completed.event.clone(),
        transcript_pattern: row.transcript.runtime_glob.clone(),
    };
    scope::registered_execution(&prepared, &execution.prompt_sha256, run).map_err(|_| Refused)?;
    registered_command(
        &prepared,
        bindings,
        &execution.prompt_sha256,
        &row,
        &current,
    )?;
    Ok(prepared)
}

#[cfg(test)]
#[path = "inputs/tests.rs"]
mod tests;
