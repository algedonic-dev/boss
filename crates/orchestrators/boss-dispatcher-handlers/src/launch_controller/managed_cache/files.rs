//! Descriptor-confined persistence under the existing private cache kernel.
//! No native broker location, collector mount or release authority is selected.
use super::{CacheError, Lease, Renewed, State, Store};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat, openat2, renameat};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const CACHE_LIMIT: usize = 256 * 1024;
const STATE_LIMIT: usize = 32 * 1024;

pub(crate) mod publication;
pub(crate) mod selection;

/// Supported account/format verification stays inside the private broker;
/// private provider output must never become a diagnostic. No native verifier
/// or enrollment selector is installed by this source checkpoint.
pub(crate) trait PrivateVerifier: Send {
    /// Return the qualified private generation. A rotating verification effect
    /// cannot publish the input's now-spent refresh token in its place.
    fn verify(&mut self, bytes: &[u8], principal: &str) -> Result<Vec<u8>, CacheError>;
}

/// The filesystem never verifies an account by itself or calls a provider on
/// its synchronous callback. Async renewal must first supply an exact witness.
pub(crate) struct AwaitingVerification;
impl PrivateVerifier for AwaitingVerification {
    fn verify(&mut self, _bytes: &[u8], _principal: &str) -> Result<Vec<u8>, CacheError> {
        Err(CacheError::Unavailable)
    }
}

/// An owned descriptor/OS-lock adapter for the async private renewal engine.
/// Native ScopePort/mount installation remains owed. No path or bytes arrive
/// from IPC, and every filesystem operation runs on the bounded blocking pool.
pub(crate) struct FileRenewal {
    store: std::sync::Arc<std::sync::Mutex<FileStore<AwaitingVerification>>>,
    lease: Lease,
}
impl FileRenewal {
    pub(super) fn new(store: FileStore<AwaitingVerification>, lease: Lease) -> Self {
        Self {
            store: std::sync::Arc::new(std::sync::Mutex::new(store)),
            lease,
        }
    }
    async fn filesystem<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut FileStore<AwaitingVerification>, &Lease) -> Result<T, CacheError>
        + Send
        + 'static,
    ) -> Result<T, CacheError> {
        let store = self.store.clone();
        let lease = self.lease.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| CacheError::Unavailable)?;
            op(&mut store, &lease)
        })
        .await
        .map_err(|_| CacheError::Unavailable)?
    }
    pub(super) async fn seal(
        self,
        proof: super::verification::Verified,
    ) -> Result<FileStore<super::verification::Verified>, CacheError> {
        tokio::task::spawn_blocking(move || {
            let store = std::sync::Arc::try_unwrap(self.store)
                .map_err(|_| CacheError::Unavailable)?
                .into_inner()
                .map_err(|_| CacheError::Unavailable)?;
            if store.state() != Ok(State::Leased(self.lease.clone()))
                || !proof.matches(&self.lease)
                || crate::launch_controller::hash(&read_private(
                    &store.root,
                    &renewal_file(self.lease.nonce, "original"),
                    store.owner,
                    CACHE_LIMIT,
                )?) != proof.original_hash()
                || read_private(
                    &store.root,
                    &renewal_file(self.lease.nonce, "replacement"),
                    store.owner,
                    CACHE_LIMIT,
                )? != proof.replacement()
            {
                return Err(CacheError::InvalidBinding);
            }
            Ok(store.with_verifier(proof))
        })
        .await
        .map_err(|_| CacheError::Unavailable)?
    }
}
#[async_trait::async_trait]
impl super::verification::PrivateRenewal for FileRenewal {
    async fn attest(&mut self, expected: &super::verification::Expected) -> Result<(), CacheError> {
        let run = expected.run.clone();
        let nonce = expected.nonce;
        let subject = expected.subject.clone();
        self.filesystem(move |store, lease| {
            if store.state()? != State::Leased(lease.clone())
                || lease.run != run
                || lease.nonce != nonce
                || lease.installed.principal != subject
                || lease.installed.issuer != super::verification::ISSUER
                || lease.binding.is_none()
                || store.retained.as_ref().is_none_or(|r| r.lease != *lease)
            {
                return Err(CacheError::InvalidBinding);
            }
            let name = renewal_file(lease.nonce, "refresh-intent");
            match rustix::fs::statat(&store.root, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
                Err(rustix::io::Errno::NOENT) => Ok(()),
                _ => Err(CacheError::Unavailable),
            }
        })
        .await
    }
    async fn quarantine(&mut self) -> Result<(), CacheError> {
        self.filesystem(|store, lease| {
            if store.state()? == State::Quarantined(lease.clone()) {
                return Ok(());
            }
            let _: Result<(), CacheError> = super::quarantine(lease, store);
            if store.state()? == State::Quarantined(lease.clone()) {
                Ok(())
            } else {
                Err(CacheError::Unavailable)
            }
        })
        .await
    }
}
#[async_trait::async_trait]
impl super::verification::PrivateOriginals for FileRenewal {
    async fn input(&mut self) -> Result<Vec<u8>, CacheError> {
        self.filesystem(|store, lease| {
            if store.state()? != State::Leased(lease.clone()) {
                return Err(CacheError::Conflict);
            }
            let retained = store
                .retained
                .as_ref()
                .filter(|r| r.lease == *lease)
                .ok_or(CacheError::Unavailable)?;
            read_private(&retained.root, "auth.json", retained.owner, CACHE_LIMIT)
        })
        .await
    }
    async fn retain(&mut self, phase: &'static str, bytes: &[u8]) -> Result<(), CacheError> {
        if !super::verification::RENEWAL.contains(&phase) || bytes.len() > CACHE_LIMIT {
            return Err(CacheError::InvalidBinding);
        }
        let bytes = bytes.to_vec();
        self.filesystem(move |store, lease| {
            if store.state()? != State::Leased(lease.clone()) {
                return Err(CacheError::Conflict);
            }
            store.retain_private(&renewal_file(lease.nonce, phase), &bytes)
        })
        .await
    }
}

/// Where a renewal keeps the original of one of its phases.
fn renewal_file(nonce: uuid::Uuid, phase: &str) -> String {
    format!("renew-{nonce}-{phase}.private")
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectionWitness {
    lease: Lease,
    generation: String,
    sha256: String,
    bytes: u64,
}

pub(super) fn private_directory(path: &Path, owner: u32) -> Result<File, CacheError> {
    let fd = openat2(
        rustix::fs::CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| CacheError::Unavailable)?;
    let file = File::from(fd);
    let metadata = file.metadata().map_err(|_| CacheError::Unavailable)?;
    if !metadata.is_dir() || metadata.uid() != owner || metadata.mode() & 0o777 != 0o700 {
        return Err(CacheError::Unavailable);
    }
    Ok(file)
}
fn open_file(root: &File, name: &str, flags: OFlags) -> Result<File, CacheError> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(CacheError::InvalidBinding);
    }
    let fd = openat(
        root,
        name,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        // mode-bits-ok: private broker state/originals, never worker access
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|_| CacheError::Unavailable)?;
    Ok(File::from(fd))
}
fn read_private(root: &File, name: &str, owner: u32, limit: usize) -> Result<Vec<u8>, CacheError> {
    let mut file = open_file(root, name, OFlags::RDONLY)?;
    let metadata = file.metadata().map_err(|_| CacheError::Unavailable)?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
        || metadata.len() > limit as u64
    {
        return Err(CacheError::Unavailable);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CacheError::Unavailable)?;
    let after = file.metadata().map_err(|_| CacheError::Unavailable)?;
    if bytes.len() > limit
        || bytes.len() as u64 != metadata.len()
        || after.len() != metadata.len()
        || after.mtime() != metadata.mtime()
        || after.mtime_nsec() != metadata.mtime_nsec()
        || after.ctime() != metadata.ctime()
        || after.ctime_nsec() != metadata.ctime_nsec()
    {
        return Err(CacheError::Unavailable);
    }
    Ok(bytes)
}
fn retain_once(root: &File, name: &str, bytes: &[u8], owner: u32) -> Result<(), CacheError> {
    match open_file(root, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL) {
        Ok(mut file) => {
            file.write_all(bytes).map_err(|_| CacheError::Unavailable)?;
            file.sync_all().map_err(|_| CacheError::Unavailable)?;
            root.sync_all().map_err(|_| CacheError::Unavailable)
        }
        Err(_) if read_private(root, name, owner, CACHE_LIMIT)? == bytes => Ok(()),
        Err(_) => Err(CacheError::Conflict),
    }
}

/// A lock file is created only with its store: in a private directory that
/// holds nothing yet. One missing from a store with contents is lost custody,
/// and a new file there would be a second lock beside a live owner's.
fn create_lock(root: &File) -> Result<File, CacheError> {
    for entry in rustix::fs::Dir::read_from(root).map_err(|_| CacheError::Unavailable)? {
        let entry = entry.map_err(|_| CacheError::Unavailable)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Err(CacheError::Unavailable);
        }
    }
    let lock = open_file(
        root,
        "lease.lock",
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
    )?;
    lock.sync_all().map_err(|_| CacheError::Unavailable)?;
    root.sync_all().map_err(|_| CacheError::Unavailable)?;
    Ok(lock)
}

/// The trusted collector opens a fixed retained mount after the controller
/// established exact run/Job/Pod/container and terminal evidence. This pins
/// its directory descriptor; no worker-supplied pathname or metadata proof
/// is accepted. The native private mount/authority transport remains owed.
pub(crate) struct RetainedCache {
    root: File,
    owner: u32,
    lease: Lease,
}
impl RetainedCache {
    pub(crate) fn open(
        path: &Path,
        owner: u32,
        lease: &Lease,
        running: &crate::launch_binding::RunningBinding,
        terminal: &crate::launch_controller::Outcome,
    ) -> Result<Self, CacheError> {
        if lease.binding.as_ref() != Some(&running.identity())
            || !running.matches_run(&lease.run)
            || terminal.ending != "native_exited"
            || !terminal.stop_observed
            || !terminal.evidence_complete
            || !terminal.workspace_retained
            || terminal.job_uid.as_deref() != running.identity()["job_uid"].as_str()
        {
            return Err(CacheError::InvalidBinding);
        }
        Ok(Self {
            root: private_directory(path, owner)?,
            owner,
            lease: lease.clone(),
        })
    }
}

/// Native retained-mount contract, derived from original controller originals.
/// No UID or authority is learned from the worker or an IPC request. A native
/// installer must still attest that its private local mount is THIS volume.
pub(crate) struct RetainedMount {
    pub workspace_uid: String,
    pub collector: crate::launch_binding::JobBinding,
}
impl RetainedMount {
    pub(crate) fn from_observations(
        spec: &crate::launch_job::Spec<'_>,
        original: &serde_json::Value,
        observed: &serde_json::Value,
        collector: &serde_json::Value,
    ) -> Result<Self, CacheError> {
        let intent = crate::launch_job::workspace_manifest(spec);
        super::super::workspace_identity(original, &intent)
            .map_err(|_| CacheError::InvalidBinding)?;
        super::super::workspace_identity(observed, &intent)
            .map_err(|_| CacheError::InvalidBinding)?;
        if original["metadata"]["uid"] != observed["metadata"]["uid"] {
            return Err(CacheError::InvalidBinding);
        }
        let collector = crate::launch_binding::JobBinding::from_recovery_created(collector, spec)
            .map_err(|_| CacheError::InvalidBinding)?;
        Ok(Self {
            workspace_uid: original["metadata"]["uid"]
                .as_str()
                .ok_or(CacheError::InvalidBinding)?
                .into(),
            collector,
        })
    }
}

/// One exclusive OS lock and durable generation CAS; no expiry unlock.
/// Every state read and private write checks that `lease.lock` still names the
/// descriptor this store holds, so an owner whose lock was removed or replaced
/// stops instead of writing beside a second owner.
/// The IPC adapter runs filesystem operations on the blocking pool.
pub(crate) struct FileStore<V: PrivateVerifier> {
    root: File,
    owner: u32,
    _lock: crate::file_lock::FileLock,
    retained: Option<RetainedCache>,
    verifier: V,
    #[cfg(test)]
    fail_after_rename: bool,
}
impl<V: PrivateVerifier + 'static> FileStore<V> {
    fn with_verifier<W: PrivateVerifier>(self, verifier: W) -> FileStore<W> {
        FileStore {
            root: self.root,
            owner: self.owner,
            _lock: self._lock,
            retained: self.retained,
            verifier,
            #[cfg(test)]
            fail_after_rename: self.fail_after_rename,
        }
    }
    pub(crate) fn open(path: &Path, owner: u32, verifier: V) -> Result<Self, CacheError> {
        let root = private_directory(path, owner)?;
        let lock = match open_file(&root, "lease.lock", OFlags::RDWR) {
            Ok(lock) => lock,
            Err(_) => create_lock(&root)?,
        };
        let metadata = lock.metadata().map_err(|_| CacheError::Unavailable)?;
        if !metadata.is_file()
            || metadata.uid() != owner
            || metadata.nlink() != 1
            || metadata.mode() & 0o777 != 0o600
        {
            return Err(CacheError::Unavailable);
        }
        lock.try_lock().map_err(|_| CacheError::Unavailable)?;
        let store = Self {
            root,
            owner,
            _lock: crate::file_lock::FileLock::held(lock),
            retained: None,
            verifier,
            #[cfg(test)]
            fail_after_rename: false,
        };
        store.check_lock()?;
        Ok(store)
    }
    fn check_lock(&self) -> Result<(), CacheError> {
        let held = self._lock.metadata().map_err(|_| CacheError::Unavailable)?;
        let named = open_file(&self.root, "lease.lock", OFlags::RDONLY)?
            .metadata()
            .map_err(|_| CacheError::Unavailable)?;
        if !named.is_file()
            || named.uid() != self.owner
            || named.mode() & 0o777 != 0o600
            || named.nlink() != 1
            || (named.dev(), named.ino()) != (held.dev(), held.ino())
        {
            return Err(CacheError::Unavailable);
        }
        Ok(())
    }
    fn retain_private(&self, name: &str, bytes: &[u8]) -> Result<(), CacheError> {
        self.check_lock()?;
        retain_once(&self.root, name, bytes, self.owner)?;
        self.check_lock()
    }
    /// Put `bytes` at `name` whole, over what is there. A stop leaves the old
    /// file or the new one, and at most a `temporary` that nothing reads.
    fn replace(&self, name: &str, temporary: &str, bytes: &[u8]) -> Result<(), CacheError> {
        self.retain_private(temporary, bytes)?;
        renameat(&self.root, temporary, &self.root, name).map_err(|_| CacheError::Unavailable)?;
        self.root.sync_all().map_err(|_| CacheError::Unavailable)?;
        #[cfg(test)]
        if self.fail_after_rename {
            return Err(CacheError::Unavailable);
        }
        Ok(())
    }
    pub(crate) fn attach_retained(&mut self, retained: RetainedCache) {
        self.retained = Some(retained);
    }
    pub(super) fn state(&self) -> Result<State, CacheError> {
        self.check_lock()?;
        serde_json::from_slice(&read_private(
            &self.root,
            "state.json",
            self.owner,
            STATE_LIMIT,
        )?)
        .map_err(|_| CacheError::Unavailable)
    }
    /// Exact upload operation closure belongs to the held stream, never to
    /// the lifetime of its bearer token. Any prior intent blocks another POST.
    pub(super) fn upload_available(&self, lease: &Lease) -> Result<(), CacheError> {
        if self.state()? != State::Leased(lease.clone()) {
            return Err(CacheError::Conflict);
        }
        match rustix::fs::statat(
            &self.root,
            format!("upload-{}-intent.private", lease.nonce),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Ok(_) => Err(CacheError::Conflict),
            Err(_) => Err(CacheError::Unavailable),
        }
    }
    pub(super) fn begin_upload(
        &self,
        lease: &Lease,
        before: &serde_json::Value,
    ) -> Result<(), CacheError> {
        self.upload_available(lease)?;
        self.retain_upload_record(
            &format!("upload-{}-intent.private", lease.nonce),
            &serde_json::to_vec(before).map_err(|_| CacheError::Unavailable)?,
        )
    }
    pub(super) fn retain_upload_guard(
        &self,
        lease: &Lease,
        phase: &str,
        originals: &serde_json::Value,
    ) -> Result<(), CacheError> {
        if !matches!(phase, "authorize" | "before" | "after")
            || self.state()? != State::Leased(lease.clone())
        {
            return Err(CacheError::Conflict);
        }
        self.retain_upload_record(
            &format!("upload-{}-{phase}-native.private", lease.nonce),
            &serde_json::to_vec(originals).map_err(|_| CacheError::Unavailable)?,
        )
    }
    fn retain_upload_record(&self, name: &str, bytes: &[u8]) -> Result<(), CacheError> {
        // Whole private originals are bounded, never reduced into summaries.
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(CacheError::Unavailable);
        }
        self.retain_private(name, bytes)?;
        if read_private(&self.root, name, self.owner, 16 * 1024 * 1024)? != bytes {
            return Err(CacheError::Unavailable);
        }
        Ok(())
    }
    pub(super) fn retain_upload(
        &self,
        lease: &Lease,
        bytes: &[u8],
        receipt: &serde_json::Value,
    ) -> Result<(), CacheError> {
        if bytes.is_empty()
            || bytes.len() > CACHE_LIMIT
            || self.state()? != State::Leased(lease.clone())
        {
            return Err(CacheError::InvalidBinding);
        }
        let intent = format!("upload-{}-intent.private", lease.nonce);
        read_private(&self.root, &intent, self.owner, 16 * 1024 * 1024)?;
        self.retain_upload_record(&format!("upload-{}-original.private", lease.nonce), bytes)?;
        self.retain_upload_record(
            &format!("upload-{}-receipt.private", lease.nonce),
            &serde_json::to_vec(receipt).map_err(|_| CacheError::Unavailable)?,
        )
    }
    pub(super) fn stage_upload(
        &self,
        lease: &Lease,
        bytes: &[u8],
        transport: &serde_json::Value,
    ) -> Result<(), CacheError> {
        if bytes.len() > CACHE_LIMIT || self.state()? != State::Leased(lease.clone()) {
            return Err(CacheError::InvalidBinding);
        }
        read_private(
            &self.root,
            &format!("upload-{}-intent.private", lease.nonce),
            self.owner,
            16 * 1024 * 1024,
        )?;
        self.retain_upload_record(&format!("upload-{}-original.private", lease.nonce), bytes)?;
        self.retain_upload_record(
            &format!("upload-{}-transport.private", lease.nonce),
            &serde_json::to_vec(transport).map_err(|_| CacheError::Unavailable)?,
        )
    }
    fn original_collection(&self, lease: &Lease) -> Result<Vec<u8>, CacheError> {
        let witness: CollectionWitness = serde_json::from_slice(&read_private(
            &self.root,
            &format!("collected-{}.json", lease.nonce),
            self.owner,
            STATE_LIMIT,
        )?)
        .map_err(|_| CacheError::Unavailable)?;
        if witness.lease != *lease || witness.generation != lease.nonce.to_string() {
            return Err(CacheError::Conflict);
        }
        let bytes = read_private(
            &self.root,
            &format!("collected-{}.auth", lease.nonce),
            self.owner,
            CACHE_LIMIT,
        )?;
        // Read whole, and not what was collected: that is no failed read.
        if bytes.len() as u64 != witness.bytes
            || crate::launch_controller::hash(&bytes) != witness.sha256
        {
            return Err(CacheError::Conflict);
        }
        Ok(bytes)
    }
    /// Reconcile the exact privately retained collection, keeping the original
    /// state unavailable. This is not publication or a Collected->Ready door.
    pub(crate) fn reconcile_collected(&mut self, lease: &Lease) -> Result<String, CacheError> {
        let State::Collected(owner, next) = self.state()? else {
            return Err(CacheError::Conflict);
        };
        if &owner != lease {
            return Err(CacheError::Conflict);
        }
        let bytes = self.original_collection(lease)?;
        self.verifier.verify(&bytes, &next.principal)?;
        if self.state()? != State::Collected(owner, next.clone()) {
            return Err(CacheError::Conflict);
        }
        Ok(next.generation)
    }
}
impl<V: PrivateVerifier + 'static> Store for FileStore<V> {
    fn compare_swap(&mut self, expected: &State, next: &State) -> Result<bool, CacheError> {
        // No caller turns an uncertain stream Ready. An installation and an
        // acknowledged publication do, by their own records
        // (files/selection.rs), never by this swap.
        if matches!(next, State::Ready(_)) {
            return Err(CacheError::InvalidBinding);
        }
        if self.state()? != *expected {
            return Ok(false);
        }
        // An ownership read CAS is not another state-changing write. In
        // particular it must not obscure a later committed collection failure.
        if expected == next {
            return Ok(true);
        }
        if let State::Ready(installed) = expected {
            self.check_selected(installed)?;
        }
        let raw = serde_json::to_vec(next).map_err(|_| CacheError::InvalidBinding)?;
        if raw.len() > STATE_LIMIT {
            return Err(CacheError::InvalidBinding);
        }
        let transaction = uuid::Uuid::new_v4();
        let witness = serde_json::to_vec(&serde_json::json!({"expected":expected,"next":next}))
            .map_err(|_| CacheError::InvalidBinding)?;
        self.retain_private(&format!("transition-{transaction}.json"), &witness)?;
        self.replace("state.json", &format!("state-{transaction}.pending"), &raw)?;
        if self.state()? != *next {
            return Err(CacheError::Unavailable);
        }
        Ok(true)
    }
    fn collect(&mut self, lease: &Lease) -> Result<Renewed, CacheError> {
        if self.state()? != State::Leased(lease.clone()) {
            return Err(CacheError::Conflict);
        }
        let retained = self.retained.as_ref().ok_or(CacheError::Unavailable)?;
        if retained.lease != *lease {
            return Err(CacheError::Conflict);
        }
        let bytes = read_private(&retained.root, "auth.json", retained.owner, CACHE_LIMIT)?;
        let bytes = self.verifier.verify(&bytes, &lease.installed.principal)?;
        if bytes.len() > CACHE_LIMIT {
            return Err(CacheError::InvalidBinding);
        }
        self.retain_private(&format!("collected-{}.auth", lease.nonce), &bytes)?;
        let witness = CollectionWitness {
            lease: lease.clone(),
            generation: lease.nonce.to_string(),
            sha256: crate::launch_controller::hash(&bytes),
            bytes: bytes.len() as u64,
        };
        self.retain_private(
            &format!("collected-{}.json", lease.nonce),
            &serde_json::to_vec(&witness).map_err(|_| CacheError::InvalidBinding)?,
        )?;
        Ok(Renewed {
            issuer: lease.installed.issuer.clone(),
            principal: lease.installed.principal.clone(),
            generation: lease.nonce.to_string(),
            binding: lease.binding.clone().ok_or(CacheError::InvalidBinding)?,
            validated: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    mod acknowledgement;

    #[test]
    fn dropping_the_store_unlocks_with_an_inherited_descriptor_open() {
        let (root, store) = seeded();
        let inherited = store._lock.try_clone().unwrap();
        assert!(FileStore::open(&root, store.owner, FixtureVerifier).is_err());
        drop(store);
        assert!(
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).is_ok(),
            "a descriptor inherited before exec must not retain the store's lock"
        );
        drop(inherited);
    }

    struct FixtureVerifier;
    impl PrivateVerifier for FixtureVerifier {
        fn verify(&mut self, bytes: &[u8], principal: &str) -> Result<Vec<u8>, CacheError> {
            if [
                b"synthetic private cache".as_slice(),
                b"synthetic private changed cache".as_slice(),
            ]
            .contains(&bytes)
                && principal == "authorized-fixture-principal"
            {
                Ok(bytes.to_vec())
            } else {
                Err(CacheError::InvalidBinding)
            }
        }
    }
    #[test]
    fn an_owned_private_directory_has_a_real_confined_store() {
        let root = boss_testing::scratch_dir("managed-cache-fs");
        // mode-bits-ok: private fixture directory traversal, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).is_ok()
        );
    }

    fn seeded() -> (std::path::PathBuf, FileStore<FixtureVerifier>) {
        let (_, binding, _, _) = super::super::tests::fixture();
        let root = boss_testing::scratch_dir("managed-cache-durable");
        // mode-bits-ok: private fixture directory traversal, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store =
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).unwrap();
        store.plant(&binding, b"synthetic private cache");
        (root, store)
    }
    fn collected(store: &mut FileStore<FixtureVerifier>) -> Lease {
        let (prepared, binding, running, _) = super::super::tests::fixture();
        let unbound = store
            .acquire_enrolled(&prepared, &binding, uuid::Uuid::new_v4())
            .unwrap();
        let lease = super::super::bind(&unbound, &running, store).unwrap();
        let cache = boss_testing::scratch_dir("managed-cache-retained");
        // mode-bits-ok: private retained fixture directory, never an executable file
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o700)).unwrap();
        let directory = private_directory(&cache, store.owner).unwrap();
        retain_once(
            &directory,
            "auth.json",
            b"synthetic private cache",
            store.owner,
        )
        .unwrap();
        let terminal = terminal();
        store.attach_retained(
            RetainedCache::open(&cache, store.owner, &lease, &running, &terminal).unwrap(),
        );
        lease
    }
    fn terminal() -> crate::launch_controller::Outcome {
        crate::launch_controller::Outcome {
            ending: "native_exited".into(),
            job_uid: Some("job-uid".into()),
            stop_observed: true,
            evidence_complete: true,
            workspace_retained: true,
            observations: vec![],
        }
    }

    /// Ready metadata beside some login bytes says nothing about who enrolled
    /// them. Such a store is an unknown installation, so it stays unavailable
    /// (68e53553 acceptance 1).
    #[test]
    fn a_login_without_its_enrollment_record_is_never_leased() {
        let (prepared, binding, _, _) = super::super::tests::fixture();
        let root = boss_testing::scratch_dir("managed-cache-unknown-installation");
        // mode-bits-ok: private fixture directory traversal, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store =
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).unwrap();
        let ready = State::Ready(super::super::Installed::from_binding(&binding).unwrap());
        for (name, bytes) in [
            ("state.json", serde_json::to_vec(&ready).unwrap()),
            ("installed.auth", b"synthetic private cache".to_vec()),
        ] {
            retain_once(&store.root, name, &bytes, store.owner).unwrap();
        }
        assert!(
            store
                .acquire_enrolled(&prepared, &binding, uuid::Uuid::new_v4())
                .is_err(),
            "a login nobody is recorded as enrolling was leased"
        );
        assert_eq!(store.state().unwrap(), ready);
    }

    /// Backlog 4a80270d: the store answers for the bindings it was enrolled
    /// under and no others, even where the login itself reads the same.
    #[test]
    fn a_store_names_its_login_only_under_the_bindings_it_was_enrolled_under() {
        let (prepared, binding, _, _) = super::super::tests::fixture();
        let (root, mut store) = seeded();
        let State::Ready(installed) = store.state().unwrap() else {
            panic!("fixture Ready")
        };
        assert_eq!(store.installed_under(&binding), Ok(installed));
        let mut other = binding;
        other.binary_version = "installed since the enrollment".into();
        let before = whole_store(&root);
        assert_eq!(
            store.installed_under(&other),
            Err(CacheError::InvalidBinding)
        );
        assert_eq!(
            store.acquire_enrolled(&prepared, &other, uuid::Uuid::new_v4()),
            Err(CacheError::InvalidBinding)
        );
        assert_eq!(whole_store(&root), before);
    }

    #[test]
    fn a_missing_lease_lock_is_lost_custody_and_is_never_recreated() {
        let (root, store) = seeded();
        std::fs::remove_file(root.join("lease.lock")).unwrap();
        assert!(
            FileStore::open(&root, store.owner, FixtureVerifier).is_err(),
            "a second owner opened beside the live one"
        );
        assert!(!root.join("lease.lock").exists());
        assert_eq!(
            store.state(),
            Err(CacheError::Unavailable),
            "the first owner stops too: its lock no longer has a name"
        );
    }

    #[test]
    fn a_lock_replaced_during_verification_refuses_before_any_state_write() {
        struct ReplacesLock(std::path::PathBuf);
        impl PrivateVerifier for ReplacesLock {
            fn verify(&mut self, bytes: &[u8], _: &str) -> Result<Vec<u8>, CacheError> {
                let replacement = self.0.join("replacement.lock");
                std::fs::write(&replacement, b"").unwrap();
                std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o600))
                    .unwrap();
                std::fs::rename(replacement, self.0.join("lease.lock")).unwrap();
                Ok(bytes.to_vec())
            }
        }
        let (root, store) = seeded();
        let initial = store.state().unwrap();
        let State::Ready(installed) = initial.clone() else {
            panic!("fixture Ready")
        };
        let next = State::Leased(Lease {
            installed,
            run: uuid::Uuid::new_v4().to_string(),
            nonce: uuid::Uuid::new_v4(),
            binding: None,
        });
        let before = std::fs::read(root.join("state.json")).unwrap();
        let mut store = store.with_verifier(ReplacesLock(root.clone()));
        assert_eq!(
            store.compare_swap(&initial, &next),
            Err(CacheError::Unavailable)
        );
        assert_eq!(std::fs::read(root.join("state.json")).unwrap(), before);
        assert!(!names(&root).iter().any(|n| n.starts_with("transition-")));
    }

    fn names(root: &Path) -> std::collections::BTreeSet<String> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
    /// The files a publication wrote. The first login has a generation file
    /// too, and an install wrote that one.
    fn published_names(root: &Path) -> Vec<String> {
        let selected = std::fs::read(root.join("selected.json")).unwrap();
        let selected: serde_json::Value = serde_json::from_slice(&selected).unwrap();
        let first = selected["private_file"].as_str().unwrap();
        names(root)
            .into_iter()
            .filter(|n| n.starts_with("publication-") || n.starts_with("generation-"))
            .filter(|n| n != first)
            .collect()
    }

    #[test]
    fn publication_stages_only_the_exact_collected_generation_and_keeps_lease() {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        assert_eq!(
            store.stage_publication(&lease),
            Err(CacheError::Conflict),
            "a bound lease that was never collected has nothing to publish"
        );
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let held = store.state().unwrap();
        for change in 0..4 {
            let mut foreign = lease.clone();
            match change {
                0 => foreign.nonce = uuid::Uuid::new_v4(),
                1 => foreign.run = uuid::Uuid::new_v4().to_string(),
                2 => foreign.installed.principal = "foreign".into(),
                _ => foreign.binding = None,
            }
            assert_eq!(
                store.stage_publication(&foreign),
                Err(CacheError::InvalidBinding),
                "change={change}"
            );
        }
        assert_eq!(published_names(&root), Vec::<String>::new());

        let request = store.stage_publication(&lease).unwrap();
        assert_eq!(request.generation(), lease.nonce.to_string());
        assert_eq!(store.state().unwrap(), held);
        assert_eq!(store.stage_publication(&lease).unwrap(), request);
        assert_eq!(
            std::fs::read(root.join(format!("generation-{}.auth", lease.nonce))).unwrap(),
            b"synthetic private cache"
        );
        let intent =
            std::fs::read_to_string(root.join(format!("publication-{}.json", lease.nonce)))
                .unwrap();
        assert!(!intent.contains("synthetic private cache"));
        std::fs::remove_file(root.join(format!("collected-{}.json", lease.nonce))).unwrap();
        assert!(store.stage_publication(&lease).is_err());
        assert_eq!(store.state().unwrap(), held);
    }

    #[test]
    fn a_publication_receipt_survives_reply_loss_without_releasing_or_recreating_evidence() {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let held = store.state().unwrap();
        let original = store.publish(&lease).unwrap();
        assert_eq!(original.generation(), lease.nonce.to_string());
        let written = published_names(&root);
        assert_eq!(store.publish(&lease).unwrap(), original);
        assert_eq!(published_names(&root), written);
        assert_eq!(store.state().unwrap(), held);

        // Lost before the receipt was written: the same effect, one receipt.
        let receipt = root.join(format!("publication-{}-receipt.json", lease.nonce));
        let bytes = std::fs::read(&receipt).unwrap();
        std::fs::remove_file(&receipt).unwrap();
        assert_eq!(store.publish(&lease).unwrap(), original);
        assert_eq!(std::fs::read(&receipt).unwrap(), bytes);

        // After a restart, still this publication and still no availability.
        drop(store);
        let mut store =
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).unwrap();
        assert_eq!(store.publish(&lease).unwrap(), original);
        assert_eq!(store.state().unwrap(), held);

        // Evidence missing beneath a receipt is refused and stays missing.
        for name in [
            format!("publication-{}-effect.json", lease.nonce),
            format!("publication-{}.json", lease.nonce),
            format!("generation-{}.auth", lease.nonce),
        ] {
            let path = root.join(&name);
            let conserved = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert!(store.publish(&lease).is_err(), "{name}");
            assert!(!path.exists(), "{name}");
            assert_eq!(store.state().unwrap(), held);
            retain_once(&store.root, &name, &conserved, store.owner).unwrap();
            assert_eq!(store.publish(&lease).unwrap(), original);
        }
    }

    /// The id_token a generation carries is short-lived, so a reply can be
    /// lost for longer than the proof stays good. Before the receipt an
    /// expired proof publishes nothing; after it the retained receipt answers.
    #[test]
    fn an_expired_proof_publishes_nothing_but_still_answers_a_retained_receipt() {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let mut expired = store.with_verifier(AwaitingVerification);
        assert_eq!(expired.publish(&lease), Err(CacheError::Unavailable));
        assert_eq!(published_names(&root), Vec::<String>::new());

        let mut store = expired.with_verifier(FixtureVerifier);
        let original = store.publish(&lease).unwrap();
        let mut expired = store.with_verifier(AwaitingVerification);
        assert_eq!(expired.publish(&lease).unwrap(), original);
    }

    #[test]
    fn a_changed_receipt_or_published_generation_is_refused_and_left_as_found() {
        for name in ["receipt", "generation"] {
            let (root, mut store) = seeded();
            let lease = collected(&mut store);
            super::super::finish(&lease, &terminal(), &mut store).unwrap();
            store.publish(&lease).unwrap();
            let path = root.join(match name {
                "receipt" => format!("publication-{}-receipt.json", lease.nonce),
                _ => format!("generation-{}.auth", lease.nonce),
            });
            std::fs::write(&path, b"changed").unwrap();
            assert_eq!(store.publish(&lease), Err(CacheError::Conflict), "{name}");
            assert_eq!(std::fs::read(&path).unwrap(), b"changed", "{name}");
        }
    }

    #[test]
    fn a_verifier_that_answers_other_bytes_cannot_publish_them() {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let mut store = store.with_verifier(ReplacementVerifier);
        assert_eq!(store.publish(&lease), Err(CacheError::InvalidBinding));
        assert_eq!(published_names(&root), Vec::<String>::new());
    }

    use publication::{Receipt, Standing, Withheld};
    /// A store that collected a login, and the publication's four files in
    /// the order they are written.
    fn collected_store() -> (
        std::path::PathBuf,
        FileStore<FixtureVerifier>,
        Lease,
        [(&'static str, std::path::PathBuf); 4],
    ) {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let nonce = lease.nonce;
        let parts = [
            ("intent", format!("publication-{nonce}.json")),
            ("login", format!("generation-{nonce}.auth")),
            ("effect", format!("publication-{nonce}-effect.json")),
            ("receipt", format!("publication-{nonce}-receipt.json")),
        ]
        .map(|(part, name)| (part, root.join(name)));
        (root, store, lease, parts)
    }
    fn whole_store(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        names(root)
            .into_iter()
            .map(|name| (name.clone(), std::fs::read(root.join(name)).unwrap()))
            .collect()
    }

    /// Stopped between any two writes, the disk says which was the last, a
    /// later broker reads the same, and only the whole of it is a publication.
    /// The verifier's word then finishes it to the bytes it would have had.
    #[test]
    fn a_publication_stopped_between_writes_is_named_and_then_finished() {
        let (root, mut store, lease, parts) = collected_store();
        assert_eq!(store.standing(&lease), Ok(Standing::Nothing));
        let held = store.state().unwrap();
        let receipt = store.publish_collected(&lease, || true).unwrap();
        assert_eq!(store.standing(&lease), Ok(Standing::Whole(receipt.clone())));
        let whole = whole_store(&root);
        assert_eq!(
            store.publish_collected(&lease, || true),
            Ok(receipt.clone())
        );
        assert_eq!(whole_store(&root), whole, "publishing twice wrote");
        drop(store);
        for written in 0..parts.len() {
            for (_, path) in &parts[written..] {
                std::fs::remove_file(path).unwrap();
            }
            let left = whole_store(&root);
            let store = FileStore::open(&root, owner(), AwaitingVerification).unwrap();
            let stands = match written {
                0 => Standing::Nothing,
                _ => Standing::Part(parts[written - 1].0),
            };
            assert_eq!(store.standing(&lease), Ok(stands), "{written} written");
            // A broker that restarted holds no proof, and adds nothing.
            let mut store = store;
            assert_eq!(
                store.publish_collected(&lease, || true),
                Err(Withheld::Unverified),
                "{written} written"
            );
            assert_eq!(whole_store(&root), left, "{written} written");
            assert_eq!(store.state().unwrap(), held);
            let mut store = store.with_verifier(FixtureVerifier);
            assert_eq!(
                store.publish_collected(&lease, || true),
                Ok(receipt.clone())
            );
            assert_eq!(whole_store(&root), whole, "{written} written");
        }
        // Whole, it is answered to that broker too: it reports a past effect.
        let mut store = FileStore::open(&root, owner(), AwaitingVerification).unwrap();
        assert_eq!(store.publish_collected(&lease, || true), Ok(receipt));
        assert_eq!(whole_store(&root), whole);
    }

    /// The caller's time is asked about once, after the verifier's last word
    /// and before the first write. Late, it adds nothing to whatever a stop
    /// left, and a receipt already kept is answered without asking.
    #[test]
    fn a_caller_whose_time_ran_out_while_the_login_was_judged_writes_nothing() {
        let (root, mut store, lease, parts) = collected_store();
        let receipt = store.publish_collected(&lease, || true).unwrap();
        for written in 0..parts.len() {
            for (_, path) in &parts[written..] {
                std::fs::remove_file(path).unwrap();
            }
            let left = whole_store(&root);
            let judged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let word = judged.clone();
            let mut asking = store.with_verifier(Interrupted {
                asked: 0,
                act: move || word.store(true, std::sync::atomic::Ordering::SeqCst),
            });
            let late = asking.publish_collected(&lease, || {
                let last_word = judged.load(std::sync::atomic::Ordering::SeqCst);
                assert!(last_word, "asked before the verifier had answered");
                false
            });
            assert_eq!(late, Err(Withheld::Expired), "{written} written");
            assert_eq!(whole_store(&root), left, "{written} written");
            store = asking.with_verifier(FixtureVerifier);
            let answer = store.publish_collected(&lease, || true);
            assert_eq!(answer, Ok(receipt.clone()), "{written} written");
        }
        let whole = whole_store(&root);
        let kept = store.publish_collected(&lease, || panic!("asked for a kept receipt"));
        assert_eq!(kept, Ok(receipt));
        assert_eq!(whole_store(&root), whole);
    }

    /// Stopped inside a write, or changed since, a part is not the one this
    /// login has. It is named, never read as whole and never written over.
    #[test]
    fn a_part_cut_short_or_lost_is_named_and_left_as_found() {
        let (root, mut store, lease, parts) = collected_store();
        store.publish_collected(&lease, || true).unwrap();
        let whole = whole_store(&root);
        for (index, (part, path)) in parts.iter().enumerate() {
            let bytes = std::fs::read(path).unwrap();
            for cut in [0, bytes.len() / 2, bytes.len() - 1] {
                // The crash: this part begun, and no later one there.
                for (_, later) in &parts[index + 1..] {
                    std::fs::remove_file(later).unwrap();
                }
                std::fs::write(path, &bytes[..cut]).unwrap();
                let left = whole_store(&root);
                assert_eq!(
                    store.standing(&lease),
                    Ok(Standing::Broken(part)),
                    "{part} cut to {cut}"
                );
                assert_eq!(
                    store.publish_collected(&lease, || true),
                    Err(Withheld::Disagrees(part)),
                    "{part} cut to {cut}"
                );
                assert_eq!(whole_store(&root), left, "{part} cut to {cut}");
                std::fs::remove_file(path).unwrap();
                store.publish_collected(&lease, || true).unwrap();
                assert_eq!(whole_store(&root), whole);
            }
            if index + 1 < parts.len() {
                std::fs::remove_file(path).unwrap();
                let left = whole_store(&root);
                assert_eq!(
                    store.publish_collected(&lease, || true),
                    Err(Withheld::Disagrees(part)),
                    "{part} lost beneath its receipt"
                );
                // Without the receipt it is still not a part of a publication
                // to go on with: a later one is there.
                std::fs::remove_file(&parts[3].1).unwrap();
                let stands = match *part {
                    "effect" => Standing::Part("login"),
                    lost => Standing::Broken(lost),
                };
                assert_eq!(store.standing(&lease), Ok(stands), "{part} lost");
                for (name, bytes) in &left {
                    std::fs::write(root.join(name), bytes).unwrap();
                }
                // mode-bits-ok: private publication files, never executable
                let private = std::fs::Permissions::from_mode(0o600);
                std::fs::write(path, &bytes).unwrap();
                for restored in [path, &parts[3].1] {
                    std::fs::set_permissions(restored, private.clone()).unwrap();
                }
                store.publish_collected(&lease, || true).unwrap();
                assert_eq!(whole_store(&root), whole);
            }
        }
        // There and not readable is neither lost nor changed.
        for (part, path) in &parts {
            let open = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(path, open).unwrap();
            assert_eq!(store.standing(&lease), Err(Withheld::Unread), "{part}");
            assert_eq!(
                store.publish_collected(&lease, || true),
                Err(Withheld::Unread),
                "{part}"
            );
            // mode-bits-ok: a private publication file, never executable
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    /// Vouches for the login, and before its second answer does `act` to the
    /// store: something going wrong once the publication has begun.
    struct Interrupted<F: FnMut() + Send> {
        asked: usize,
        act: F,
    }
    impl<F: FnMut() + Send> PrivateVerifier for Interrupted<F> {
        fn verify(&mut self, bytes: &[u8], _: &str) -> Result<Vec<u8>, CacheError> {
            self.asked += 1;
            if self.asked == 2 {
                (self.act)();
            }
            Ok(bytes.to_vec())
        }
    }
    /// A failure after the writes began says how far they got, or that it
    /// cannot be read.
    #[test]
    fn a_publication_that_fails_part_way_says_where_it_stopped() {
        let (_, store, lease, parts) = collected_store();
        let effect = parts[2].1.clone();
        let mut store = store.with_verifier(Interrupted {
            asked: 0,
            act: move || {
                std::fs::write(&effect, b"another effect").unwrap();
                // mode-bits-ok: a private publication file, never executable
                let private = std::fs::Permissions::from_mode(0o600);
                std::fs::set_permissions(&effect, private).unwrap();
            },
        });
        assert_eq!(
            store.publish_collected(&lease, || true),
            Err(Withheld::Stopped(Some(Box::new(Standing::Broken(
                "effect"
            )))))
        );
        assert!(parts[1].1.exists() && !parts[3].1.exists());

        let (root, store, lease, parts) = collected_store();
        let lock = root.join("lease.lock");
        let mut store = store.with_verifier(Interrupted {
            asked: 0,
            act: move || std::fs::remove_file(&lock).unwrap(),
        });
        assert_eq!(
            store.publish_collected(&lease, || true),
            Err(Withheld::Stopped(None))
        );
        assert!(parts.iter().all(|(_, path)| !path.exists()));
    }

    /// What was collected, changed since, is not a collection to publish. One
    /// that cannot be read is not called changed.
    #[test]
    fn a_changed_collection_is_not_an_unreadable_one() {
        let (root, mut store, lease, _) = collected_store();
        let login = root.join(format!("collected-{}.auth", lease.nonce));
        std::fs::write(&login, b"synthetic private changed cache").unwrap();
        let left = whole_store(&root);
        for answer in [
            store.publish_collected(&lease, || true).err(),
            store.standing(&lease).err(),
        ] {
            assert_eq!(answer, Some(Withheld::Disagrees("collection")));
        }
        assert_eq!(whole_store(&root), left);
        std::fs::remove_file(&login).unwrap();
        for answer in [
            store.publish_collected(&lease, || true).err(),
            store.standing(&lease).err(),
        ] {
            assert_eq!(answer, Some(Withheld::Unread));
        }
    }

    /// The state says whether there is anything to publish, and a locked
    /// login is told from one still out. Only a sign-in unlocks one.
    #[test]
    fn only_a_collected_state_has_a_login_to_publish() {
        let (root, store, lease, _) = collected_store();
        assert_eq!(store.collected(), Ok(lease.clone()));
        let state = root.join("state.json");
        let ready = State::Ready(lease.installed.clone());
        for (held, answer) in [
            (ready, Withheld::NotCollected),
            (State::Leased(lease.clone()), Withheld::NotCollected),
            (State::Quarantined(lease), Withheld::Quarantined),
        ] {
            std::fs::write(&state, serde_json::to_vec(&held).unwrap()).unwrap();
            assert_eq!(store.collected(), Err(answer));
            assert_eq!(store.state().unwrap(), held);
        }
        std::fs::write(&state, b"{").unwrap();
        assert_eq!(store.collected(), Err(Withheld::Unread));
    }
    fn owner() -> u32 {
        rustix::process::geteuid().as_raw()
    }
    /// No answer of a publication carries a byte of the login.
    #[test]
    fn a_publication_answer_and_its_records_hold_no_login() {
        let (_, mut store, lease, parts) = collected_store();
        let receipt: Receipt = store.publish_collected(&lease, || true).unwrap();
        let mut said = format!("{:?}", Standing::Whole(receipt));
        for (part, path) in &parts {
            if *part != "login" {
                said += &std::fs::read_to_string(path).unwrap();
            }
        }
        assert!(!said.contains("synthetic private cache"));
    }

    struct ReplacementVerifier;
    impl PrivateVerifier for ReplacementVerifier {
        fn verify(&mut self, _: &[u8], _: &str) -> Result<Vec<u8>, CacheError> {
            Ok(b"synthetic private changed cache".to_vec())
        }
    }
    #[test]
    fn collection_conserves_verified_replacement_instead_of_spent_input() {
        let (_, mut store) = seeded();
        let lease = collected(&mut store);
        let mut store = store.with_verifier(ReplacementVerifier);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        assert_eq!(
            read_private(
                &store.root,
                &format!("collected-{}.auth", lease.nonce),
                store.owner,
                CACHE_LIMIT
            )
            .unwrap(),
            b"synthetic private changed cache"
        );
    }
    /// A store leased to a Job that has stopped and left `bytes` as its cache.
    fn stopped_with(
        expected: &mut super::super::verification::Expected,
        bytes: &[u8],
    ) -> (FileStore<AwaitingVerification>, Lease) {
        let (prepared, mut binding, running, _) = super::super::tests::fixture();
        expected.run = prepared.run.clone();
        binding.issuer = super::super::verification::ISSUER.into();
        binding.principal = expected.subject.clone();
        let root = boss_testing::scratch_dir("managed-private-provider-store");
        // mode-bits-ok: private renewal fixture directory, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = FileStore::open(
            &root,
            rustix::process::geteuid().as_raw(),
            AwaitingVerification,
        )
        .unwrap();
        // This collection fixture begins after an already admitted run; it
        // does not invent initial issuer installation/admission verification.
        let lease = Lease {
            installed: super::super::Installed::from_binding(&binding).unwrap(),
            run: prepared.run.clone(),
            nonce: expected.nonce,
            binding: Some(running.identity()),
        };
        retain_once(
            &store.root,
            "state.json",
            &serde_json::to_vec(&State::Leased(lease.clone())).unwrap(),
            store.owner,
        )
        .unwrap();
        let mount = boss_testing::scratch_dir("managed-private-provider-retained");
        // mode-bits-ok: private retained-volume fixture directory, never an executable file
        std::fs::set_permissions(&mount, std::fs::Permissions::from_mode(0o700)).unwrap();
        let directory = private_directory(&mount, store.owner).unwrap();
        retain_once(&directory, "auth.json", bytes, store.owner).unwrap();
        store.attach_retained(
            RetainedCache::open(&mount, store.owner, &lease, &running, &terminal()).unwrap(),
        );
        (store, lease)
    }
    /// Review 96ca2231 F1 (68e53553), through the owned store: a Job that ran
    /// longer than the id_token it was given is collected like any other.
    #[tokio::test]
    async fn a_job_that_outlives_its_signed_identity_is_still_renewed_and_collected() {
        let (mut expected, provider, bytes) = super::super::verification::tests::outlived_fixture();
        let (store, lease) = stopped_with(&mut expected, &bytes);
        let renewed =
            super::super::verification::renew_store(&expected, &provider, store, lease.clone())
                .await;
        assert_eq!(renewed.as_ref().err(), None);
        let mut store = renewed.unwrap();
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        assert!(matches!(store.state().unwrap(), State::Collected(owner, _) if owner == lease));
        assert_ne!(store.original_collection(&lease).unwrap(), bytes);
    }
    /// The proof is made after the Job stopped, so its age counts from there
    /// and not from the Job. One held past its own `exp` collects nothing; the
    /// replacement it named stays retained for recovery.
    #[tokio::test]
    async fn a_proof_that_expires_before_collection_quarantines_and_keeps_the_replacement() {
        let (mut expected, provider, bytes) = super::super::verification::tests::provider_fixture();
        let (store, lease) = stopped_with(&mut expected, &bytes);
        let mut store =
            super::super::verification::renew_store(&expected, &provider, store, lease.clone())
                .await
                .unwrap();
        super::super::verification::tests::expire(&mut store.verifier);
        assert_eq!(
            super::super::finish(&lease, &terminal(), &mut store),
            Err(CacheError::Quarantined)
        );
        assert_eq!(store.state().unwrap(), State::Quarantined(lease.clone()));
        assert!(store.original_collection(&lease).is_err());
        assert_eq!(
            read_private(
                &store.root,
                &format!("renew-{}-replacement.private", lease.nonce),
                store.owner,
                CACHE_LIMIT
            )
            .unwrap(),
            store.verifier.replacement()
        );
    }
    #[tokio::test]
    async fn async_renewal_uses_the_owned_store_and_leaves_a_durable_unavailable_collection() {
        let (mut expected, provider, bytes) = super::super::verification::tests::provider_fixture();
        let (store, lease) = stopped_with(&mut expected, &bytes);
        let mut store =
            super::super::verification::renew_store(&expected, &provider, store, lease.clone())
                .await
                .unwrap();
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        assert!(matches!(store.state().unwrap(), State::Collected(_, _)));
        let collected = read_private(
            &store.root,
            &format!("collected-{}.auth", lease.nonce),
            store.owner,
            CACHE_LIMIT,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&collected).unwrap()["tokens"]["refresh_token"],
            "SYNTHETIC_NEW_REFRESH"
        );
        assert_eq!(
            read_private(
                &store.root,
                &format!("renew-{}-original.private", lease.nonce),
                store.owner,
                CACHE_LIMIT
            )
            .unwrap(),
            bytes
        );
        assert_eq!(
            read_private(
                &store.root,
                &format!("renew-{}-replacement.private", lease.nonce),
                store.owner,
                CACHE_LIMIT
            )
            .unwrap(),
            collected
        );
        assert_eq!(
            store.reconcile_collected(&lease).unwrap(),
            lease.nonce.to_string()
        );
        assert!(matches!(store.state().unwrap(), State::Collected(_, _)));
        for phase in [
            "original",
            "keys",
            "access-before",
            "refresh-intent",
            "refresh-response",
            "replacement-keys",
            "access-after",
            "replacement",
        ] {
            assert!(
                read_private(
                    &store.root,
                    &format!("renew-{}-{phase}.private", lease.nonce),
                    store.owner,
                    CACHE_LIMIT
                )
                .is_ok()
            );
        }
    }

    /// 68e53553: retention can only judge a file it has a `Place` for. Every
    /// file a whole renewal writes is a login copy with one, or a record that
    /// holds no login; a new file must choose a side here.
    #[tokio::test]
    async fn retention_names_every_file_of_a_renewal_that_holds_a_login() {
        use super::super::retention::{Id, Place};
        use base64::Engine;
        let (mut expected, provider, bytes) = super::super::verification::tests::provider_fixture();
        let (store, lease) = stopped_with(&mut expected, &bytes);
        let note = serde_json::json!({"schema":1});
        let first = || Place::Installed(Id::parse("first").unwrap());
        retain_once(&store.root, &first().file(), &bytes, store.owner).unwrap();
        for phase in ["authorize", "before", "after"] {
            store.retain_upload_guard(&lease, phase, &note).unwrap();
        }
        store.begin_upload(&lease, &note).unwrap();
        store.stage_upload(&lease, &bytes, &note).unwrap();
        store.retain_upload(&lease, &bytes, &note).unwrap();
        let mut store =
            super::super::verification::renew_store(&expected, &provider, store, lease.clone())
                .await
                .unwrap();
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        store.publish(&lease).unwrap();

        let entries: Vec<String> = rustix::fs::Dir::read_from(&store.root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_str().unwrap().to_owned())
            .filter(|name| !matches!(name.as_str(), "." | ".."))
            .collect();
        let holding: std::collections::BTreeSet<String> = entries
            .into_iter()
            .filter(|name| {
                let raw = read_private(&store.root, name, store.owner, 16 * 1024 * 1024).unwrap();
                let body = serde_json::from_slice::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v["body_base64"].as_str().map(str::to_owned))
                    .map(|body| {
                        base64::engine::general_purpose::STANDARD
                            .decode(body)
                            .unwrap()
                    })
                    .unwrap_or_default();
                [raw, body]
                    .iter()
                    .any(|text| String::from_utf8_lossy(text).contains("refresh_token"))
            })
            .collect();
        let n = lease.nonce;
        let places = [
            first(),
            Place::Uploaded(n),
            Place::RenewalInput(n),
            Place::RefreshResponse(n),
            Place::Replacement(n),
            Place::Collected(n),
            Place::Published(n),
        ];
        assert_eq!(holding, places.iter().map(Place::file).collect());
    }

    #[test]
    fn committed_collection_error_remains_unavailable_after_reopen_and_exact_recovery() {
        let (root, mut store) = seeded();
        let lease = collected(&mut store);
        store.fail_after_rename = true;
        assert_eq!(
            super::super::finish(&lease, &terminal(), &mut store),
            Err(CacheError::Conflict)
        );
        assert!(matches!(store.state().unwrap(), State::Collected(_, _)));
        drop(store);
        let mut reopened =
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).unwrap();
        assert_eq!(
            reopened.reconcile_collected(&lease).unwrap(),
            lease.nonce.to_string()
        );
        let (prepared, binding, _, _) = super::super::tests::fixture();
        assert_eq!(
            reopened.acquire_enrolled(&prepared, &binding, uuid::Uuid::new_v4()),
            Err(CacheError::Conflict)
        );
    }

    #[test]
    fn recovery_rejects_changed_private_original_even_when_account_verification_passes() {
        let (_, mut store) = seeded();
        let lease = collected(&mut store);
        super::super::finish(&lease, &terminal(), &mut store).unwrap();
        let mut file = open_file(
            &store.root,
            &format!("collected-{}.auth", lease.nonce),
            OFlags::WRONLY | OFlags::TRUNC,
        )
        .unwrap();
        file.write_all(b"synthetic private changed cache").unwrap();
        file.sync_all().unwrap();
        assert!(
            store.reconcile_collected(&lease).is_err(),
            "account equality does not prove the retained original"
        );
    }

    #[test]
    fn collection_requires_the_observed_workspace_to_remain_retained() {
        let (_, mut store) = seeded();
        let lease = collected(&mut store);
        let (_, _, running, _) = super::super::tests::fixture();
        let mut outcome = terminal();
        outcome.workspace_retained = false;
        assert!(
            RetainedCache::open(
                Path::new("/absent-private-mount"),
                store.owner,
                &lease,
                &running,
                &outcome
            )
            .is_err()
        );
        let root = boss_testing::scratch_dir("managed-cache-erased-retention");
        // mode-bits-ok: private retention-control directory, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            RetainedCache::open(&root, store.owner, &lease, &running, &outcome).is_err(),
            "a directory is not evidence that the original workspace survived"
        );
    }

    #[test]
    fn committed_acquire_and_running_errors_never_reopen_readiness() {
        for during_bind in [false, true] {
            let (root, mut store) = seeded();
            let (prepared, binding, running, _) = super::super::tests::fixture();
            let nonce = uuid::Uuid::new_v4();
            if during_bind {
                let lease = store.acquire_enrolled(&prepared, &binding, nonce).unwrap();
                store.fail_after_rename = true;
                assert!(super::super::bind(&lease, &running, &mut store).is_err());
            } else {
                store.fail_after_rename = true;
                assert!(store.acquire_enrolled(&prepared, &binding, nonce).is_err());
            }
            assert!(!matches!(store.state().unwrap(), State::Ready(_)));
            drop(store);
            let mut reopened =
                FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier)
                    .unwrap();
            assert!(
                reopened
                    .acquire_enrolled(&prepared, &binding, uuid::Uuid::new_v4())
                    .is_err()
            );
        }
    }

    #[test]
    fn retained_mount_conserves_original_pvc_uid_and_existing_readonly_collector_contract() {
        let (prepared, _, _, _) = super::super::tests::fixture();
        let spec = crate::launch_job::Spec {
            run_id: &prepared.run,
            image: &prepared.image,
            login_secret: &prepared.login,
            bound: prepared.bound,
            grace: prepared.grace,
        };
        let mut pvc = crate::launch_job::workspace_manifest(&spec);
        pvc["metadata"]["uid"] = serde_json::json!("original-volume-uid");
        pvc["metadata"]["resourceVersion"] = serde_json::json!("1");
        let mut job = crate::launch_job::recovery_manifest(&spec).unwrap();
        job["metadata"]["uid"] = serde_json::json!("trusted-collector-uid");
        job["metadata"]["resourceVersion"] = serde_json::json!("1");
        let mount = RetainedMount::from_observations(&spec, &pvc, &pvc, &job).unwrap();
        assert_eq!(mount.workspace_uid, "original-volume-uid");
        assert_eq!(mount.collector.uid(), "trusted-collector-uid");
        let mut replaced = pvc.clone();
        replaced["metadata"]["uid"] = serde_json::json!("replacement");
        assert!(RetainedMount::from_observations(&spec, &pvc, &replaced, &job).is_err());
        for mutation in [0, 1, 2] {
            let mut foreign = job.clone();
            match mutation {
                0 => {
                    foreign["spec"]["template"]["spec"]["containers"][0]["volumeMounts"][0]["readOnly"] =
                        serde_json::json!(false)
                }
                1 => foreign["metadata"]["namespace"] = serde_json::json!("boss"),
                _ => {
                    foreign["spec"]["template"]["spec"]["automountServiceAccountToken"] =
                        serde_json::json!(true)
                }
            }
            assert!(RetainedMount::from_observations(&spec, &pvc, &pvc, &foreign).is_err());
        }
    }

    #[test]
    fn exclusive_lock_links_permissions_and_readiness_overwrite_are_refused() {
        let (root, mut store) = seeded();
        assert!(FileStore::open(&root, store.owner, FixtureVerifier).is_err());
        let state = store.state().unwrap();
        assert_eq!(
            store.compare_swap(&state, &state),
            Err(CacheError::InvalidBinding)
        );
        drop(store);
        let linked = root.with_extension("linked");
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        assert!(
            FileStore::open(
                &linked,
                rustix::process::geteuid().as_raw(),
                FixtureVerifier
            )
            .is_err()
        );
        // mode-bits-ok: deliberately non-private directory for a refusal control
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            FileStore::open(&root, rustix::process::geteuid().as_raw(), FixtureVerifier).is_err()
        );
    }
}
