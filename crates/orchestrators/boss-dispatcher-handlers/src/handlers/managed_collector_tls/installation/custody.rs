//! Which broker holds the installation, and the one lock its immutable
//! originals are written under (68e53553, S4; ported from the saved ref's
//! custody.rs). Genesis stays immutable. Losing the selected custody must
//! never select it again.
//!
//! Only genesis can be selected here. Handing the installation to a successor
//! needs the native mutation journal and a quiescence snapshot, which are not
//! ported yet, so a head naming anything but genesis is refused, not followed.
use super::*;

const HEAD: &str = "custody-head.json";
const OPERATION: &str = "installation-operation.lock";
const SERVING: &str = "installation-serving.lock";
const SCHEMA: u32 = 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    schema: u32,
    original_sha256: String,
    current_sha256: String,
}

/// The selected custody: its digest and the exact container that holds it.
pub(super) fn selected(root: &File, owner: u32) -> Result<(String, Incarnation), Refused> {
    let original: Original =
        serde_json::from_slice(&read(root, ORIGINAL, owner, LIMIT)?).map_err(|_| Refused)?;
    let genesis = original.sha256()?;
    let head: Head =
        serde_json::from_slice(&read(root, HEAD, owner, LIMIT)?).map_err(|_| Refused)?;
    if head.schema != SCHEMA || head.original_sha256 != genesis || head.current_sha256 != genesis {
        return Err(Refused);
    }
    Ok((genesis, Incarnation::from_root(&original)?))
}
pub(super) fn resolve(root: &File, owner: u32, expected: &str) -> Result<Incarnation, Refused> {
    let (digest, incarnation) = selected(root, owner)?;
    if digest != expected {
        return Err(Refused);
    }
    Ok(incarnation)
}
pub(super) fn before_genesis(root: &File) -> Result<(), Refused> {
    match open(root, HEAD, OFlags::RDONLY) {
        Err(error) if error == rustix::io::Errno::NOENT => Ok(()),
        _ => Err(Refused),
    }
}
pub(super) fn retain_genesis(
    root: &ProtectedRoot,
    owner: u32,
    original: &Original,
) -> Result<(), Refused> {
    let original_sha256 = original.sha256()?;
    let head = Head {
        schema: SCHEMA,
        current_sha256: original_sha256.clone(),
        original_sha256,
    };
    retain(
        root,
        HEAD,
        &serde_json::to_vec(&head).map_err(|_| Refused)?,
        owner,
    )?;
    Ok(())
}

// The directory is private to the broker/installer. Cold reopen checks present
// custody; it cannot attest inode continuity across an unobserved host restore.
// Live handles retain the original descriptors of both locks, never a pathname
// or copied device/inode declaration supplied by a request. These descriptors
// are only compared with, never locked: each lock is taken on its own open.
#[derive(Clone)]
pub(in crate::handlers::managed_collector_tls) struct ProtectedRoot {
    directory: Arc<File>,
    operation: Arc<File>,
    serving: Arc<File>,
}
impl std::ops::Deref for ProtectedRoot {
    type Target = File;
    fn deref(&self) -> &File {
        &self.directory
    }
}
impl ProtectedRoot {
    pub(super) fn open(directory: File, owner: u32) -> Result<Self, Refused> {
        let named = |name| match open(&directory, name, OFlags::RDWR) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error == rustix::io::Errno::NOENT => Ok(None),
            Err(_) => Err(Refused),
        };
        let (operation, serving) = match (named(OPERATION)?, named(SERVING)?) {
            (Some(operation), Some(serving)) => (operation, serving),
            // Only an empty directory may start a lock domain. A missing lock
            // beside retained originals, or beside the other lock, is a loss
            // and not a first run: a half-made root is never completed.
            (None, None) if empty(&directory)? => {
                (create(&directory, OPERATION)?, create(&directory, SERVING)?)
            }
            _ => return Err(Refused),
        };
        let protected = Self {
            directory: Arc::new(directory),
            operation: Arc::new(operation),
            serving: Arc::new(serving),
        };
        protected.check(owner)?;
        Ok(protected)
    }
    /// Every use of the root passes here first and last, so an owner whose
    /// serving lock was unlinked or replaced is refused at its next use.
    pub(super) fn check(&self, owner: u32) -> Result<(), Refused> {
        let directory = self.directory.metadata().map_err(|_| Refused)?;
        if !directory.is_dir() || directory.uid() != owner || directory.mode() & 0o777 != 0o700 {
            return Err(Refused);
        }
        for (name, pinned) in [(OPERATION, &self.operation), (SERVING, &self.serving)] {
            let named = open(self, name, OFlags::RDWR).map_err(|_| Refused)?;
            check_file(pinned, &named, owner)?;
        }
        Ok(())
    }
}
fn check_file(pinned: &File, file: &File, owner: u32) -> Result<(), Refused> {
    let pinned = pinned.metadata().map_err(|_| Refused)?;
    let actual = file.metadata().map_err(|_| Refused)?;
    if !actual.is_file()
        || actual.uid() != owner
        || actual.mode() & 0o777 != 0o600
        || actual.nlink() != 1
        || pinned.nlink() != 1
        || (actual.dev(), actual.ino()) != (pinned.dev(), pinned.ino())
    {
        return Err(Refused);
    }
    Ok(())
}
fn create(directory: &File, name: &str) -> Result<File, Refused> {
    let file = open(
        directory,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
    )
    .map_err(|_| Refused)?;
    file.sync_all().map_err(|_| Refused)?;
    directory.sync_all().map_err(|_| Refused)?;
    Ok(file)
}
fn empty(root: &File) -> Result<bool, Refused> {
    let mut directory = rustix::fs::Dir::read_from(root).map_err(|_| Refused)?;
    while let Some(entry) = directory.read() {
        let entry = entry.map_err(|_| Refused)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An exclusive lock released when its last holder drops it. Closing alone is
/// not enough: a child forked elsewhere in this process holds a copy of the
/// descriptor until it execs, and would keep the lock past its owner.
pub(super) struct Held(File);
impl std::ops::Deref for Held {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn operation_lock(root: &ProtectedRoot, owner: u32) -> Result<Held, Refused> {
    root.check(owner)?;
    let lock = open(root, OPERATION, OFlags::RDWR).map_err(|_| Refused)?;
    check_file(&root.operation, &lock, owner)?;
    lock.lock().map_err(|_| Refused)?;
    let lock = Held(lock);
    check_file(&root.operation, &lock, owner)?;
    root.check(owner)?;
    Ok(lock)
}
/// Never waits: an installation someone else serves is refused, not queued for.
/// Never creates either: a new file under this name would be a second lock
/// beside the one a live owner may hold (review 0907ac48 F1, 68e53553).
pub(super) fn serving_lock(root: &ProtectedRoot, owner: u32) -> Result<Held, Refused> {
    root.check(owner)?;
    let lock = open(root, SERVING, OFlags::RDWR).map_err(|_| Refused)?;
    check_file(&root.serving, &lock, owner)?;
    lock.try_lock().map_err(|_| Refused)?;
    let lock = Held(lock);
    check_file(&root.serving, &lock, owner)?;
    root.check(owner)?;
    Ok(lock)
}
fn private_file(file: &File, owner: u32) -> Result<(u64, u64), Refused> {
    let metadata = file.metadata().map_err(|_| Refused)?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(Refused);
    }
    Ok((metadata.dev(), metadata.ino()))
}
/// The held lock must be the file this installation names, not a copy of it.
pub(super) fn owner_at(root: &File, owner: u32, custody: &ServingOwner) -> Result<(), Refused> {
    let installed = open(root, SERVING, OFlags::RDONLY).map_err(|_| Refused)?;
    if private_file(&installed, owner)? != private_file(&custody.lock, owner)? {
        return Err(Refused);
    }
    Ok(())
}

#[cfg(test)]
mod operation_lock_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn private_root() -> (std::path::PathBuf, u32) {
        let path = boss_testing::scratch_dir("installation-operation-lock");
        // mode-bits-ok: private test directory, never an executable file.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let uid = std::fs::metadata(&path).unwrap().uid();
        (path, uid)
    }

    #[test]
    fn replacement_operation_lock_cannot_authorize_an_immutable_write() {
        let (path, uid) = private_root();
        let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        let _held = operation_lock(&root, uid).unwrap();
        let replacement = path.join("replacement");
        std::fs::write(&replacement, b"").unwrap();
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(replacement, path.join(OPERATION)).unwrap();
        assert!(operation_lock(&root, uid).is_err());
        assert!(retain(&root, "must-not-exist.json", b"{}", uid).is_err());
        assert!(!path.join("must-not-exist.json").exists());
    }

    #[test]
    fn nonempty_installation_missing_lock_cannot_bootstrap_on_reopen() {
        let (path, uid) = private_root();
        let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        retain(&root, "original.json", b"{}", uid).unwrap();
        std::fs::remove_file(path.join(OPERATION)).unwrap();
        assert!(ProtectedRoot::open(File::open(&path).unwrap(), uid).is_err());
        assert!(!path.join(OPERATION).exists());
    }

    #[test]
    fn missing_operation_lock_cannot_be_recreated_while_original_is_held() {
        let (path, uid) = private_root();
        let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        let _held = operation_lock(&root, uid).unwrap();
        std::fs::remove_file(path.join(OPERATION)).unwrap();
        assert!(
            operation_lock(&root, uid).is_err(),
            "missing original lock must refuse, never create a second lock domain"
        );
        assert!(!path.join(OPERATION).exists());
    }

    /// Two ways to one state: a crash between creating the two locks, and a
    /// root made before the serving lock was created with the operation lock
    /// (car 02f21b8f at a6e5705f, never used in production). Neither can be
    /// told from a lost lock, so both refuse and nothing is recreated. A root
    /// that crashed there holds nothing yet: start again in an empty directory.
    #[test]
    fn a_root_holding_only_one_of_its_locks_is_refused_and_not_completed() {
        for missing in [OPERATION, SERVING] {
            for original in [false, true] {
                let (path, uid) = private_root();
                let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
                if original {
                    retain(&root, "original.json", b"{}", uid).unwrap();
                }
                drop(root);
                assert!(ProtectedRoot::open(File::open(&path).unwrap(), uid).is_ok());
                std::fs::remove_file(path.join(missing)).unwrap();
                assert!(
                    ProtectedRoot::open(File::open(&path).unwrap(), uid).is_err(),
                    "missing {missing}, original {original}"
                );
                assert!(!path.join(missing).exists());
            }
        }
    }

    /// The limit of the pin: a process that opens the root after its serving
    /// lock was replaced sees a complete root, pins the replacement and may
    /// take it while the first owner still runs. What stops two of them acting
    /// is that the handle already open refuses everything from then on.
    #[test]
    fn a_handle_opened_before_a_serving_lock_was_replaced_never_follows_it() {
        let (path, uid) = private_root();
        let before = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        let _held = serving_lock(&before, uid).unwrap();
        let replacement = path.join("replacement");
        std::fs::write(&replacement, b"").unwrap();
        // mode-bits-ok: a private lock file exactly like the original, never an executable.
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(replacement, path.join(SERVING)).unwrap();
        let after = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        assert!(serving_lock(&after, uid).is_ok());
        assert!(serving_lock(&before, uid).is_err());
        assert!(operation_lock(&before, uid).is_err());
        assert!(retain(&before, "must-not-exist.json", b"{}", uid).is_err());
        assert!(!path.join("must-not-exist.json").exists());
    }

    #[test]
    fn a_descriptor_copied_by_a_forked_child_cannot_keep_a_dropped_lock() {
        let (path, uid) = private_root();
        let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
        let held = serving_lock(&root, uid).unwrap();
        // What a fork leaves behind: a second descriptor on the same open file.
        let copied = held.try_clone().unwrap();
        assert!(serving_lock(&root, uid).is_err());
        drop(held);
        assert!(serving_lock(&root, uid).is_ok());
        drop(copied);
    }

    #[test]
    fn a_shared_or_linked_serving_lock_is_refused() {
        for linked in [false, true] {
            let (path, uid) = private_root();
            let root = ProtectedRoot::open(File::open(&path).unwrap(), uid).unwrap();
            drop(serving_lock(&root, uid).unwrap());
            if linked {
                std::fs::hard_link(path.join(SERVING), path.join("second-link")).unwrap();
            } else {
                // mode-bits-ok: deliberate permission drift of a lock file, never an executable.
                std::fs::set_permissions(
                    path.join(SERVING),
                    std::fs::Permissions::from_mode(0o644),
                )
                .unwrap();
            }
            assert!(serving_lock(&root, uid).is_err(), "linked {linked}");
        }
    }
}
