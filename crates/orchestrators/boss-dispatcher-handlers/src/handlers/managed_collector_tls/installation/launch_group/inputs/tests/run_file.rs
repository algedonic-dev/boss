//! The run's file, written for its reader (68e53553 S4). The writer and the
//! reader meet here: what `write_run_file` leaves is read by the real
//! `scope::FileRecords`, and by the metadata broker's own resolver.
use super::super::records::run_file::{Unwritten, passing};
use super::records::{Running, value};
use super::reservation::contents;
use super::*;
use crate::launch_controller::managed_cache::scope::BrokerRecords as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

impl Running {
    /// A group whose first record is kept, and that record.
    pub(super) async fn recorded() -> (Self, scope::Record) {
        let running = Self::new().await;
        let record = running.keep(running.observed()).await.unwrap();
        (running, record)
    }
    pub(super) fn metadata(&self) -> PathBuf {
        self.launch.root.join("managed-metadata")
    }
    fn run_name(&self) -> String {
        format!("{}.json", self.launch.request.run)
    }
    fn run_file(&self) -> PathBuf {
        self.metadata().join(self.run_name())
    }
    /// The metadata directory's files, by name and digest, but for the
    /// installation's own.
    pub(super) fn written(&self) -> std::collections::BTreeMap<String, String> {
        let mut files = contents(&self.metadata());
        files.remove("installation.json");
        files
    }
    pub(super) async fn reader(&self) -> scope::FileRecords {
        scope::FileRecords::from_installation(&self.launch.store, self.launch.owner.clone())
            .await
            .unwrap()
    }
}
/// What `write_run_file` publishes with.
fn whole(directory: &File, staging: &str, name: &str, bytes: &[u8]) -> Result<(), Unpublished> {
    publish_in(directory, staging, name, bytes, |file, bytes| {
        file.write_all(bytes)
    })
}

/// Nothing is there for the reader until the group's record is kept. Then the
/// reader gets exactly that record, once, and the broker resolves the run by
/// it.
#[tokio::test]
async fn a_kept_record_is_what_the_runs_reader_gets() {
    let running = Running::new().await;
    let run = running.launch.request.run;
    let reader = running.reader().await;
    assert_eq!(
        running.group.write_run_file().await.err(),
        Some(Unwritten::Nothing),
        "a group with no kept record"
    );
    assert!(running.written().is_empty());
    assert!(reader.read(run).await.is_err());

    let record = running.keep(running.observed()).await.unwrap();
    assert!(reader.read(run).await.is_err(), "keeping it is not writing");
    let answered = running.group.write_run_file().await.unwrap();
    assert_eq!(value(&answered), value(&record));
    assert_eq!(value(&reader.read(run).await.unwrap()), value(&record));
    assert_eq!(
        running.written().into_keys().collect::<Vec<_>>(),
        [running.run_name()]
    );
    let kept = std::fs::metadata(running.run_file()).unwrap();
    assert_eq!(kept.mode() & 0o777, 0o600);

    // Asked again, and by the group reopened after a restart and under
    // bindings installed since: the same file, not one written over it.
    let mut next = running.launch.binding.clone();
    next.binary_version = "installed since".into();
    install(&running.launch.root, &next);
    let resumed = Group::resume(
        running.launch.store.clone(),
        running.launch.owner.clone(),
        run,
        running.launch.request.nonce,
        running.authority.clone(),
    )
    .await
    .ok()
    .unwrap();
    for group in [running.group.as_ref(), &resumed] {
        assert_eq!(
            value(&group.write_run_file().await.unwrap()),
            value(&record)
        );
    }
    let again = std::fs::metadata(running.run_file()).unwrap();
    assert_eq!(
        (again.ino(), again.mtime_nsec()),
        (kept.ino(), kept.mtime_nsec())
    );
    assert_eq!(value(&reader.read(run).await.unwrap()), value(&record));

    // The reader's own user: the broker resolves a Bind of this run from the
    // file, against the cluster's present answers.
    let mut metadata = (*running.launch.metadata).clone();
    // The shared fixture's own Job and workspace bear this run's names.
    metadata.objects.retain(|(resource, name, _)| {
        *resource == Resource::ControllerAccount || name == "controller"
    });
    for (resource, object) in [
        (Resource::Job, &record.original_job),
        (Resource::Pod, &record.original_pod),
        (Resource::Workspace, &record.original_workspace),
    ] {
        let name = object["metadata"]["name"].as_str().unwrap().to_owned();
        metadata.objects.push((resource, name, object.clone()));
    }
    let mut request = running.launch.request.clone();
    request.phase = ipc::Phase::Bind {};
    let caller = ipc::Caller {
        pod_name: running.launch.caller.pod_name.clone(),
        expires_at: boss_clock_client::wall_now().timestamp() + 3600,
        ..running.launch.caller
    };
    let resolver = scope::Resolver {
        records: Arc::new(reader),
        metadata: Arc::new(metadata),
    };
    let scope = ipc::ScopePort::resolve(&resolver, &caller, &request)
        .await
        .ok()
        .unwrap();
    assert_eq!(scope.running.unwrap().pod_name(), "agent-pod");
}

/// The login is in the file by its Secret's name only: neither a byte of the
/// leased login nor the caller's signed token.
#[tokio::test]
async fn a_run_file_holds_no_credential_value() {
    let (running, _) = Running::recorded().await;
    running.group.write_run_file().await.unwrap();
    let text = std::fs::read_to_string(running.run_file()).unwrap();
    assert!(text.contains(&running.launch.binding.secret));
    let login: Value = serde_json::from_slice(running.launch.login()).unwrap();
    for token in ["id_token", "access_token", "refresh_token"] {
        let token = login["tokens"][token].as_str().unwrap();
        assert!(!token.is_empty() && !text.contains(token));
    }
    let file: Value = serde_json::from_str(&text).unwrap();
    let mut keys = file.as_object().unwrap().keys().collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        [
            "bindings",
            "controller_pod",
            "controller_pod_uid",
            "controller_sa_uid",
            "installed",
            "original_job",
            "original_pod",
            "original_workspace",
            "owner",
            "prepared",
            "prompt_sha256",
            "store_root",
        ]
    );
}

/// What already stands under the run's name and is not this record, whole and
/// private, is refused and left exactly as it is.
#[tokio::test]
async fn another_file_under_the_runs_name_is_refused_and_left() {
    let (running, record) = Running::recorded().await;
    running.group.write_run_file().await.unwrap();
    let (path, name) = (running.run_file(), running.run_name());
    let own = std::fs::read(&path).unwrap();
    let mut other = value(&record);
    other["original_pod"]["metadata"]["uid"] = json!("another-pod");
    let other = serde_json::to_vec(&other).unwrap();
    let beside = running.launch.root.join("beside");
    let set = |bytes: &[u8], mode: u32| {
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, bytes).unwrap();
        // mode-bits-ok: a record of the fixture, never an executable.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for change in [
        "another record",
        "a part of it",
        "nothing in it",
        "this record and more",
        "this record open to others",
        "this record under two names",
        "a link to this record",
    ] {
        let _ = std::fs::remove_file(&beside);
        set(&own, 0o600);
        match change {
            "another record" => set(&other, 0o600),
            "a part of it" => set(&own[..own.len() / 2], 0o600),
            "nothing in it" => set(b"", 0o600),
            "this record and more" => set(&[&own[..], b"{}"].concat(), 0o600),
            "this record open to others" => set(&own, 0o644),
            "this record under two names" => std::fs::hard_link(&path, &beside).unwrap(),
            _ => {
                std::fs::rename(&path, &beside).unwrap();
                std::os::unix::fs::symlink(&beside, &path).unwrap();
            }
        }
        let before = (
            std::fs::symlink_metadata(&path).unwrap().ino(),
            std::fs::read(&path).unwrap(),
        );
        assert_eq!(
            running.group.write_run_file().await.err(),
            Some(Unwritten::Taken(name.clone())),
            "{change}"
        );
        let after = (
            std::fs::symlink_metadata(&path).unwrap().ino(),
            std::fs::read(&path).unwrap(),
        );
        assert_eq!(after, before, "{change}");
        assert_eq!(std::fs::read_dir(running.metadata()).unwrap().count(), 2);
    }
    // The control: its own file, whole and private, is confirmed, and so is
    // the same record laid out another way, which its reader reads the same
    // (review 243462f7 of car 4381bbf2). Neither is written over.
    let _ = std::fs::remove_file(&beside);
    let laid_out = serde_json::to_vec_pretty(&value(&record)).unwrap();
    assert_ne!(laid_out, own);
    for bytes in [own, laid_out] {
        set(&bytes, 0o600);
        assert!(running.group.write_run_file().await.is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

/// An open that failed for a passing reason says nothing of what is there, so
/// it is never answered as a name already taken (review 243462f7 of car
/// 4381bbf2). A link, or a file this owner may not open, is what is there.
#[test]
fn only_a_passing_open_failure_leaves_the_name_unjudged() {
    use rustix::io::Errno;
    for error in [Errno::MFILE, Errno::NFILE, Errno::NOMEM, Errno::IO] {
        assert!(passing(error), "{error}");
    }
    for error in [Errno::NOENT, Errno::LOOP, Errno::ACCESS, Errno::NXIO] {
        assert!(!passing(error), "{error}");
    }
}

/// A stop at each stage is answered with what it left, leaves no part under
/// the name the reader opens, and is finished by the next call.
#[tokio::test]
async fn a_stop_while_writing_the_run_file_is_named_and_finished() {
    for (what, stop) in stops() {
        let (running, record) = Running::recorded().await;
        let answered = running.group.write_run_file_with(stop).await.err().unwrap();
        let (name, written) = (running.run_name(), running.written());
        match what {
            "unwritten" => {
                assert_eq!(answered, Unwritten::Nothing);
                assert!(written.is_empty());
            }
            "staged" => {
                let Unwritten::Staging(part) = answered else {
                    panic!("{answered:?}")
                };
                assert_eq!(written.into_keys().collect::<Vec<_>>(), [part]);
            }
            _ => {
                assert_eq!(answered, Unwritten::Unconfirmed(name.clone()), "{what}");
                assert_eq!(written.into_keys().collect::<Vec<_>>(), [name.as_str()]);
            }
        }
        let again = running.group.write_run_file().await;
        match what {
            "altered" => assert_eq!(again.err(), Some(Unwritten::Taken(name))),
            "lost" => assert_eq!(again.err(), Some(Unwritten::Nothing)),
            _ => {
                assert_eq!(value(&again.unwrap()), value(&record), "{what}");
                let reader = running.reader().await;
                let read = reader.read(running.launch.request.run).await.unwrap();
                assert_eq!(value(&read), value(&record), "{what}");
            }
        }
    }
}

/// Each way a write can stop part way, for both files of a run.
pub(super) type Stop = fn(&File, &str, &str, &[u8]) -> Result<(), Unpublished>;
pub(super) fn stops() -> [(&'static str, Stop); 5] {
    [
        ("unwritten", |_, _, _, _| Err(Unpublished::Nothing)),
        ("staged", |directory, staging, name, bytes| {
            publish_in(directory, staging, name, bytes, |file, bytes| {
                file.write_all(&bytes[..bytes.len() / 2])?;
                Err(std::io::Error::other("interrupted"))
            })
        }),
        ("unconfirmed", |directory, staging, name, bytes| {
            whole(directory, staging, name, bytes)?;
            Err(Unpublished::Unconfirmed)
        }),
        // Reported written, and it is not what was asked for.
        ("altered", |directory, staging, name, bytes| {
            whole(directory, staging, name, &bytes[..bytes.len() / 2])
        }),
        // The installation is lost during the write: the root is judged
        // again after it, and that refusal still names the file.
        ("lost", |directory, staging, name, bytes| {
            whole(directory, staging, name, bytes)?;
            rustix::fs::unlinkat(
                directory,
                "../installation-serving.lock",
                rustix::fs::AtFlags::empty(),
            )
            .unwrap();
            Ok(())
        }),
    ]
}

/// Written only from this group's whole record, by the owner that still holds
/// the installation the record was made under.
#[tokio::test]
async fn a_changed_record_or_a_lost_installation_writes_no_run_file() {
    let (running, _) = Running::recorded().await;
    let root = running.launch.root.clone();
    let group = format!("launch-group-{}.json", running.launch.request.run);
    let record = running.file();
    for (name, pointer, changed) in [
        (record.as_str(), "/record/controller_pod", json!("another")),
        (&record, "/group_sha256", json!("0".repeat(64))),
        (&group, "/nonce", json!(uuid::Uuid::from_u128(79))),
        (
            "managed-metadata/installation.json",
            "/store_root",
            json!("/another/store"),
        ),
        ("managed-metadata/installation.json", "/schema", json!(2)),
    ] {
        let path = root.join(name);
        let own = std::fs::read(&path).unwrap();
        let mut file: Value = serde_json::from_slice(&own).unwrap();
        *file.pointer_mut(pointer).unwrap() = changed;
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(
            running.group.write_run_file().await.err(),
            Some(Unwritten::Nothing),
            "{name} {pointer}"
        );
        assert!(running.written().is_empty(), "{name} {pointer}");
        std::fs::write(&path, own).unwrap();
    }
    // A group whose Job has no kept reply has no record to write.
    let reserved = Running::reserved().await;
    assert_eq!(
        reserved.group.write_run_file().await.err(),
        Some(Unwritten::Nothing)
    );
    assert!(reserved.written().is_empty());

    let serving = root.join("installation-serving.lock");
    let moved = root.join("moved-serving.lock");
    std::fs::rename(&serving, &moved).unwrap();
    assert_eq!(
        running.group.write_run_file().await.err(),
        Some(Unwritten::Nothing),
        "a lost serving lock"
    );
    assert!(running.written().is_empty());
    std::fs::rename(&moved, &serving).unwrap();
    assert!(running.group.write_run_file().await.is_ok());
}

/// Two callers at once write one file and both get its record.
#[tokio::test]
async fn two_callers_at_once_write_one_run_file() {
    let (running, record) = Running::recorded().await;
    let (first, second) = tokio::join!(
        running.group.write_run_file(),
        running.group.write_run_file()
    );
    for answered in [first, second] {
        assert_eq!(value(&answered.unwrap()), value(&record));
    }
    assert_eq!(
        running.written().into_keys().collect::<Vec<_>>(),
        [running.run_name()]
    );
}
