//! Descriptor-confined broker authority; no public response or IPC serializer.

use super::{Generation, Refused};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat, openat2, renameat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};
use uuid::Uuid;

const LIMIT: u64 = 4 * 1024 * 1024;

impl super::Policy {
    pub fn serving(terms: &super::super::broker_stage::Terms) -> Result<Self, Refused> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut executable = std::fs::File::open("/proc/self/exe").map_err(|_| Refused)?;
        let before = executable.metadata().map_err(|_| Refused)?;
        if !before.is_file() || before.len() == 0 || before.len() > 512 * 1024 * 1024 {
            return Err(Refused);
        }
        let mut digest = Sha256::new();
        let mut count = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let n = executable.read(&mut buffer).map_err(|_| Refused)?;
            if n == 0 {
                break;
            }
            count = count.checked_add(n as u64).ok_or(Refused)?;
            if count > before.len() {
                return Err(Refused);
            }
            digest.update(&buffer[..n]);
        }
        if count != before.len()
            || executable
                .metadata()
                .map_err(|_| Refused)?
                .modified()
                .map_err(|_| Refused)?
                != before.modified().map_err(|_| Refused)?
        {
            return Err(Refused);
        }
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let policy = Self {
            artifact_sha256: hex(&digest.finalize()),
            verifier_sha256: hex(&Sha256::digest(include_bytes!("../broker_stage.rs"))),
            issuer: terms.issuer.clone(),
            audience: terms.audience.clone(),
            namespace: terms.namespace.clone(),
            service_account: terms.service_account.clone(),
            max_lifetime_seconds: super::super::broker_stage::MAX_LIFETIME_SECS,
            future_tolerance_seconds: super::super::broker_stage::NOT_BEFORE_LEEWAY_SECS,
            expiry_grace_seconds: super::super::broker_stage::EXPIRY_GRACE_SECS,
        };
        policy.validate()?;
        Ok(policy)
    }
}

impl super::ClockFact {
    pub fn authentication_wall() -> Result<Self, Refused> {
        use rustix::time::{ClockId, clock_gettime};
        let monotonic = clock_gettime(ClockId::Monotonic);
        let realtime = clock_gettime(ClockId::Realtime);
        let boot_id =
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|_| Refused)?;
        let boot_id = boot_id.trim().to_string();
        if Uuid::parse_str(&boot_id).map_err(|_| Refused)?.is_nil() {
            return Err(Refused);
        }
        let monotonic_nanos = u64::try_from(monotonic.tv_sec)
            .map_err(|_| Refused)?
            .checked_mul(1_000_000_000)
            .and_then(|s| {
                u64::try_from(monotonic.tv_nsec)
                    .ok()
                    .and_then(|n| s.checked_add(n))
            })
            .ok_or(Refused)?;
        let fact = Self {
            unix_seconds: realtime.tv_sec,
            source: "CLOCK_REALTIME".into(),
            boot_id,
            monotonic_nanos,
        };
        fact.validate()?;
        Ok(fact)
    }
}

pub(super) fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The directory and its files remain writable only by the trusted broker or
/// installer. Each live handle pins its operation-lock inode; a retained pin
/// is checked against independently opened/named locks around every operation.
/// Reopening does not claim an inode was historically unchanged: historical
/// proof consumers must also verify the installation/custody chain and bind a
/// separate current serving owner. No file permission check attests host root.
pub struct FileAuthority {
    root: File,
    // Identity pin only. Each operation opens an independent description for
    // serialization; cloning this FD would not serialize concurrent threads.
    operation_lock: File,
    owner: u32,
    installation: Uuid,
    generation: Uuid,
}

pub struct ServingAuthority {
    // Kept until the last endpoint/supervisor drops this authority. A process
    // replacement cannot own this generation while an old reader can run.
    serving_owner: Arc<File>,
    store: Arc<FileAuthority>,
    policy: super::Policy,
    terms: super::super::broker_stage::Terms,
    keys: Arc<dyn super::super::broker_stage::StageKeys>,
}
impl ServingAuthority {
    async fn operation<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Generation) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let store = self.store.clone();
        let serving_owner = self.serving_owner.clone();
        tokio::task::spawn_blocking(move || {
            let _serving_owner = serving_owner;
            // No tracing callsite runs inside a generation change, so nothing
            // here can log authority state. The issuer branch wrapped this in a
            // thread-scoped NoSubscriber; that is refused tree-wide, because the
            // first thread to reach a callsite caches its interest for the whole
            // process and could silence a shared callsite everywhere (pin
            // a_log_capturing_test_owns_its_process, backlog 8a2b216a gap 3).
            store.change(operation)
        })
        .await
        .map_err(|_| Refused)?
    }
}
#[async_trait::async_trait]
impl super::GenerationAuthority for ServingAuthority {
    fn installation(&self) -> Uuid {
        self.store.installation
    }
    fn generation(&self) -> Uuid {
        self.store.generation
    }
    fn policy(&self) -> super::Policy {
        self.policy.clone()
    }
    async fn register_compute_group(
        &self,
        group: Uuid,
        intent: serde_json::Value,
    ) -> Result<(), Refused> {
        self.operation(move |s| s.register_compute_group(group, intent))
            .await
    }
    async fn start_compute_group(&self, group: Uuid) -> Result<(), Refused> {
        self.operation(move |s| s.start_compute_group(group)).await
    }
    async fn cancel_compute_group(&self, group: Uuid) -> Result<(), Refused> {
        self.operation(move |s| s.cancel_compute_group(group)).await
    }
    async fn register_group_collector(
        &self,
        group: Uuid,
        launch: Uuid,
        intent: serde_json::Value,
    ) -> Result<(), Refused> {
        self.operation(move |s| s.register_group_collector(group, launch, intent))
            .await
    }
    async fn reserve_create(&self, launch: Uuid) -> Result<(), Refused> {
        self.operation(move |s| s.reserve_create(launch)).await
    }
    async fn delete_reply(
        &self,
        launch: Uuid,
        invocation: Uuid,
        reply: serde_json::Value,
    ) -> Result<(), Refused> {
        self.operation(move |s| s.delete_reply(launch, invocation, reply))
            .await
    }
    async fn start_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        request: serde_json::Value,
    ) -> Result<super::Deletion, Refused> {
        self.operation(move |s| s.start_delete(launch, invocation, request))
            .await
    }
    async fn finish_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        completion: serde_json::Value,
    ) -> Result<(), Refused> {
        self.operation(move |s| s.finish_delete(launch, invocation, completion))
            .await
    }
    async fn job_created(
        &self,
        launch: Uuid,
        job: serde_json::Value,
    ) -> Result<serde_json::Value, Refused> {
        self.operation(move |s| s.job_created(launch, job)).await
    }
    async fn created(
        &self,
        launch: Uuid,
        job: serde_json::Value,
        pod: serde_json::Value,
    ) -> Result<(), Refused> {
        self.operation(move |s| s.created(launch, job, pod)).await
    }
    async fn collector(&self, launch: Uuid) -> Result<Option<super::Collector>, Refused> {
        self.operation(move |s| s.collector(launch)).await
    }
    async fn admit(
        &self,
        launch: Uuid,
        permit: Uuid,
        authentication_original: serde_json::Value,
    ) -> Result<(), Refused> {
        let policy = self.policy.clone();
        let terms = self.terms.clone();
        let keys = self.keys.clone();
        self.operation(move |s| {
            use base64::Engine;
            let clock = super::ClockFact::authentication_wall()?;
            let token = authentication_original["token"].as_str().ok_or(Refused)?;
            super::super::broker_stage::verify(token, &terms, keys.as_ref(), clock.unix_seconds).map_err(|_| Refused)?;
            let claims: serde_json::Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).ok_or(Refused)?).map_err(|_| Refused)?).map_err(|_| Refused)?;
            let pod = &s.launches.get(&launch).and_then(|l| l.originals.as_ref()).ok_or(Refused)?.1;
            let uid = pod.pointer("/metadata/uid").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).ok_or(Refused)?;
            if claims.pointer("/kubernetes.io/pod/uid").and_then(serde_json::Value::as_str) != Some(uid) { return Err(Refused); }
            let invocation:Uuid=serde_json::from_value(authentication_original["invocation"].clone()).map_err(|_|Refused)?;
            s.admit(launch, permit, serde_json::json!({"invocation":invocation,"serving_policy":policy,"authentication_clock":clock,"original":authentication_original}))
        }).await
    }
    async fn finish(&self, permit: Uuid, completion: serde_json::Value) -> Result<(), Refused> {
        self.operation(move |s| s.finish(permit, completion)).await
    }
    async fn begin(&self, launch: Uuid, permit: Uuid, invocation: Uuid) -> Result<(), Refused> {
        self.operation(move |s| s.begin(launch, permit, invocation))
            .await
    }
    async fn seal(&self) -> Result<(), Refused> {
        let policy = self.policy.clone();
        self.operation(move |s| s.seal(&policy, &super::ClockFact::authentication_wall()?))
            .await
    }
    async fn completed_compute_group(&self, group: Uuid) -> Result<super::CompletedGroup, Refused> {
        let policy = self.policy.clone();
        self.operation(move |state| {
            if state.accepted_policy.as_ref() != Some(&policy) {
                return Err(Refused);
            }
            state.completed_compute_group(group)
        })
        .await
    }
    async fn closure(&self) -> Result<super::Closure, Refused> {
        let store = self.store.clone();
        let policy = self.policy.clone();
        let serving_owner = self.serving_owner.clone();
        tokio::task::spawn_blocking(move || {
            let _serving_owner = serving_owner;
            let state = store.read()?;
            let closure = state.closure()?;
            if closure.policy != policy {
                return Err(Refused);
            }
            Ok(closure.clone())
        })
        .await
        .map_err(|_| Refused)?
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    revision: Uuid,
    sha256: String,
}

fn open(root: &File, name: &str, flags: OFlags) -> Result<File, Refused> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(Refused);
    }
    openat(
        root,
        name,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        // mode-bits-ok: private broker generation state and originals only
        Mode::from_bits_truncate(0o600),
    )
    .map(File::from)
    .map_err(|_| Refused)
}
fn metadata(file: &File, owner: u32) -> Result<std::fs::Metadata, Refused> {
    let m = file.metadata().map_err(|_| Refused)?;
    if !m.is_file()
        || m.uid() != owner
        || m.nlink() != 1
        || m.mode() & 0o777 != 0o600
        || m.len() > LIMIT
    {
        return Err(Refused);
    }
    Ok(m)
}
fn read(root: &File, name: &str, owner: u32) -> Result<Vec<u8>, Refused> {
    let mut file = open(root, name, OFlags::RDONLY)?;
    let before = metadata(&file, owner)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Refused)?;
    let after = metadata(&file, owner)?;
    if bytes.len() as u64 != before.len()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(Refused);
    }
    Ok(bytes)
}
fn retain(root: &File, name: &str, bytes: &[u8], owner: u32) -> Result<(), Refused> {
    let mut file = open(root, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
    metadata(&file, owner)?;
    file.write_all(bytes).map_err(|_| Refused)?;
    file.sync_all().map_err(|_| Refused)?;
    root.sync_all().map_err(|_| Refused)
}
impl FileAuthority {
    /// Close a predecessor without granting any successor body authority.
    /// The old serving lock must have ended. Preserve its recorded verifier
    /// policy and all original authentication evidence; native operations and
    /// clock discontinuity still prevent a closure. This is not native absence.
    pub fn recover_closed(self) -> Result<super::Closure, Refused> {
        let owner = open(&self.root, "serving.lock", OFlags::RDWR | OFlags::CREATE)?;
        metadata(&owner, self.owner)?;
        owner.try_lock().map_err(|_| Refused)?;
        let clock = super::ClockFact::authentication_wall()?;
        let replacement = Uuid::new_v4();
        self.change(|state| {
            if let Some(closure) = &state.closure {
                return Ok(closure.clone());
            }
            let policy = state.accepted_policy.clone().ok_or(Refused)?;
            if state
                .last_authentication_clock
                .as_ref()
                .is_none_or(|previous| !clock.follows(previous))
            {
                return Err(Refused);
            }
            state.closing = true;
            for admission in state.admissions.values_mut() {
                if admission.completion.is_none() {
                    admission.completion = Some(serde_json::json!({
                        "invocation":admission.reader.unwrap_or(admission.authorization_invocation),
                        "cancelled_after_owner_exit":true,
                        "replacement_instance":replacement,
                        "authentication_clock":clock,
                        "quiescence":"exclusive-serving-owner-lock",
                        "predecessor_policy_preserved":true
                    }));
                }
            }
            state.seal(&policy, &clock)?;
            Ok(state.closure()?.clone())
        })
    }
    pub fn serving(
        self,
        terms: super::super::broker_stage::Terms,
        keys: Arc<dyn super::super::broker_stage::StageKeys>,
    ) -> Result<ServingAuthority, Refused> {
        let serving_owner = open(&self.root, "serving.lock", OFlags::RDWR | OFlags::CREATE)?;
        metadata(&serving_owner, self.owner)?;
        serving_owner.try_lock().map_err(|_| Refused)?;
        let policy = super::Policy::serving(&terms)?;
        let replacement_instance = Uuid::new_v4();
        let clock = super::ClockFact::authentication_wall()?;
        // The lifetime lock is retained by every private operation, including
        // blocking operations whose async waiter was cancelled. Acquiring it
        // proves that no previous serving owner can begin or continue a body
        // operation. Revoke its unused/unfinished permits durably before this
        // replacement exposes an endpoint; preserve their whole originals.
        // This says nothing about native create/delete acknowledgements.
        self.change(|state| {
            match &state.accepted_policy {
                Some(original) if *original != policy => return Err(Refused),
                None => {
                    // A fresh owner records its actual executable policy
                    // before exposing admission. An older populated store with
                    // no policy has lost provenance; a successor cannot fill
                    // that gap with its own artifact.
                    if state.closing || !state.launches.is_empty() || !state.admissions.is_empty() {
                        return Err(Refused);
                    }
                    state.accepted_policy = Some(policy.clone());
                    state.last_authentication_clock = Some(clock.clone());
                }
                Some(_) => {
                    if state
                        .last_authentication_clock
                        .as_ref()
                        .is_none_or(|previous| !clock.follows(previous))
                    {
                        return Err(Refused);
                    }
                }
            }
            for admission in state.admissions.values_mut() {
                if admission.completion.is_none() {
                    admission.completion = Some(serde_json::json!({
                        "invocation":admission.reader.unwrap_or(admission.authorization_invocation),
                        "cancelled_after_owner_exit":true,
                        "replacement_instance":replacement_instance,
                        "authentication_clock":clock,
                        "quiescence":"exclusive-serving-owner-lock"
                    }));
                }
            }
            Ok(())
        })?;
        Ok(ServingAuthority {
            serving_owner: Arc::new(serving_owner),
            store: Arc::new(self),
            policy,
            terms,
            keys,
        })
    }
    fn directory(
        path: &Path,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
        create: bool,
    ) -> Result<Self, Refused> {
        if installation.is_nil() || generation.is_nil() {
            return Err(Refused);
        }
        let root = File::from(
            openat2(
                rustix::fs::CWD,
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::NO_SYMLINKS,
            )
            .map_err(|_| Refused)?,
        );
        Self::directory_file(root, owner, installation, generation, create)
    }
    fn directory_file(
        root: File,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
        create: bool,
    ) -> Result<Self, Refused> {
        if installation.is_nil() || generation.is_nil() {
            return Err(Refused);
        }
        let m = root.metadata().map_err(|_| Refused)?;
        if !m.is_dir() || m.uid() != owner || m.mode() & 0o777 != 0o700 {
            return Err(Refused);
        }
        if create {
            let mut directory = rustix::fs::Dir::read_from(&root).map_err(|_| Refused)?;
            while let Some(entry) = directory.read() {
                let entry = entry.map_err(|_| Refused)?;
                if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
                    return Err(Refused);
                }
            }
        }
        let flags = OFlags::RDWR
            | if create {
                OFlags::CREATE | OFlags::EXCL
            } else {
                OFlags::empty()
            };
        let operation_lock = open(&root, "generation.lock", flags)?;
        metadata(&operation_lock, owner)?;
        if create {
            root.sync_all().map_err(|_| Refused)?;
        }
        Ok(Self {
            root,
            operation_lock,
            owner,
            installation,
            generation,
        })
    }
    fn child(
        parent: &File,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
        create: bool,
    ) -> Result<Self, Refused> {
        let metadata = parent.metadata().map_err(|_| Refused)?;
        if installation.is_nil()
            || generation.is_nil()
            || !metadata.is_dir()
            || metadata.uid() != owner
            || metadata.mode() & 0o777 != 0o700
        {
            return Err(Refused);
        }
        let name = format!("generation-{generation}");
        if create {
            // mode-bits-ok: descriptor-confined broker-only generation directory.
            rustix::fs::mkdirat(parent, &name, Mode::from_bits_truncate(0o700))
                .map_err(|_| Refused)?;
            parent.sync_all().map_err(|_| Refused)?;
        }
        let root = File::from(
            openat2(
                parent,
                &name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
            )
            .map_err(|_| Refused)?,
        );
        Self::directory_file(root, owner, installation, generation, create)
    }
    /// Fixed UUID-derived child of the already-confined installation. A
    /// missing/corrupt original is never bootstrapped by this reader.
    pub fn open_child(
        parent: &File,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
    ) -> Result<Self, Refused> {
        let store = Self::child(parent, owner, installation, generation, false)?;
        store.read()?;
        Ok(store)
    }
    /// Creation is exclusive and happens only after the generation's durable
    /// producer reservation. Lost acknowledgement is reconciled by open_child;
    /// neither a retry nor an existing empty directory permits reinitializing.
    pub fn initialize_child(
        parent: &File,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
    ) -> Result<Self, Refused> {
        let store = Self::child(parent, owner, installation, generation, true)?;
        Self::initialize_store(store)
    }
    fn verify_operation_lock(&self, acquired: &File) -> Result<(), Refused> {
        let current = open(&self.root, "generation.lock", OFlags::RDWR)?;
        for file in [&current, acquired, &self.operation_lock] {
            metadata(file, self.owner)?;
        }
        let pinned = self.operation_lock.metadata().map_err(|_| Refused)?;
        for file in [&current, acquired] {
            let observed = file.metadata().map_err(|_| Refused)?;
            if observed.dev() != pinned.dev() || observed.ino() != pinned.ino() {
                return Err(Refused);
            }
        }
        Ok(())
    }
    fn lock(&self) -> Result<File, Refused> {
        let lock = open(&self.root, "generation.lock", OFlags::RDWR)?;
        self.verify_operation_lock(&lock)?;
        lock.lock().map_err(|_| Refused)?;
        self.verify_operation_lock(&lock)?;
        Ok(lock)
    }
    /// Only the protected installer creates this record, exactly once. Missing
    /// state after a partial installation is UNKNOWN, never an empty generation.
    pub fn initialize(
        path: &Path,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
    ) -> Result<Self, Refused> {
        let store = Self::directory(path, owner, installation, generation, true)?;
        Self::initialize_store(store)
    }
    fn initialize_store(store: Self) -> Result<Self, Refused> {
        let _lock = store.lock()?;
        retain(
            &store.root,
            "original.json",
            &serde_json::to_vec(&(store.installation, store.generation)).map_err(|_| Refused)?,
            store.owner,
        )?;
        store.verify_operation_lock(&_lock)?;
        store.save(&Generation::new(store.installation, store.generation))?;
        store.verify_operation_lock(&_lock)?;
        Ok(store)
    }
    pub fn open(
        path: &Path,
        owner: u32,
        installation: Uuid,
        generation: Uuid,
    ) -> Result<Self, Refused> {
        let store = Self::directory(path, owner, installation, generation, false)?;
        store.read()?;
        Ok(store)
    }
    fn load(&self) -> Result<Generation, Refused> {
        let original: (Uuid, Uuid) =
            serde_json::from_slice(&read(&self.root, "original.json", self.owner)?)
                .map_err(|_| Refused)?;
        if original != (self.installation, self.generation) {
            return Err(Refused);
        }
        let pointer: Pointer = serde_json::from_slice(&read(&self.root, "state.json", self.owner)?)
            .map_err(|_| Refused)?;
        if pointer.revision.is_nil() {
            return Err(Refused);
        }
        let bytes = read(
            &self.root,
            &format!("snapshot-{}.json", pointer.revision),
            self.owner,
        )?;
        if hash(&bytes) != pointer.sha256 {
            return Err(Refused);
        }
        let state: Generation = serde_json::from_slice(&bytes).map_err(|_| Refused)?;
        if state.installation != self.installation || state.generation != self.generation {
            return Err(Refused);
        }
        state.valid()?;
        Ok(state)
    }
    fn save(&self, state: &Generation) -> Result<(), Refused> {
        let bytes = serde_json::to_vec(state).map_err(|_| Refused)?;
        if bytes.len() as u64 > LIMIT {
            return Err(Refused);
        }
        let revision = Uuid::new_v4();
        retain(
            &self.root,
            &format!("snapshot-{revision}.json"),
            &bytes,
            self.owner,
        )?;
        let pointer = serde_json::to_vec(&Pointer {
            revision,
            sha256: hash(&bytes),
        })
        .map_err(|_| Refused)?;
        let temporary = format!("next-{revision}.json");
        retain(&self.root, &temporary, &pointer, self.owner)?;
        renameat(&self.root, temporary, &self.root, "state.json").map_err(|_| Refused)?;
        self.root.sync_all().map_err(|_| Refused)
    }
    fn read_retained(&self) -> Result<Generation, Refused> {
        // Initialization alone creates the lock. Both ordinary and historical
        // readers now require its retained identity and an unchanged named FD.
        self.read()
    }
    /// Read the retained native reader-ended proof under this historical
    /// descriptor's ORIGINAL accepted policy. This creates no serving owner,
    /// admission, permit, native send or generation closure. The caller must
    /// separately bind historical custody and the current serving descriptor.
    /// The returned policy is historical evidence, never current authority.
    pub fn retained_completed_group(
        &self,
        group: Uuid,
    ) -> Result<(super::CompletedGroup, super::Policy), Refused> {
        let directory = self.root.metadata().map_err(|_| Refused)?;
        if !directory.is_dir() || directory.uid() != self.owner || directory.mode() & 0o777 != 0o700
        {
            return Err(Refused);
        }
        let state = self.read_retained()?;
        let policy = state.accepted_policy.clone().ok_or(Refused)?;
        policy.validate()?;
        let proof = state.completed_compute_group(group)?;
        Ok((proof, policy))
    }
    /// Compare actual confined directory and retained live serving-lock
    /// descriptors, then the current protected accepted policy. Equal IDs or
    /// copied state bytes alone prove none of those custody relationships.
    /// This check grants no native, collection or publication authority.
    pub fn matches_serving(&self, serving: &ServingAuthority) -> Result<(), Refused> {
        if self.owner != serving.store.owner
            || self.installation != serving.store.installation
            || self.generation != serving.store.generation
        {
            return Err(Refused);
        }
        let expected = serving.store.root.metadata().map_err(|_| Refused)?;
        let actual = self.root.metadata().map_err(|_| Refused)?;
        for directory in [&expected, &actual] {
            if !directory.is_dir()
                || directory.uid() != self.owner
                || directory.mode() & 0o777 != 0o700
            {
                return Err(Refused);
            }
        }
        if actual.dev() != expected.dev() || actual.ino() != expected.ino() {
            return Err(Refused);
        }
        let current_lock = open(&self.root, "serving.lock", OFlags::RDONLY)?;
        metadata(&current_lock, self.owner)?;
        metadata(&serving.serving_owner, self.owner)?;
        let current = current_lock.metadata().map_err(|_| Refused)?;
        let held = serving.serving_owner.metadata().map_err(|_| Refused)?;
        if current.dev() != held.dev() || current.ino() != held.ino() {
            return Err(Refused);
        }
        self.verify_operation_lock(&serving.store.operation_lock)?;
        let current_state = self.read_retained()?;
        if current_state.accepted_policy.as_ref() != Some(&serving.policy) {
            return Err(Refused);
        }
        Ok(())
    }
    pub fn read(&self) -> Result<Generation, Refused> {
        let lock = self.lock()?;
        let state = self.load()?;
        self.verify_operation_lock(&lock)?;
        Ok(state)
    }
    /// Retain a closing transition even if outstanding authority prevents its
    /// final seal. A second process shares this exact OS lock and durable state.
    pub(super) fn change<T>(
        &self,
        operation: impl FnOnce(&mut Generation) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        let lock = self.lock()?;
        let mut state = self.load()?;
        let before = serde_json::to_vec(&state).map_err(|_| Refused)?;
        let result = operation(&mut state);
        self.verify_operation_lock(&lock)?;
        if serde_json::to_vec(&state).map_err(|_| Refused)? != before {
            self.save(&state)?;
        }
        self.verify_operation_lock(&lock)?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::generation::tests::{clock, policy};
    use serde_json::json;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[tokio::test]
    async fn compute_group_refusal_and_unknown_attempt_survive_real_descriptor_reopening() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        for attempted in [false, true] {
            let root = boss_testing::scratch_dir("generation-compute-group-restart");
            // mode-bits-ok: confined synthetic broker generation store.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            let owner = root.metadata().unwrap().uid();
            let installation = Uuid::new_v4();
            let generation = Uuid::new_v4();
            let authority = FileAuthority::initialize(&root, owner, installation, generation)
                .unwrap()
                .serving(signed::terms(), Arc::new(signed::keys()))
                .unwrap();
            let group = Uuid::new_v4();
            let intent = json!({"group":"original protected compute admission"});
            authority
                .register_compute_group(group, intent.clone())
                .await
                .unwrap();
            if attempted {
                authority.start_compute_group(group).await.unwrap();
            }
            assert!(authority.seal().await.is_err());
            drop(authority);
            let store = FileAuthority::open(&root, owner, installation, generation).unwrap();
            let recovered = store.read().unwrap();
            assert!(recovered.compute_groups_closing);
            assert!(
                !recovered.closing,
                "a refused compute drain must retain its original collector route"
            );
            assert_eq!(recovered.compute_groups[&group].intent, intent);
            assert_eq!(recovered.compute_groups[&group].attempt_started, attempted);
            if attempted {
                assert!(
                    store.recover_closed().is_err(),
                    "old serving-lock absence cannot erase a native attempt"
                );
                assert!(
                    FileAuthority::open(&root, owner, installation, generation)
                        .unwrap()
                        .read()
                        .unwrap()
                        .closure()
                        .is_err()
                );
            } else {
                let authority = store
                    .serving(signed::terms(), Arc::new(signed::keys()))
                    .unwrap();
                assert!(
                    authority
                        .register_compute_group(Uuid::new_v4(), json!({"new":"group"}))
                        .await
                        .is_err()
                );
                authority.cancel_compute_group(group).await.unwrap();
                authority.seal().await.unwrap();
                let closure = authority.closure().await.unwrap();
                assert_eq!(closure.schema, 3);
                closure.validate_bound(&authority.policy()).unwrap();
                assert_eq!(closure.compute_groups.len(), 1);
                assert!(closure.collectors.is_empty());
            }
        }
    }

    #[test]
    fn generation_children_stay_under_the_protected_installation_descriptor() {
        let root = boss_testing::scratch_dir("generation-child-descriptor");
        // mode-bits-ok: confined synthetic installation directory.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let directory = File::open(&root).unwrap();
        let owner = directory.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        assert!(FileAuthority::open_child(&directory, owner, installation, generation).is_err());
        let store =
            FileAuthority::initialize_child(&directory, owner, installation, generation).unwrap();
        store
            .change(|state| state.seal(&policy(), &clock(1000)))
            .unwrap();
        let original = store.read().unwrap().closure().unwrap().clone();
        let reopened =
            FileAuthority::open_child(&directory, owner, installation, generation).unwrap();
        assert!(reopened.read().unwrap().closure().unwrap() == &original);
        assert!(
            FileAuthority::initialize_child(&directory, owner, installation, generation).is_err()
        );
        assert!(FileAuthority::open_child(&directory, owner, Uuid::new_v4(), generation).is_err());
        assert!(
            FileAuthority::initialize_child(&directory, owner, installation, Uuid::nil()).is_err()
        );
        let foreign = boss_testing::scratch_dir("generation-child-symlink");
        // mode-bits-ok: confined synthetic installation directory.
        std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(
            root.join(format!("generation-{generation}")),
            foreign.join(format!("generation-{generation}")),
        )
        .unwrap();
        assert!(
            FileAuthority::open_child(
                &File::open(foreign).unwrap(),
                owner,
                installation,
                generation
            )
            .is_err()
        );
    }

    #[test]
    fn serving_descriptor_binding_rejects_a_complete_copy_with_identical_ids_and_policy() {
        use crate::credentials::broker_stage::tests as signed;
        let root = boss_testing::scratch_dir("generation-serving-descriptor-original");
        let copy = boss_testing::scratch_dir("generation-serving-descriptor-copy");
        for directory in [&root, &copy] {
            // mode-bits-ok: private synthetic generation descriptor fixture.
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let serving = FileAuthority::initialize(&root, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        let actual = FileAuthority::open(&root, owner, installation, generation).unwrap();
        assert!(actual.matches_serving(&serving).is_ok());
        for entry in std::fs::read_dir(&root).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
        }
        let copied = FileAuthority::open(&copy, owner, installation, generation).unwrap();
        assert_eq!(
            serde_json::to_vec(&copied.read().unwrap()).unwrap(),
            serde_json::to_vec(&actual.read().unwrap()).unwrap()
        );
        assert!(
            copied.matches_serving(&serving).is_err(),
            "same complete state and policy do not prove the held descriptor"
        );
        std::fs::rename(
            root.join("serving.lock"),
            root.join("previous-serving.lock"),
        )
        .unwrap();
        let replacement =
            open(&actual.root, "serving.lock", OFlags::RDWR | OFlags::CREATE).unwrap();
        metadata(&replacement, owner).unwrap();
        assert!(
            actual.matches_serving(&serving).is_err(),
            "replacement lock path must not stand for the actual retained serving owner"
        );
        drop(replacement);
        std::fs::rename(
            root.join("previous-serving.lock"),
            root.join("serving.lock"),
        )
        .unwrap();
        actual.matches_serving(&serving).unwrap();
        std::fs::rename(
            root.join("generation.lock"),
            root.join("previous-generation.lock"),
        )
        .unwrap();
        assert!(
            actual.matches_serving(&serving).is_err(),
            "a missing original operation lock cannot be repaired by a proof read"
        );
        assert!(
            !root.join("generation.lock").exists(),
            "proof reads must not create replacement lock state"
        );
        assert!(
            FileAuthority::open(&root, owner, installation, generation).is_err(),
            "reopening cannot bootstrap a missing operation lock"
        );
        assert!(!root.join("generation.lock").exists());
    }

    #[tokio::test]
    async fn a_replaced_generation_lock_never_commits_the_inflight_writer() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        let root = boss_testing::scratch_dir("generation-operation-lock-race");
        // mode-bits-ok: confined synthetic generation race fixture.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let serving = Arc::new(
            FileAuthority::initialize(&root, owner, installation, generation)
                .unwrap()
                .serving(signed::terms(), Arc::new(signed::keys()))
                .unwrap(),
        );
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let group = Uuid::new_v4();
        let writer = tokio::spawn({
            let serving = serving.clone();
            let entered = entered.clone();
            let release = release.clone();
            async move {
                serving
                    .operation(move |state| {
                        entered.wait();
                        release.wait();
                        state.register_compute_group(group, json!({"intent":"must-not-commit"}))
                    })
                    .await
            }
        });
        tokio::task::spawn_blocking({
            let root = root.clone();
            move || {
                entered.wait();
                std::fs::rename(
                    root.join("generation.lock"),
                    root.join("retained-operation.lock"),
                )
                .unwrap();
                let directory = File::open(&root).unwrap();
                let replacement = open(
                    &directory,
                    "generation.lock",
                    OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
                )
                .unwrap();
                metadata(&replacement, owner).unwrap();
                release.wait();
            }
        })
        .await
        .unwrap();
        assert!(
            writer.await.unwrap().is_err(),
            "a writer holding the replaced inode must refuse before commit"
        );
        let reopened = FileAuthority::open(&root, owner, installation, generation).unwrap();
        assert!(
            reopened.matches_serving(&serving).is_err(),
            "a new named lock cannot impersonate the active owner's retained descriptor"
        );
        assert!(!reopened.read().unwrap().compute_groups.contains_key(&group));
        assert_eq!(serving.installation(), installation);
    }

    #[test]
    fn serving_policy_is_original_before_any_collector_admission() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        let root = boss_testing::scratch_dir("generation-serving-policy-original");
        // mode-bits-ok: synthetic broker-only generation state.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let serving = FileAuthority::initialize(&root, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        let actual_policy = serving.policy();
        drop(serving);
        let original = FileAuthority::open(&root, owner, installation, generation)
            .unwrap()
            .read()
            .unwrap();
        assert!(
            original.accepted_policy.as_ref() == Some(&actual_policy),
            "a crash before the first admission must not lose the actual serving artifact/policy"
        );
        let closure = FileAuthority::open(&root, owner, installation, generation)
            .unwrap()
            .recover_closed()
            .unwrap();
        assert!(closure.policy == actual_policy);
        assert!(closure.completed_admissions.is_empty());
    }

    #[test]
    fn recovery_closes_with_the_recorded_policy_and_refuses_unknown_native_operations() {
        for unknown_create in [false, true] {
            let root = boss_testing::scratch_dir("generation-retiring-original-policy");
            // mode-bits-ok: synthetic broker-only generation state.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            let owner = root.metadata().unwrap().uid();
            let installation = Uuid::new_v4();
            let generation = Uuid::new_v4();
            let store = FileAuthority::initialize(&root, owner, installation, generation).unwrap();
            let launch = Uuid::new_v4();
            let permit = Uuid::new_v4();
            let original_policy = policy();
            let original_clock = super::super::ClockFact::authentication_wall().unwrap();
            store.change(|state| {
                state.unlinked(launch, json!({"intent":"original"}));
                state.created(launch, json!({"job":"original"}), json!({"pod":"original"}))?;
                state.admit(launch, permit, json!({"invocation":permit,"serving_policy":original_policy,"authentication_clock":original_clock,"token":"synthetic-old-original"}))?;
                if unknown_create { state.unlinked(Uuid::new_v4(), json!({"native_create":"unknown"})); }
                Ok(())
            }).unwrap();
            let lock = open(&store.root, "serving.lock", OFlags::RDWR | OFlags::CREATE).unwrap();
            lock.try_lock().unwrap();
            assert!(
                FileAuthority::open(&root, owner, installation, generation)
                    .unwrap()
                    .recover_closed()
                    .is_err(),
                "an actual old owner prevents recovery"
            );
            drop(lock);
            let result = FileAuthority::open(&root, owner, installation, generation)
                .unwrap()
                .recover_closed();
            if unknown_create {
                assert!(
                    result.is_err(),
                    "exclusive ownership does not invent native CREATE acknowledgement"
                );
                assert!(store.read().unwrap().closing);
            } else {
                let closure = result.unwrap();
                assert!(closure.policy == original_policy);
                assert!(closure.seal.follows(&original_clock));
                assert_eq!(
                    closure.accepted_authority_expires_at,
                    closure.seal.unix_seconds + 630
                );
                assert!(
                    closure.completed_admissions[&permit]["cancelled_after_owner_exit"]
                        .as_bool()
                        .unwrap()
                );
                assert!(
                    FileAuthority::open(&root, owner, installation, generation)
                        .unwrap()
                        .recover_closed()
                        .unwrap()
                        == closure
                );
                let kept = &store.read().unwrap().admissions[&permit].authentication_original;
                assert_eq!(kept["token_sha256"], hash(b"synthetic-old-original"));
                assert!(kept.get("token").is_none());
            }
        }
    }

    #[test]
    fn descriptor_state_serializes_body_grants_with_drain_and_survives_reopen() {
        let root = boss_testing::scratch_dir("generation-durable-drain");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = uuid::Uuid::new_v4();
        let generation = uuid::Uuid::new_v4();
        let store = FileAuthority::initialize(&root, owner, installation, generation).unwrap();
        let launch = uuid::Uuid::new_v4();
        store
            .change(|s| {
                s.unlinked(launch, json!({"intent":"original"}));
                Ok(())
            })
            .unwrap();
        store
            .change(|s| s.created(launch, json!({"job":"original"}), json!({"pod":"original"})))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        store.change(|s| s.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900),"token":"synthetic-private-authentication"}))).unwrap();
        assert!(store.change(|s| s.seal(&policy(), &clock(1000))).is_err());
        drop(store);
        let store = FileAuthority::open(&root, owner, installation, generation).unwrap();
        assert!(
            store
                .change(|s| s.admit(launch, uuid::Uuid::new_v4(), json!({})))
                .is_err()
        );
        assert!(store.read().unwrap().closure().is_err());
        store
            .change(|s| s.finish(permit, json!({"invocation":permit,"body_finished":true})))
            .unwrap();
        store.change(|s| s.seal(&policy(), &clock(1001))).unwrap();
        let original = store.read().unwrap().closure().unwrap().clone();
        drop(store);
        let reopened = FileAuthority::open(&root, owner, installation, generation).unwrap();
        assert!(reopened.read().unwrap().closure().unwrap() == &original);
        assert!(
            reopened
                .change(|s| s.register_compute_group(uuid::Uuid::new_v4(), json!({})))
                .is_err()
        );
        assert!(
            FileAuthority::initialize(&root, owner, installation, uuid::Uuid::new_v4()).is_err()
        );
    }

    #[test]
    fn private_generation_never_follows_a_symlink_or_accepts_lost_state_as_empty() {
        let root = boss_testing::scratch_dir("generation-confined");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = uuid::Uuid::new_v4();
        let generation = uuid::Uuid::new_v4();
        FileAuthority::initialize(&root, owner, installation, generation).unwrap();
        std::fs::rename(root.join("state.json"), root.join("original-state.json")).unwrap();
        assert!(FileAuthority::open(&root, owner, installation, generation).is_err());
        assert!(FileAuthority::initialize(&root, owner, installation, generation).is_err());
        symlink(root.join("original-state.json"), root.join("state.json")).unwrap();
        assert!(FileAuthority::open(&root, owner, installation, generation).is_err());
    }

    #[tokio::test]
    async fn exclusive_replacement_cancels_old_body_slots_but_never_fills_unknown_native_creates() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        let root = boss_testing::scratch_dir("generation-process-loss");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let authority = FileAuthority::initialize(&root, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        let launch = Uuid::new_v4();
        let pod = Uuid::new_v4();
        let permit = Uuid::new_v4();
        authority
            .store
            .change(|s| {
                s.unlinked(launch, json!({"intent":"original"}));
                Ok(())
            })
            .unwrap();
        authority
            .created(
                launch,
                json!({"job":"original"}),
                json!({"metadata":{"uid":pod}}),
            )
            .await
            .unwrap();
        let mut claims = signed::claims_at(
            super::super::ClockFact::authentication_wall()
                .unwrap()
                .unix_seconds,
        );
        claims["kubernetes.io"]["pod"] = json!({"uid":pod});
        authority
            .admit(
                launch,
                permit,
                json!({"invocation":permit,"token":signed::cluster().sign(&claims)}),
            )
            .await
            .unwrap();
        drop(authority);
        let replacement = FileAuthority::open(&root, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        assert!(
            replacement
                .begin(launch, permit, Uuid::new_v4())
                .await
                .is_err(),
            "a replacement cannot revive an old private body grant"
        );
        replacement.seal().await.unwrap();
        let closure = replacement.closure().await.unwrap();
        assert_eq!(
            closure.completed_admissions[&permit]["cancelled_after_owner_exit"],
            true
        );
        assert!(closure.completed_admissions[&permit]["replacement_instance"].is_string());
        let unknown = boss_testing::scratch_dir("generation-process-loss-create");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&unknown, std::fs::Permissions::from_mode(0o700)).unwrap();
        let authority = FileAuthority::initialize(&unknown, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        authority
            .store
            .change(|s| {
                s.unlinked(launch, json!({"unacknowledged":"create"}));
                Ok(())
            })
            .unwrap();
        drop(authority);
        let replacement = FileAuthority::open(&unknown, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        assert!(replacement.seal().await.is_err());
    }

    #[tokio::test]
    async fn cancelled_waiters_do_not_release_a_live_blocking_serving_owner() {
        use crate::credentials::broker_stage::tests as signed;
        let root = boss_testing::scratch_dir("generation-owner-cancel");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let authority = Arc::new(
            FileAuthority::initialize(&root, owner, installation, generation)
                .unwrap()
                .serving(signed::terms(), Arc::new(signed::keys()))
                .unwrap(),
        );
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let running = authority.clone();
        let waiter = tokio::spawn(async move {
            running
                .operation(move |_| {
                    let _ = started_tx.send(());
                    release_rx
                        .recv_timeout(std::time::Duration::from_secs(20))
                        .map_err(|_| Refused)?;
                    Ok(())
                })
                .await
        });
        started_rx.await.unwrap();
        waiter.abort();
        let _ = waiter.await;
        drop(authority);
        // open() itself waits for the durable operation lock, so test the
        // lifetime serving lock through an independently opened descriptor.
        let directory =
            FileAuthority::directory(&root, owner, installation, generation, false).unwrap();
        let refused = directory
            .serving(signed::terms(), Arc::new(signed::keys()))
            .is_err();
        release_tx.send(()).unwrap();
        assert!(
            refused,
            "dropping the async waiter must not release its active private operation"
        );
    }

    #[tokio::test]
    async fn a_generation_has_one_live_serving_owner_even_across_reopened_descriptors() {
        use crate::credentials::broker_stage::tests as signed;
        let root = boss_testing::scratch_dir("generation-single-server");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let installation = Uuid::new_v4();
        let generation = Uuid::new_v4();
        let active = FileAuthority::initialize(&root, owner, installation, generation)
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        assert!(
            FileAuthority::open(&root, owner, installation, generation)
                .unwrap()
                .serving(signed::terms(), Arc::new(signed::keys()))
                .is_err()
        );
        drop(active);
        assert!(
            FileAuthority::open(&root, owner, installation, generation)
                .unwrap()
                .serving(signed::terms(), Arc::new(signed::keys()))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn serving_port_uses_its_own_executable_policy_and_authentication_clock() {
        use crate::credentials::generation::GenerationAuthority;
        let root = boss_testing::scratch_dir("generation-serving-binding");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let store =
            FileAuthority::initialize(&root, owner, uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
                .unwrap();
        let authority = store
            .serving(
                crate::credentials::broker_stage::Terms {
                    issuer: "https://issuer.invalid".into(),
                    audience: "private".into(),
                    namespace: "boss-dev".into(),
                    service_account: "collector".into(),
                },
                Arc::new(crate::credentials::broker_stage::tests::keys()),
            )
            .unwrap();
        let before = super::super::ClockFact::authentication_wall().unwrap();
        authority.seal().await.unwrap();
        let closure = authority.closure().await.unwrap();
        let after = super::super::ClockFact::authentication_wall().unwrap();
        assert!(
            closure.seal.unix_seconds >= before.unix_seconds
                && closure.seal.unix_seconds <= after.unix_seconds
        );
        assert!(
            closure.seal.monotonic_nanos >= before.monotonic_nanos
                && closure.seal.monotonic_nanos <= after.monotonic_nanos
        );
        assert_eq!(
            closure.policy.artifact_sha256,
            hash(&std::fs::read("/proc/self/exe").unwrap())
        );
        assert_eq!(
            closure.accepted_authority_expires_at,
            closure.seal.unix_seconds + 630
        );
        assert!(
            authority
                .register_compute_group(uuid::Uuid::new_v4(), json!({}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_serving_port_never_accepts_caller_asserted_authentication() {
        use crate::credentials::generation::GenerationAuthority;
        let root = boss_testing::scratch_dir("generation-authentication-before-authority");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let authority =
            FileAuthority::initialize(&root, owner, uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
                .unwrap()
                .serving(
                    crate::credentials::broker_stage::tests::terms(),
                    Arc::new(crate::credentials::broker_stage::tests::keys()),
                )
                .unwrap();
        let launch = uuid::Uuid::new_v4();
        authority
            .store
            .change(|s| {
                s.unlinked(launch, json!({"intent":"original"}));
                Ok(())
            })
            .unwrap();
        authority
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .await
            .unwrap();
        assert!(
            authority
                .admit(
                    launch,
                    uuid::Uuid::new_v4(),
                    json!({"token":"not-signed","authenticated":true})
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn real_signed_claims_obey_the_shared_lifetime_and_original_pod_guards() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        let root = boss_testing::scratch_dir("generation-signed-claims");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let authority = FileAuthority::initialize(&root, owner, Uuid::new_v4(), Uuid::new_v4())
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        let launch = Uuid::new_v4();
        let pod_uid = Uuid::new_v4().to_string();
        let group = Uuid::new_v4();
        authority
            .register_compute_group(group, json!({"intent":"original group","nonce":launch}))
            .await
            .unwrap();
        authority.start_compute_group(group).await.unwrap();
        authority
            .register_group_collector(group, launch, json!({"intent":"original"}))
            .await
            .unwrap();
        let retained = FileAuthority::open(
            &root,
            owner,
            authority.installation(),
            authority.generation(),
        )
        .unwrap();
        assert!(retained.retained_completed_group(group).is_err());
        assert!(authority.completed_compute_group(group).await.is_err());
        authority.reserve_create(launch).await.unwrap();
        authority
            .created(
                launch,
                json!({"job":"original"}),
                json!({"metadata":{"uid":pod_uid}}),
            )
            .await
            .unwrap();
        let now = super::super::ClockFact::authentication_wall()
            .unwrap()
            .unix_seconds;
        let mut valid = signed::claims_at(now);
        valid["kubernetes.io"]["pod"] = json!({"uid":pod_uid});
        let permit = Uuid::new_v4();
        authority
            .admit(
                launch,
                permit,
                json!({"invocation":permit,"token":signed::cluster().sign(&valid)}),
            )
            .await
            .unwrap();
        assert!(authority.seal().await.is_err());
        authority.begin(launch, permit, permit).await.unwrap();
        assert!(authority.completed_compute_group(group).await.is_err());
        assert!(
            retained.retained_completed_group(group).is_err(),
            "an active native reader is not historical completion"
        );
        authority
            .finish(permit, json!({"invocation":permit,"body_finished":true}))
            .await
            .unwrap();
        let proof = authority.completed_compute_group(group).await.unwrap();
        assert_eq!(proof.group(), group);
        assert_eq!(proof.collector(), launch);
        assert_eq!(proof.permit(), permit);
        assert_eq!(proof.completion()["body_finished"], json!(true));
        assert!(
            retained.read().unwrap().closure().is_err(),
            "this positive control has no whole-generation Closure"
        );
        let before = serde_json::to_vec(&retained.read().unwrap()).unwrap();
        let (historical, original_policy) = retained.retained_completed_group(group).unwrap();
        assert_eq!(historical.group(), group);
        assert_eq!(historical.intent(), proof.intent());
        assert!(original_policy == authority.policy());
        assert_eq!(
            serde_json::to_vec(&retained.read().unwrap()).unwrap(),
            before,
            "historical proof creates no authority or mutation"
        );

        authority.seal().await.unwrap();
        assert!(
            authority
                .admit(
                    launch,
                    Uuid::new_v4(),
                    json!({"invocation":permit,"token":signed::cluster().sign(&valid)})
                )
                .await
                .is_err()
        );

        drop(authority);
        assert_eq!(
            retained.retained_completed_group(group).unwrap().0.permit(),
            permit,
            "proof survives the actual active serving owner's exit"
        );
        retained
            .change(|state| {
                state.launches.get_mut(&launch).ok_or(Refused)?.originals = None;
                Ok(())
            })
            .unwrap();
        assert!(
            retained.retained_completed_group(group).is_err(),
            "lost native originals cannot be replaced by an ended callback"
        );

        // A separate open generation ensures these are authentication refusals,
        // rather than the preceding seal hiding a broken JWT/pod guard.
        let second = boss_testing::scratch_dir("generation-signed-adverse");
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o700)).unwrap();
        let authority = FileAuthority::initialize(&second, owner, Uuid::new_v4(), Uuid::new_v4())
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        authority
            .store
            .change(|s| {
                s.unlinked(launch, json!({"intent":"original"}));
                Ok(())
            })
            .unwrap();
        authority
            .created(
                launch,
                json!({"job":"original"}),
                json!({"metadata":{"uid":pod_uid}}),
            )
            .await
            .unwrap();
        let mut long = valid.clone();
        long["exp"] = json!(now + 541);
        let mut foreign = valid.clone();
        foreign["kubernetes.io"]["pod"]["uid"] = json!(Uuid::new_v4());
        let mut future = valid.clone();
        future["iat"] = json!(now + 90);
        future["nbf"] = json!(now + 90);
        future["exp"] = json!(now + 690);
        for claims in [long, foreign, future] {
            assert!(
                authority
                    .admit(
                        launch,
                        Uuid::new_v4(),
                        json!({"invocation":permit,"token":signed::cluster().sign(&claims)})
                    )
                    .await
                    .is_err()
            );
        }
        let permit = Uuid::new_v4();
        authority
            .admit(
                launch,
                permit,
                json!({"invocation":permit,"token":signed::cluster().sign(&valid)}),
            )
            .await
            .unwrap();
        authority
            .finish(permit, json!({"invocation":permit,"body_finished":true}))
            .await
            .unwrap();
        authority.seal().await.unwrap();
    }

    /// One serving authority with a started compute group and its collector
    /// launch created, plus a signed token that names the launch's own Pod.
    async fn collector_launch(name: &str) -> (FileAuthority, ServingAuthority, Uuid, Uuid, String) {
        use crate::credentials::broker_stage::tests as signed;
        use crate::credentials::generation::{GenerationAuthority, tests as facts};
        let root = boss_testing::scratch_dir(name);
        // mode-bits-ok: synthetic broker-only authority store
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let owner = root.metadata().unwrap().uid();
        let authority = FileAuthority::initialize(&root, owner, Uuid::new_v4(), Uuid::new_v4())
            .unwrap()
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        let (group, launch) = (Uuid::new_v4(), Uuid::new_v4());
        let pod_uid = Uuid::new_v4().to_string();
        authority
            .register_compute_group(group, json!({"intent":"original group","nonce":launch}))
            .await
            .unwrap();
        authority.start_compute_group(group).await.unwrap();
        authority
            .register_group_collector(group, launch, facts::declared())
            .await
            .unwrap();
        authority.reserve_create(launch).await.unwrap();
        authority
            .created(
                launch,
                facts::native_job("original-job"),
                facts::native_pod(&pod_uid),
            )
            .await
            .unwrap();
        let now = super::super::ClockFact::authentication_wall()
            .unwrap()
            .unix_seconds;
        let mut claims = signed::claims_at(now);
        claims["kubernetes.io"]["pod"] = json!({"uid":pod_uid});
        let token = signed::cluster().sign(&claims);
        let retained = FileAuthority::open(
            &root,
            owner,
            authority.installation(),
            authority.generation(),
        )
        .unwrap();
        (retained, authority, group, launch, token)
    }

    /// Review d7de930e F1 (68e53553): two readers admitted to one launch left
    /// the second with its finish recorded and answered Refused for ever, which
    /// a caller can only read as authority that never ended.
    #[tokio::test]
    async fn a_second_reader_in_one_collector_launch_is_refused_while_the_first_is_outstanding() {
        use crate::credentials::generation::GenerationAuthority;
        let (retained, authority, group, launch, token) =
            collector_launch("generation-second-reader").await;
        let admit = |permit: Uuid| {
            authority.admit(launch, permit, json!({"invocation":permit,"token":token}))
        };
        let state = || serde_json::to_vec(&retained.read().unwrap()).unwrap();
        let (unused, reader, late) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

        admit(unused).await.unwrap();
        let before = state();
        assert_eq!(admit(reader).await, Err(Refused), "one slot is granted");
        assert_eq!(authority.begin(launch, reader, reader).await, Err(Refused));
        let ended = json!({"invocation":reader,"body_finished":true});
        assert_eq!(
            authority.finish(reader, ended.clone()).await,
            Err(Refused),
            "a reader that was never admitted has no finish to record"
        );
        assert_eq!(state(), before, "a refused reader changes nothing");

        // The slot ended without a body read, so the launch may still collect.
        authority
            .finish(unused, json!({"invocation":unused,"unused":true}))
            .await
            .unwrap();
        admit(reader).await.unwrap();
        authority.begin(launch, reader, reader).await.unwrap();
        let before = state();
        assert_eq!(admit(late).await, Err(Refused), "a body is being read");
        assert_eq!(state(), before);
        authority.finish(reader, ended.clone()).await.unwrap();
        authority.finish(reader, ended).await.unwrap();
        let proof = authority.completed_compute_group(group).await.unwrap();
        assert_eq!(proof.permit(), reader);
        assert_eq!(admit(late).await, Err(Refused), "the collection ended");
        authority.seal().await.unwrap();
    }

    /// A store saved before admission refused the second reader can still hold
    /// two. Each is answered by its own record; the group keeps the first end.
    #[tokio::test]
    async fn a_retained_second_reader_is_answered_by_its_own_recorded_finish() {
        use crate::credentials::generation::GenerationAuthority;
        let (retained, authority, group, launch, token) =
            collector_launch("generation-retained-second-reader").await;
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        authority
            .admit(launch, first, json!({"invocation":first,"token":token}))
            .await
            .unwrap();
        retained
            .change(|state| {
                let mut other = state.admissions.get(&first).ok_or(Refused)?.clone();
                other.authorization_invocation = second;
                state.admissions.insert(second, other);
                Ok(())
            })
            .unwrap();
        for permit in [first, second] {
            authority.begin(launch, permit, permit).await.unwrap();
        }
        let ended = |permit: Uuid| json!({"invocation":permit,"body_finished":true});
        authority.finish(first, ended(first)).await.unwrap();
        assert!(
            authority.completed_compute_group(group).await.is_err(),
            "the second reader still holds the launch"
        );
        assert_eq!(authority.seal().await, Err(Refused));
        for _ in 0..2 {
            assert_eq!(authority.finish(second, ended(second)).await, Ok(()));
            assert_eq!(
                retained.read().unwrap().admissions[&second].completion,
                Some(ended(second))
            );
        }
        assert_eq!(
            authority
                .finish(second, json!({"invocation":second,"body_finished":false}))
                .await,
            Err(Refused),
            "a different finish never replaces the recorded one"
        );
        let proof = authority.completed_compute_group(group).await.unwrap();
        assert_eq!(proof.permit(), first);
        assert_eq!(proof.completion(), &ended(first));
        authority.seal().await.unwrap();
        let closure = authority.closure().await.unwrap();
        closure.validate_bound(&authority.policy()).unwrap();
        assert_eq!(closure.completed_admissions.len(), 2);
    }

    /// A broker that stopped while the login was being read leaves a reader
    /// that never finished. Its replacement cancels that reader and the group
    /// stays open; only the collector proven gone ends it, and what ended it
    /// is no collection: no publication can be judged by it (68e53553, S4).
    #[tokio::test]
    async fn a_read_cut_off_by_a_restart_ends_its_group_only_when_its_collector_is_gone() {
        use crate::credentials::broker_stage::tests as signed;
        use crate::credentials::generation::{GenerationAuthority, tests as facts};
        let (retained, authority, group, launch, token) =
            collector_launch("generation-cut-off-read").await;
        let reader = Uuid::new_v4();
        authority
            .admit(launch, reader, json!({"invocation":reader,"token":token}))
            .await
            .unwrap();
        authority.begin(launch, reader, reader).await.unwrap();
        let delete = facts::delete_of("original-job");
        let invocation = Uuid::new_v4();
        assert!(
            authority
                .start_delete(launch, invocation, delete.clone())
                .await
                .is_err(),
            "a collector being read is not stopped"
        );
        drop(authority);
        let authority = retained
            .serving(signed::terms(), Arc::new(signed::keys()))
            .unwrap();
        assert_eq!(authority.seal().await, Err(Refused), "the group is open");
        authority
            .start_delete(launch, invocation, delete)
            .await
            .unwrap();
        assert_eq!(authority.seal().await, Err(Refused), "not proven gone yet");
        let kept = authority.collector(launch).await.unwrap().unwrap();
        let pod = kept.pod.unwrap();
        let pod = pod["metadata"]["uid"].as_str().unwrap();
        let proof = facts::gone(invocation, "original-job", pod);
        authority
            .finish_delete(launch, invocation, proof)
            .await
            .unwrap();
        assert!(authority.completed_compute_group(group).await.is_err());
        authority.seal().await.unwrap();
        let closure = authority.closure().await.unwrap();
        closure.validate_bound(&authority.policy()).unwrap();
        assert_eq!(
            closure.completed_admissions[&reader]["completion"]["cancelled_after_owner_exit"], true,
            "the cut-off read is still told as one"
        );
        // Its own finish asked again is its answer, and changes nothing.
        let end = closure.completed_admissions[&reader]["completion"].clone();
        authority.finish(reader, end).await.unwrap();
        assert!(authority.completed_compute_group(group).await.is_err());
    }

    /// Every file of one broker directory, by name, read as the store reads.
    fn kept_files(root: &File) -> Vec<(String, String)> {
        let owner = root.metadata().unwrap().uid();
        let mut files = Vec::new();
        let mut directory = rustix::fs::Dir::read_from(root).unwrap();
        while let Some(entry) = directory.read() {
            let name = entry.unwrap().file_name().to_str().unwrap().to_owned();
            if !matches!(name.as_str(), "." | "..") {
                let bytes = read(root, &name, owner).unwrap();
                files.push((name, String::from_utf8(bytes).unwrap()));
            }
        }
        files
    }

    /// David, 2026-12-16 (68e53553): a raw service-account token is never kept,
    /// only its fingerprint. Every change retains one more whole snapshot, so
    /// the claim is judged on every file the directory holds after a full
    /// collection and a successor's recovery, not on the current state alone.
    #[tokio::test]
    async fn a_raw_service_account_token_never_reaches_the_broker_directory() {
        use crate::credentials::generation::GenerationAuthority;
        let (retained, authority, _, launch, token) =
            collector_launch("generation-token-fingerprint").await;
        let reader = Uuid::new_v4();
        authority
            .admit(
                launch,
                reader,
                json!({"invocation":reader,"token":token,"plan":{"workspace":"original"}}),
            )
            .await
            .unwrap();
        let kept = retained.read().unwrap().admissions[&reader]
            .authentication_original
            .clone();
        assert_eq!(
            kept["original"],
            json!({"invocation":reader,"token_sha256":hash(token.as_bytes()),
                "plan":{"workspace":"original"}}),
            "the token becomes its fingerprint and nothing else is lost"
        );
        authority.begin(launch, reader, reader).await.unwrap();
        authority
            .finish(reader, json!({"invocation":reader,"body_finished":true}))
            .await
            .unwrap();
        drop(authority);
        let root = retained.root.try_clone().unwrap();
        retained.recover_closed().unwrap();
        let files = kept_files(&root);

        let signature = token.rsplit('.').next().unwrap();
        assert!(signature.len() > 40, "a real signature is searched for");
        assert!(
            files.iter().all(|(_, text)| !text.contains(signature)),
            "a file keeps the raw token: {:?}",
            files
                .iter()
                .filter(|(_, text)| text.contains(signature))
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
        let fingerprint = hash(token.as_bytes());
        let snapshots = files
            .iter()
            .filter(|(name, text)| name.starts_with("snapshot-") && text.contains(&fingerprint))
            .count();
        assert_eq!(snapshots, 4, "admitted, begun, finished and closed");
    }

    /// The caller hands the authority its whole original. A token restated
    /// where no one looks for it is refused before anything is written, and so
    /// is a fingerprint the caller computed for itself.
    #[tokio::test]
    async fn an_original_that_restates_its_token_elsewhere_is_refused_unwritten() {
        use crate::credentials::{broker_stage::tests as signed, generation::GenerationAuthority};
        use base64::Engine;
        let (retained, authority, _, launch, token) =
            collector_launch("generation-token-restated").await;
        let signature = token.rsplit('.').next().unwrap().to_owned();
        let before = kept_files(&retained.root);
        for (case, extra) in [
            (
                "a header",
                json!({"authorization":format!("Bearer {token}")}),
            ),
            ("a nested list", json!([{"deep":[token]}])),
            ("the signature alone", json!({"part":signature})),
            ("a field name", json!({(token.clone()):true})),
            ("a token that is no text", json!({"token":[token]})),
            ("a claimed fingerprint", json!({"token_sha256":"0"})),
        ] {
            let permit = Uuid::new_v4();
            assert_eq!(
                authority
                    .admit(
                        launch,
                        permit,
                        json!({"invocation":permit,"token":token,"before":extra})
                    )
                    .await,
                Err(Refused),
                "{case}"
            );
            assert!(
                kept_files(&retained.root) == before,
                "{case} wrote something"
            );
        }
        // Verification trims, so padding is accepted there. Kept as given it
        // hid the signature from the search and gave a fingerprint no other
        // reader of the token would compute (review 381bee12 F1). The signature
        // alone is restated, so only the padding rule can refuse these.
        for (case, padded) in [
            ("a trailing newline", format!("{token}\n")),
            ("a trailing space", format!("{token} ")),
            ("a leading newline", format!("\n{token}")),
            ("a leading tab", format!("\t{token}")),
            ("padding on both sides", format!(" {token}\r\n")),
        ] {
            for (shape, extra) in [
                ("alone", json!({"pod":"original"})),
                ("beside its signature", json!({"part":signature})),
                (
                    "beside its header",
                    json!({"authorization":format!("Bearer {token}")}),
                ),
            ] {
                let permit = Uuid::new_v4();
                assert_eq!(
                    authority
                        .admit(
                            launch,
                            permit,
                            json!({"invocation":permit,"token":padded,"before":extra})
                        )
                        .await,
                    Err(Refused),
                    "{case}, {shape}"
                );
                assert!(
                    kept_files(&retained.root) == before,
                    "{case}, {shape}, wrote something"
                );
            }
        }
        // Another service-account token under any other name is a raw token too
        // (review 381bee12 F2).
        let now = super::super::ClockFact::authentication_wall()
            .unwrap()
            .unix_seconds;
        let other = signed::stranger().sign(&signed::claims_at(now));
        for (case, extra) in [
            (
                "another token in a header",
                json!({"authorization":format!("Bearer {other}")}),
            ),
            ("another token in a nested list", json!([{"deep":[other]}])),
            ("another token as a field name", json!({(other.clone()):1})),
            (
                "another token glued to a word",
                json!(format!("jwt_{other}")),
            ),
            (
                "another token in text",
                json!(format!("{{\"t\":\"{other}\"}}")),
            ),
        ] {
            let permit = Uuid::new_v4();
            assert_eq!(
                authority
                    .admit(
                        launch,
                        permit,
                        json!({"invocation":permit,"token":token,"before":extra})
                    )
                    .await,
                Err(Refused),
                "{case}"
            );
            assert!(
                kept_files(&retained.root) == before,
                "{case} wrote something"
            );
        }
        // What an observation of the cluster holds: dotted names, and a JSON
        // body in base64, which opens as a token does and has no dots.
        let permit = Uuid::new_v4();
        authority
            .admit(
                launch,
                permit,
                json!({"invocation":permit,"token":token,"before":{"pod":"original",
                    "host":"registry.boss.svc.cluster.local:5000","note":"it opens eyJ...",
                    "body_base64":base64::engine::general_purpose::STANDARD
                        .encode(br#"{"metadata":{"uid":"original"}}"#)}}),
            )
            .await
            .expect("the same original without the restated token is admitted");
    }
}
