//! The run's collection plan, written for its reader (68e53553 S4). The writer
//! and the reader meet here: the collector is launched by the real `launch`
//! over the group's real generation, and what `write_collection_file` leaves is
//! read by the real `scope::FileRecords::read_collection`.
use super::super::records::run_file::Unwritten;
use super::records::{Running, value};
use super::run_file::stops;
use super::*;
use crate::launch_controller::managed_cache::collection::{
    Launched, Plan,
    tests::lifecycle::{collector, kept_stop},
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

struct Collecting {
    running: Running,
    record: scope::Record,
    collector: Arc<Launched>,
}
impl Collecting {
    /// A group whose record is kept and written, and its launched collector.
    async fn new() -> Self {
        let (running, record) = Running::recorded().await;
        running.group.write_run_file().await.unwrap();
        let collector = Self::launch(&running, &record, false).await;
        Self {
            running,
            record,
            collector,
        }
    }
    async fn launch(running: &Running, record: &scope::Record, again: bool) -> Arc<Launched> {
        Arc::new(
            collector(
                &running.reader().await,
                record,
                running.launch.request.nonce,
                running.authority.as_ref(),
                again,
            )
            .await,
        )
    }
    async fn write(&self) -> Result<(), Unwritten> {
        self.write_of(self.collector.clone()).await
    }
    async fn write_of(&self, collector: Arc<Launched>) -> Result<(), Unwritten> {
        self.running.group.write_collection_file(collector).await
    }
    async fn read(&self) -> Option<(Value, Value)> {
        let reader = self.running.reader().await;
        let (record, plan) = reader
            .read_collection::<Plan>(self.running.launch.request.run)
            .await
            .ok()?;
        Some((value(&record), serde_json::to_value(plan).unwrap()))
    }
    fn name(&self) -> String {
        format!("collection-{}.json", self.running.launch.request.run)
    }
    fn file(&self) -> PathBuf {
        self.running.metadata().join(self.name())
    }
    /// The plans and parts of plans the metadata directory holds.
    fn plans(&self) -> Vec<String> {
        let mut names = self.running.written().into_keys().collect::<Vec<_>>();
        names.retain(|name| name.starts_with("collection-"));
        names
    }
}

/// Nothing is there for the reader until the plan is written. Then the reader
/// gets the run's record and exactly that plan, once.
#[tokio::test]
async fn a_launched_collectors_plan_is_what_the_runs_reader_gets() {
    let collecting = Collecting::new().await;
    let launch = &collecting.running.launch;
    assert!(
        collecting.read().await.is_none(),
        "launching is not writing"
    );
    assert!(collecting.plans().is_empty());

    collecting.write().await.unwrap();
    let (record, plan) = collecting.read().await.unwrap();
    assert_eq!(record, value(&collecting.record));
    assert_eq!(plan, collecting.collector.value());
    assert_eq!(collecting.plans(), [collecting.name()]);
    let kept = std::fs::metadata(collecting.file()).unwrap();
    assert_eq!(kept.mode() & 0o777, 0o600);
    assert_eq!(kept.uid(), rustix::process::geteuid().as_raw());

    // Every word is this group's own, read from where it is kept.
    assert_eq!(plan["run"], json!(launch.request.run));
    assert_eq!(plan["nonce"], json!(launch.request.nonce));
    assert_eq!(
        plan["trust_generation"],
        json!(collecting.running.authority.generation())
    );
    assert_eq!(
        plan["workspace_uid"],
        record["original_workspace"]["metadata"]["uid"]
    );
    let proof = format!(
        "compute-stop-{}-{}.json",
        launch.request.run,
        plan["compute_stop"]["invocation"].as_str().unwrap()
    );
    let proof = std::fs::read(collecting.running.metadata().join(proof)).unwrap();
    assert_eq!(
        plan["compute_stop"],
        serde_json::from_slice::<Value>(&proof).unwrap()
    );

    // Asked again, and by the group reopened after a restart: the same file,
    // not one written over it.
    let resumed = Group::resume(
        launch.store.clone(),
        launch.owner.clone(),
        launch.request.run,
        launch.request.nonce,
        collecting.running.authority.clone(),
    )
    .await
    .ok()
    .unwrap();
    for group in [collecting.running.group.as_ref(), &resumed] {
        let again = group.write_collection_file(collecting.collector.clone());
        again.await.unwrap();
    }
    let again = std::fs::metadata(collecting.file()).unwrap();
    assert_eq!(
        (again.ino(), again.mtime_nsec()),
        (kept.ino(), kept.mtime_nsec())
    );

    // The login is not in it.
    let text = std::fs::read_to_string(collecting.file()).unwrap();
    let login: Value = serde_json::from_slice(launch.login()).unwrap();
    for token in ["id_token", "access_token", "refresh_token"] {
        let token = login["tokens"][token].as_str().unwrap();
        assert!(!token.is_empty() && !text.contains(token));
    }
}

/// The group whose creates were really sent, under its own kept intent, is the
/// one its generation holds the collector for.
#[tokio::test]
async fn a_launched_collector_is_linked_to_the_group_that_was_reserved_for_it() {
    let collecting = Collecting::new().await;
    let launch = &collecting.running.launch;
    let kept = launch
        .store
        .generation_authority(collecting.running.authority.generation())
        .await
        .unwrap()
        .read()
        .unwrap();
    let kept = serde_json::to_value(kept).unwrap();
    let (run, nonce) = (launch.request.run.to_string(), launch.request.nonce);
    assert_eq!(kept["compute_groups"].as_object().unwrap().len(), 1);
    assert_eq!(kept["compute_groups"][&run]["collector"], json!(nonce));
    assert_eq!(kept["launches"].as_object().unwrap().len(), 1);
}

/// A collector that is not this group's, word for word, writes nothing.
#[tokio::test]
async fn a_plan_that_is_not_this_groups_is_never_written() {
    let collecting = Collecting::new().await;
    let authority = &collecting.running.authority;
    let own = collecting.collector.value();
    let other = uuid::Uuid::from_u128(77);
    // The generation holds the same objects under another nonce too, so only
    // the group's own nonce tells the two apart.
    let another = uuid::Uuid::from_u128(78);
    authority
        .register_compute_group(another, json!({"nonce":other}))
        .await
        .unwrap();
    authority.start_compute_group(another).await.unwrap();
    authority
        .register_group_collector(another, other, json!({}))
        .await
        .unwrap();
    authority.reserve_create(other).await.unwrap();
    authority
        .created(
            other,
            own["original_job"].clone(),
            own["original_pod"].clone(),
        )
        .await
        .unwrap();
    // A kept, whole proof of the same stop, made for another nonce.
    let reader = collecting.running.reader().await;
    let foreign = kept_stop(&reader, &collecting.record, other).await;
    let earlier = own["compute_stop"]["clock"]["unix_seconds"]
        .as_i64()
        .unwrap()
        - 1;
    for (pointer, word) in [
        ("/run", json!(other)),
        ("/nonce", json!(other)),
        ("/trust_generation", json!(other)),
        ("/workspace_uid", json!("another-workspace")),
        ("/original_job/metadata/uid", json!("another-job")),
        ("/original_pod/metadata/uid", json!("another-pod")),
        ("/compute_stop", json!(null)),
        ("/compute_stop", foreign),
        // Valid in itself, and not what the installation keeps.
        ("/compute_stop/clock/unix_seconds", json!(earlier)),
        ("/compute_stop/invocation", json!(other)),
        // More than its reader would take.
        ("/image_witness", json!({"note":"n".repeat(LIMIT as usize)})),
    ] {
        let altered = Arc::new(collecting.collector.altered(pointer, word));
        assert_eq!(
            collecting.write_of(altered).await.err(),
            Some(Unwritten::Nothing),
            "{pointer}"
        );
        assert!(collecting.plans().is_empty(), "{pointer}");
    }
    // The control: unchanged, it is written.
    collecting.write().await.unwrap();
}

/// Written only beside this group's whole record, by the owner that still
/// holds the installation.
#[tokio::test]
async fn a_changed_record_or_a_lost_installation_writes_no_plan() {
    let collecting = Collecting::new().await;
    let root = collecting.running.launch.root.clone();
    let group = format!(
        "launch-group-{}.json",
        collecting.running.launch.request.run
    );
    let record = collecting.running.file();
    for (name, pointer, changed) in [
        (record.as_str(), "/record/controller_pod", json!("another")),
        (&record, "/group_sha256", json!("0".repeat(64))),
        (&group, "/nonce", json!(uuid::Uuid::from_u128(79))),
        ("managed-metadata/installation.json", "/schema", json!(2)),
    ] {
        let path = root.join(name);
        let own = std::fs::read(&path).unwrap();
        let mut file: Value = serde_json::from_slice(&own).unwrap();
        *file.pointer_mut(pointer).unwrap() = changed;
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(
            collecting.write().await.err(),
            Some(Unwritten::Nothing),
            "{name} {pointer}"
        );
        std::fs::write(&path, own).unwrap();
    }
    let beside = root.join("beside");
    for name in [record.as_str(), "installation-serving.lock"] {
        std::fs::rename(root.join(name), &beside).unwrap();
        assert_eq!(
            collecting.write().await.err(),
            Some(Unwritten::Nothing),
            "{name} gone"
        );
        std::fs::rename(&beside, root.join(name)).unwrap();
    }
    assert!(collecting.plans().is_empty());
    collecting.write().await.unwrap();
}

/// A broker that stopped before the plan was written, with the Pod written on
/// since: the next one is answered the Pod the generation pinned, and that
/// plan is what the run's reader gets (68e53553, S4).
#[tokio::test]
async fn a_restarted_brokers_plan_names_the_pod_that_was_pinned() {
    let collecting = Collecting::new().await;
    let own = collecting.collector.value();
    let found = Collecting::launch(&collecting.running, &collecting.record, true).await;
    for word in ["original_job", "original_pod"] {
        assert_eq!(found.value()[word], own[word]);
    }
    assert!(collecting.plans().is_empty());
    collecting.write_of(found.clone()).await.unwrap();
    assert_eq!(collecting.read().await.unwrap().1, found.value());
}

/// A run's plan is written once. Not even a later genuine plan of the same
/// collector, whose stop proof is another one, takes its place, and what is
/// not a plan is left as it is.
#[tokio::test]
async fn a_written_plan_is_never_replaced() {
    let collecting = Collecting::new().await;
    collecting.write().await.unwrap();
    let path = collecting.file();
    let own = std::fs::read(&path).unwrap();
    let later = Collecting::launch(&collecting.running, &collecting.record, true).await;
    assert_ne!(later.value(), collecting.collector.value());
    let taken = Some(Unwritten::Taken(collecting.name()));
    assert_eq!(collecting.write_of(later).await.err(), taken);
    assert_eq!(std::fs::read(&path).unwrap(), own);

    let set = |bytes: &[u8], mode: u32| {
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, bytes).unwrap();
        // mode-bits-ok: a plan of the fixture, never an executable.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for (bytes, mode) in [
        (own[..own.len() / 2].to_vec(), 0o600),
        (Vec::new(), 0o600),
        (own.clone(), 0o644),
    ] {
        set(&bytes, mode);
        assert_eq!(collecting.write().await.err(), taken);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    // The same plan laid out another way is that plan.
    let laid_out = serde_json::to_vec_pretty(&collecting.collector.value()).unwrap();
    set(&laid_out, 0o600);
    collecting.write().await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), laid_out);
}

/// A stop at each stage is answered with what it left, gives the reader no
/// plan it was not asked to write, and is finished by the next call.
#[tokio::test]
async fn a_stop_while_writing_a_plan_is_named_and_finished() {
    for (what, stop) in stops() {
        let collecting = Collecting::new().await;
        let group = &collecting.running.group;
        let answered = group
            .write_collection_file_with(collecting.collector.clone(), stop)
            .await
            .err()
            .unwrap();
        let (name, plans) = (collecting.name(), collecting.plans());
        match what {
            "unwritten" => {
                assert_eq!(answered, Unwritten::Nothing);
                assert!(plans.is_empty());
            }
            "staged" => {
                let Unwritten::Staging(part) = answered else {
                    panic!("{answered:?}")
                };
                assert_eq!(plans, [part]);
            }
            _ => {
                assert_eq!(answered, Unwritten::Unconfirmed(name.clone()), "{what}");
                assert_eq!(plans, [name.as_str()]);
            }
        }
        if matches!(what, "unwritten" | "staged" | "altered") {
            assert!(collecting.read().await.is_none(), "{what}");
        }
        let again = collecting.write().await;
        match what {
            "altered" => assert_eq!(again.err(), Some(Unwritten::Taken(name))),
            "lost" => assert_eq!(again.err(), Some(Unwritten::Nothing)),
            _ => {
                again.unwrap();
                let (_, plan) = collecting.read().await.unwrap();
                assert_eq!(plan, collecting.collector.value(), "{what}");
            }
        }
    }
}
