//! Broker-owned metadata resolution for design001fe8d0. No private cache transport,
//! installed authority, collector or activation is inferred from this source.
use super::{CacheError, ipc};
pub(super) use crate::launch_metadata::{Metadata, Observation, Query, Resource};
#[cfg(test)]
use crate::launch_metadata::{judge_absence, observe_response};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// Metadata resolution never qualifies private bytes. The separately reviewed
/// private verifier/channel must supply that effect before collection exists.
pub(crate) type MetadataOnly = super::files::AwaitingVerification;

/// Inputs belong to the protected broker installation/controller record, not
/// to the metadata request. Native originals are metadata, never login bytes.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub prepared: crate::launch_controller::Prepared,
    pub bindings: crate::launch_installation::Bindings,
    pub installed: crate::launch_installation::Bindings,
    pub controller_pod: String,
    pub controller_pod_uid: uuid::Uuid,
    pub controller_sa_uid: uuid::Uuid,
    pub original_job: Value,
    pub original_pod: Value,
    pub original_workspace: Value,
    pub store_root: PathBuf,
    pub owner: u32,
    pub prompt_sha256: String,
}

#[async_trait]
pub(crate) trait BrokerRecords: Send + Sync {
    async fn read(&self, run: uuid::Uuid) -> Result<Record, CacheError>;
}
/// The installer must bind this broker-owned metadata directory to its exact
/// generation. This adapter reads only fixed metadata files, never auth.json.
///
/// Outside tests it reads only the directory a held installation handed back
/// (`FileBoundStore::metadata_directory`), never a path: a path is opened
/// again on every read, so a directory put in its place would be read as the
/// records, and nothing held the installation while they were read
/// (68e53553 S4, ported from the saved ref at 4409719770).
#[derive(Clone)]
pub(crate) struct FileRecords {
    root: MetadataRoot,
    owner: u32,
}
#[derive(Clone)]
enum MetadataRoot {
    /// The reader holds the installation while it lives, and each read is
    /// refused once the installation is no longer the held owner's: its
    /// serving lock unlinked or replaced, or its custody lost (review
    /// 87168992 F1, 68e53553).
    Installed(crate::handlers::managed_collector_tls::installation::MetadataDirectory),
    #[cfg(test)]
    Fixture(PathBuf),
}
impl FileRecords {
    pub(crate) async fn from_installation(
        installation: &crate::handlers::managed_collector_tls::installation::FileBoundStore,
        custody: crate::handlers::managed_collector_tls::installation::ServingOwner,
    ) -> Result<Self, CacheError> {
        let directory = installation
            .metadata_directory(custody)
            .await
            .map_err(|_| CacheError::Unavailable)?;
        Ok(Self {
            owner: directory.owner(),
            root: MetadataRoot::Installed(directory),
        })
    }
    #[cfg(test)]
    pub(super) fn fixture(root: PathBuf, owner: u32) -> Self {
        Self {
            root: MetadataRoot::Fixture(root),
            owner,
        }
    }
    pub(super) fn owner(&self) -> u32 {
        self.owner
    }
    /// Blocking: runs `f` on the records directory, judged before and after.
    /// A read is one use; the stop proof's create-exclusive write is the other
    /// (collector/stop.rs, 68e53553 S4).
    pub(super) fn in_directory<T>(
        &self,
        f: impl FnOnce(&std::fs::File) -> Result<T, CacheError>,
    ) -> Result<T, CacheError> {
        match &self.root {
            MetadataRoot::Installed(directory) => {
                directory.read(f).map_err(|_| CacheError::Unavailable)?
            }
            #[cfg(test)]
            MetadataRoot::Fixture(path) => f(&super::files::private_directory(path, self.owner)?),
        }
    }
    fn read_record(
        &self,
        directory: &std::fs::File,
        run: uuid::Uuid,
    ) -> Result<Record, CacheError> {
        let owner = self.owner;
        let installation =
            Installation::judged(&read_private(directory, INSTALLATION, owner)?, owner)?;
        let record: Record = read_metadata(directory, &format!("{run}.json"), owner)?;
        if record.prepared.run != run.to_string()
            || record.store_root != installation.store_root
            || record.owner != installation.owner
        {
            return Err(CacheError::InvalidBinding);
        }
        // Later publications change future inputs. A run keeps the
        // installation bindings it was admitted with.
        Ok(record)
    }
    /// A run's record and its collection plan, both from one directory.
    /// Opening the path twice could take them from two.
    pub(crate) async fn read_collection<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        run: uuid::Uuid,
    ) -> Result<(Record, T), CacheError> {
        let (record, plan) = self.read_awaited_collection(run).await?;
        Ok((record, plan.ok_or(CacheError::Unavailable)?))
    }
    /// The same two, where None says only that the run's record is there and
    /// no file has its plan's name. A plan that is there and cannot be read
    /// is refused, never awaited (68e53553 S4).
    pub(super) async fn read_awaited_collection<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        run: uuid::Uuid,
    ) -> Result<(Record, Option<T>), CacheError> {
        if run.is_nil() {
            return Err(CacheError::InvalidBinding);
        }
        let records = self.clone();
        tokio::task::spawn_blocking(move || {
            records.in_directory(|directory| {
                let record = records.read_record(directory, run)?;
                let name = format!("collection-{run}.json");
                let plan = read_if_there(directory, &name, records.owner)?
                    .map(|bytes| {
                        serde_json::from_slice(&bytes).map_err(|_| CacheError::Unavailable)
                    })
                    .transpose()?;
                Ok((record, plan))
            })
        })
        .await
        .map_err(|_| CacheError::Unavailable)?
    }
}
/// The file a held installation keeps its bindings, store and owner in.
pub(crate) const INSTALLATION: &str = "installation.json";
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Installation {
    schema: u64,
    pub(crate) bindings: crate::launch_installation::Bindings,
    pub(crate) store_root: PathBuf,
    pub(crate) owner: u32,
}
impl Installation {
    /// The one judgement of an installation.json, whoever read it: the
    /// record reader here and the launch admission (launch_group/inputs.rs)
    /// both ask this, so neither takes bindings from a file the other
    /// refuses (review f08fc664 A1, 68e53553).
    pub(crate) fn judged(bytes: &[u8], owner: u32) -> Result<Self, CacheError> {
        let installation: Self =
            serde_json::from_slice(bytes).map_err(|_| CacheError::Unavailable)?;
        if installation.schema != 1
            || installation.owner != owner
            || !installation.store_root.is_absolute()
            || installation
                .store_root
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(installation)
    }
}
#[async_trait]
impl BrokerRecords for FileRecords {
    async fn read(&self, run: uuid::Uuid) -> Result<Record, CacheError> {
        if run.is_nil() {
            return Err(CacheError::InvalidBinding);
        }
        let records = self.clone();
        tokio::task::spawn_blocking(move || {
            records.in_directory(|directory| records.read_record(directory, run))
        })
        .await
        .map_err(|_| CacheError::Unavailable)?
    }
}
pub(super) fn read_metadata<T: serde::de::DeserializeOwned>(
    directory: &std::fs::File,
    name: &str,
    owner: u32,
) -> Result<T, CacheError> {
    serde_json::from_slice(&read_private(directory, name, owner)?)
        .map_err(|_| CacheError::Unavailable)
}
fn read_private(directory: &std::fs::File, name: &str, owner: u32) -> Result<Vec<u8>, CacheError> {
    read_if_there(directory, name, owner)?.ok_or(CacheError::Unavailable)
}
/// None only when nothing has this name. Every other failure is an error.
fn read_if_there(
    directory: &std::fs::File,
    name: &str,
    owner: u32,
) -> Result<Option<Vec<u8>>, CacheError> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::{io::Read, os::unix::fs::MetadataExt};
    let file = match openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(file) => std::fs::File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(CacheError::Unavailable),
    };
    let meta = file.metadata().map_err(|_| CacheError::Unavailable)?;
    if !meta.is_file() || meta.uid() != owner || meta.mode() & 0o777 != 0o600 || meta.nlink() != 1 {
        return Err(CacheError::Unavailable);
    }
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CacheError::Unavailable)?;
    if bytes.len() > 256 * 1024 {
        return Err(CacheError::Unavailable);
    }
    Ok(Some(bytes))
}
pub(crate) struct Resolver {
    pub records: Arc<dyn BrokerRecords>,
    pub metadata: Arc<dyn Metadata>,
}

#[cfg(test)]
async fn observed_request(request: reqwest::RequestBuilder) -> Observation {
    observe_response(
        request
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(anyhow::Error::from),
    )
    .await
}

#[cfg(test)]
async fn bounded_json(request: reqwest::RequestBuilder) -> Result<Value, CacheError> {
    observed_request(request).await.result
}

#[async_trait]
impl ipc::ScopePort<MetadataOnly> for Resolver {
    async fn resolve(
        &self,
        caller: &ipc::Caller,
        request: &ipc::Request,
    ) -> Result<ipc::Scope<MetadataOnly>, CacheError> {
        // Collection is a different authenticated private transport under design001.
        // Never open a local path or pretend its PVC is mounted in boss.
        // A publication command needs authority no metadata scope can supply.
        if matches!(
            request.phase,
            ipc::Phase::Collect {} | ipc::Phase::Reconcile {}
        ) || request.phase.needs_publication_authority()
        {
            return Err(CacheError::Unavailable);
        }
        if request.schema != 1
            || request.run.is_nil()
            || request.nonce.is_nil()
            || caller.expires_at <= boss_clock_client::wall_now().timestamp()
        {
            return Err(CacheError::InvalidBinding);
        }
        let record = self.records.read(request.run).await?;
        let p = &record.prepared;
        let b = &record.bindings;
        protected_record(&record)?;
        if p.run != request.run.to_string()
            || b.credential != request.credential
            || record.controller_pod_uid != caller.pod_uid
            || record.controller_sa_uid != caller.service_account_uid
            || caller.pod_uid.is_nil()
            || caller.service_account_uid.is_nil()
        {
            return Err(CacheError::InvalidBinding);
        }
        if let ipc::Phase::Acquire { generation, .. } = &request.phase
            && generation != &b.storage_generation
        {
            return Err(CacheError::InvalidBinding);
        }
        let run_original = self.metadata.run(request.run).await?;
        registered_run(&record, &run_original)?;
        let credential_original = self.metadata.credential(&b.credential).await?;
        let row = credential_row(&credential_original)?;
        if !crate::launch_installation::credential_matches(&row, b) {
            return Err(CacheError::InvalidBinding);
        }
        let controller = self
            .metadata
            .native(Resource::Pod, &record.controller_pod)
            .await?;
        let sa = self
            .metadata
            .native(Resource::ControllerAccount, "dev-session")
            .await?;
        native_identity(&controller, "Pod", &record.controller_pod)?;
        native_identity(&sa, "ServiceAccount", "dev-session")?;
        if controller["metadata"]["uid"] != caller.pod_uid.to_string()
            || controller["spec"]["serviceAccountName"] != "dev-session"
            || controller["status"]["phase"] != "Running"
            || sa["metadata"]["uid"] != caller.service_account_uid.to_string()
        {
            return Err(CacheError::InvalidBinding);
        }
        let running = if matches!(request.phase, ipc::Phase::Acquire { .. })
            && record.original_job.is_null()
            && record.original_pod.is_null()
            && record.original_workspace.is_null()
        {
            // Lease acquisition precedes creating/mounting the writable run
            // cache. A lease supplies no compute incarnation; Bind does that.
            None
        } else {
            let spec = crate::launch_job::Spec {
                run_id: &p.run,
                image: &p.image,
                login_secret: &p.login,
                bound: p.bound,
                grace: p.grace,
            };
            let original =
                crate::launch_binding::JobBinding::from_created(&record.original_job, &spec)
                    .map_err(|_| CacheError::InvalidBinding)?;
            let original_pod_name = record.original_pod["metadata"]["name"]
                .as_str()
                .ok_or(CacheError::InvalidBinding)?;
            native_identity(&record.original_pod, "Pod", original_pod_name)?;
            let running = original
                .observe_running(&record.original_job, &named_pod(&record.original_pod))
                .map_err(|_| CacheError::InvalidBinding)?;
            let job = self.metadata.native(Resource::Job, original.name()).await?;
            let pod = self
                .metadata
                .native(Resource::Pod, original_pod_name)
                .await?;
            native_identity(&pod, "Pod", original_pod_name)?;
            running
                .recheck(&job, &named_pod(&pod))
                .map_err(|_| CacheError::InvalidBinding)?;
            let intent = crate::launch_job::workspace_manifest(&spec);
            crate::launch_controller::workspace_identity(&record.original_workspace, &intent)
                .map_err(|_| CacheError::InvalidBinding)?;
            let workspace = self
                .metadata
                .native(
                    Resource::Workspace,
                    intent["metadata"]["name"]
                        .as_str()
                        .ok_or(CacheError::InvalidBinding)?,
                )
                .await?;
            crate::launch_controller::workspace_identity(&workspace, &intent)
                .map_err(|_| CacheError::InvalidBinding)?;
            if workspace["metadata"]["uid"] != record.original_workspace["metadata"]["uid"] {
                return Err(CacheError::InvalidBinding);
            }
            Some(running)
        };
        // A changed protected generation or registry row while resolving is
        // not the generation just judged. These reads remain metadata-only.
        let after = self.records.read(request.run).await?;
        if serde_json::to_value(&record).map_err(|_| CacheError::Unavailable)?
            != serde_json::to_value(after).map_err(|_| CacheError::Unavailable)?
            || self.metadata.credential(&b.credential).await? != credential_original
            || self.metadata.run(request.run).await? != run_original
            || caller.expires_at <= boss_clock_client::wall_now().timestamp()
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(ipc::Scope {
            prepared: record.prepared,
            bindings: record.bindings,
            running,
            terminal: None,
            store_root: record.store_root,
            owner: record.owner,
            verifier: super::files::AwaitingVerification,
            retained: None,
            controller_pod_uid: record.controller_pod_uid,
            controller_service_account_uid: record.controller_sa_uid,
        })
    }
}

pub(crate) fn native_identity(object: &Value, kind: &str, name: &str) -> Result<(), CacheError> {
    if object["apiVersion"] != "v1"
        || object["kind"] != kind
        || object["metadata"]["namespace"] != crate::launch_job::NAMESPACE
        || object["metadata"]["name"] != name
        || !object["metadata"]["deletionTimestamp"].is_null()
        || ["uid", "resourceVersion"].iter().any(|key| {
            object["metadata"][key]
                .as_str()
                .is_none_or(|s| s.is_empty() || s.chars().any(char::is_whitespace))
        })
    {
        Err(CacheError::InvalidBinding)
    } else {
        Ok(())
    }
}
// Adapt one exact named GET to the existing single-Pod posture evaluator.
// This is a local envelope, not a claim that a native list was observed.
pub(super) fn named_pod(pod: &Value) -> Value {
    json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":pod["metadata"]["resourceVersion"]},"items":[pod]})
}

/// One registry row, read bare as the jobs API answers it. This crate
/// reads every single row through `row_or_refuse` (backlog f2eac973), so
/// an envelope the API never sends is refused rather than unwrapped.
fn bare_row(original: &Value, what: &str) -> Result<Value, CacheError> {
    crate::handlers::common::row_or_refuse(original.clone(), what)
        .map_err(|_| CacheError::InvalidBinding)
}

pub(crate) fn credential_row(
    original: &Value,
) -> Result<boss_jobs::credentials::CredentialRow, CacheError> {
    serde_json::from_value(bare_row(original, "the credential read")?)
        .map_err(|_| CacheError::InvalidBinding)
}

pub(super) fn registered_run(record: &Record, original: &Value) -> Result<(), CacheError> {
    registered_execution(&record.prepared, &record.prompt_sha256, original)
}
/// The registered run's own expectation of this execution: an open agent-run
/// whose one active building step names its actor, observer, snapshot and
/// prompt. The launch admission judges a command against it before a protected
/// record exists, so it takes the command's parts rather than a Record (68e53553
/// S4). The row is read bare, as every registry row here is.
pub(crate) fn registered_execution(
    p: &crate::launch_controller::Prepared,
    prompt_sha256: &str,
    original: &Value,
) -> Result<(), CacheError> {
    let run = bare_row(original, "the run read")?;
    let building = run["steps"]
        .as_array()
        .ok_or(CacheError::InvalidBinding)?
        .iter()
        .filter(|s| s["spec_slug"] == "building")
        .collect::<Vec<_>>();
    let [building] = building.as_slice() else {
        return Err(CacheError::InvalidBinding);
    };
    let expectation = &building["metadata"]["worker_start_expectation"];
    if run["id"] != p.run
        || run["kind"] != "agent-run"
        || run["status"] != "open"
        || building["status"] != "active"
        || building["assignee_id"] != p.actor
        || expectation["schema"] != 2
        || expectation["observer"] != p.observer
        || expectation["actor"] != p.actor
        || expectation["snapshot_sha256"] != p.snapshot.sha256
        || expectation["prompt_sha256"] != prompt_sha256
    {
        return Err(CacheError::InvalidBinding);
    }
    Ok(())
}
/// One owner for the existing metadata IPC and private collector's protected
/// installation shape. This validates declarations, never an installed mount.
pub(crate) fn protected_record(record: &Record) -> Result<(), CacheError> {
    let p = &record.prepared;
    let b = &record.bindings;
    if b != &record.installed
        || b.schema != 1
        || b.harness != "codex-exec"
        || p.image != b.image
        || !crate::launch_job::is_pinned(&b.image)
        || p.login != b.secret
        || p.login_file != "auth.json"
        || b.login_file != "auth.json"
        || p.home_env != "CODEX_HOME"
        || p.observer.is_empty()
        || p.actor.is_empty()
        || record.controller_pod_uid.is_nil()
        || record.controller_sa_uid.is_nil()
        || record.prompt_sha256.len() != 64
        || !record.prompt_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !record.store_root.is_absolute()
        || record
            .store_root
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CacheError::InvalidBinding);
    }
    super::Installed::from_binding(b)?;
    Ok(())
}

// Only an actual404 on the trusted named native reader may prove absence.
// A200 Status/code404, route404, another resource or unreadable response refuses.
#[cfg(test)]
async fn bounded_absence(
    request: reqwest::RequestBuilder,
    name: &str,
    plural: &str,
) -> Result<Value, CacheError> {
    judge_absence(&observed_request(request).await.original, name, plural)
}
#[cfg(test)]
pub(crate) mod tests;
