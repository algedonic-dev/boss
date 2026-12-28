//! Every proof here is made by the production enrollment door from a
//! synthetic signed identity; no login, provider or network is real.
use super::super::{State, retention, verification::tests::Enrolled};
use super::*;
use crate::{launch_controller::Prepared, launch_installation::Bindings};
use files::{AwaitingVerification, FileStore, PrivateVerifier};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use verification::Verified;

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}
fn open<V: PrivateVerifier + 'static>(root: &Path, verifier: V) -> FileStore<V> {
    FileStore::open(root, uid(), verifier).unwrap()
}
fn state(root: &Path) -> State {
    open(root, AwaitingVerification).state().unwrap()
}
fn write(root: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(root.join(name), bytes).unwrap();
    // mode-bits-ok: a private store file, never executable
    std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o600)).unwrap();
}
fn json(root: &Path, name: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap()
}
fn contents(root: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

struct Launch {
    root: PathBuf,
    person: Enrolled,
    prepared: Prepared,
    bindings: Bindings,
    request: ipc::Request,
}
/// An empty private store and one launch's agreeing command and bindings.
fn launch() -> Launch {
    let person = Enrolled::new();
    let (prepared, mut bindings, _, _) = super::super::tests::fixture();
    bindings.principal = "synthetic-subject".into();
    bindings.storage_generation = "2026-12-25T00:00:00+00:00".into();
    let root = boss_testing::scratch_dir("issuer-held-lease");
    // mode-bits-ok: private broker fixture directory, never an executable file
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let request = ipc::Request {
        schema: 1,
        run: prepared.run.parse().unwrap(),
        credential: bindings.credential.clone(),
        nonce: uuid::Uuid::new_v4(),
        phase: ipc::Phase::Acquire {
            generation: person.operation().to_string(),
            execution: Some(ipc::Execution {
                bound_seconds: prepared.bound.as_secs(),
                grace_seconds: prepared.grace.as_secs(),
                snapshot: prepared.snapshot.clone(),
                prompt_sha256: "a".repeat(64),
                argv: prepared.argv.clone(),
            }),
        },
    };
    Launch {
        root,
        person,
        prepared,
        bindings,
        request,
    }
}
async fn installed() -> (Launch, FileStore<Verified>) {
    let mut launch = launch();
    let mut store = open(&launch.root, launch.person.proof().await);
    store.install_initial(&launch.bindings).unwrap();
    (launch, store)
}
impl Launch {
    fn acquire(&self, store: FileStore<Verified>) -> Result<HeldLease, CacheError> {
        acquire_verified(&self.request, &self.prepared, &self.bindings, store)
    }
}

#[tokio::test]
async fn an_enrolled_login_is_leased_once_and_dropping_the_lease_releases_nothing() {
    let (mut launch, store) = installed().await;
    let mut held = launch.acquire(store).unwrap();
    let generation = launch.person.operation().to_string();
    assert_eq!(
        held.intent_binding().unwrap(),
        serde_json::json!({"schema":1,"run":launch.prepared.run,"nonce":launch.request.nonce,
            "credential":launch.bindings.credential,"issuer":verification::ISSUER,
            "principal":"synthetic-subject",
            "issuer_storage_generation":"2026-12-25T00:00:00+00:00",
            "cache_generation":generation}),
        "the private generation and the issuer's own are separate facts"
    );
    assert!(
        FileStore::open(&launch.root, uid(), AwaitingVerification).is_err(),
        "another broker opened the store under a held lease"
    );
    let lease = held.lease().clone();
    drop(held);
    assert_eq!(state(&launch.root), State::Leased(lease.clone()));
    // Neither the same run nor another gets it back by asking again.
    for nonce in [launch.request.nonce, uuid::Uuid::new_v4()] {
        launch.request.nonce = nonce;
        let store = open(&launch.root, launch.person.proof().await);
        assert_eq!(launch.acquire(store).err(), Some(CacheError::Conflict));
        assert_eq!(state(&launch.root), State::Leased(lease.clone()));
    }
}

#[tokio::test]
async fn an_install_keeps_one_login_copy_retention_can_name_and_no_token_in_a_record() {
    let (launch, store) = installed().await;
    drop(store);
    let files = contents(&launch.root);
    let operation = launch.person.operation().to_string();
    let login = retention::Place::Installed(retention::Id::parse(&operation).unwrap()).file();
    assert_eq!(files[&login], launch.person.login());
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            login.as_str(),
            "issuer-original.json",
            "lease.lock",
            "selected.json",
            "state.json"
        ]
    );
    let tokens = serde_json::from_slice::<serde_json::Value>(launch.person.login()).unwrap();
    for (name, bytes) in files.iter().filter(|(name, _)| **name != login) {
        let text = String::from_utf8_lossy(bytes);
        for token in ["id_token", "access_token", "refresh_token"] {
            let value = tokens["tokens"][token].as_str().unwrap();
            assert!(!text.contains(value), "{name} holds the {token}");
        }
    }
    let enrollment = &json(&launch.root, "issuer-original.json")["enrollment"];
    assert_eq!(enrollment["enrollment_operation"], operation);
    assert_eq!(enrollment["workspace"], "synthetic-workspace");
}

#[tokio::test]
async fn only_a_persons_consent_for_these_bindings_installs_a_login() {
    let refused = |launch: &Launch, proof: Verified, bindings: &Bindings, why: &str| {
        let mut store = open(&launch.root, proof);
        assert_eq!(
            store.install_initial(bindings),
            Err(CacheError::InvalidBinding),
            "{why}"
        );
        drop(store);
        assert_eq!(
            contents(&launch.root).into_keys().collect::<Vec<_>>(),
            ["lease.lock"],
            "{why}: a refused install wrote"
        );
    };
    let mut launch = launch();
    let renewal = launch.person.renewal().await;
    refused(&launch, renewal, &launch.bindings, "a renewal's proof");
    let mut expired = launch.person.proof().await;
    verification::tests::expire(&mut expired);
    refused(&launch, expired, &launch.bindings, "an expired proof");
    for field in ["credential", "principal", "issuer"] {
        let mut foreign = launch.bindings.clone();
        match field {
            "credential" => foreign.credential = "another-login".into(),
            "principal" => foreign.principal = "another-subject".into(),
            _ => foreign.issuer = "https://issuer.invalid".into(),
        }
        let proof = launch.person.proof().await;
        refused(&launch, proof, &foreign, field);
    }
}

#[tokio::test]
async fn an_install_is_finished_by_its_own_proof_and_replaced_by_no_other() {
    let (mut launch, store) = installed().await;
    drop(store);
    let whole = contents(&launch.root);
    // Lost after any record: the same proof finishes it to the same bytes.
    for lost in ["state.json", "selected.json"] {
        std::fs::remove_file(launch.root.join(lost)).unwrap();
        let mut store = open(&launch.root, launch.person.proof().await);
        store.install_initial(&launch.bindings).unwrap();
        drop(store);
        assert_eq!(contents(&launch.root), whole, "{lost}");
    }
    // A second enrollment, whole or over a part, changes nothing.
    for lost in [None, Some("state.json"), Some("issuer-original.json")] {
        if let Some(name) = lost {
            std::fs::remove_file(launch.root.join(name)).unwrap();
        }
        let before = contents(&launch.root);
        let mut store = open(&launch.root, Enrolled::new().proof().await);
        assert_eq!(
            store.install_initial(&launch.bindings),
            Err(CacheError::Conflict)
        );
        drop(store);
        assert_eq!(contents(&launch.root), before, "{lost:?}");
    }
}

#[tokio::test]
async fn an_install_never_makes_a_leased_store_ready_again() {
    let (mut launch, store) = installed().await;
    let lease = launch.acquire(store).unwrap().lease().clone();
    let before = contents(&launch.root);
    let mut store = open(&launch.root, launch.person.proof().await);
    assert_eq!(
        store.install_initial(&launch.bindings),
        Err(CacheError::Conflict)
    );
    drop(store);
    assert_eq!(contents(&launch.root), before);
    assert_eq!(state(&launch.root), State::Leased(lease));
}

#[tokio::test]
async fn a_store_whose_records_do_not_agree_is_neither_leased_nor_changed() {
    for change in [
        "no enrollment record",
        "no selection",
        "no login",
        "another login's bytes",
        "another live login of the same person",
        "a changed selection",
        "a record of an older form",
        "a record with no consent",
        "a consent for another principal",
        "a selection no acknowledgement backs",
        "ready metadata for another generation",
    ] {
        let (mut launch, store) = installed().await;
        drop(store);
        let root = launch.root.clone();
        let login = format!("generation-{}.auth", launch.person.operation());
        let mut original = json(&root, "issuer-original.json");
        let mut selected = json(&root, "selected.json");
        // A changed enrollment record with the selection pointed at it: a
        // digest that agrees does not make the record true.
        let rewrite = |original: &serde_json::Value| {
            let raw = serde_json::to_vec(original).unwrap();
            let mut selected = json(&root, "selected.json");
            selected["original_sha256"] = crate::launch_controller::hash(&raw).into();
            write(&root, "issuer-original.json", &raw);
            write(
                &root,
                "selected.json",
                &serde_json::to_vec(&selected).unwrap(),
            );
        };
        match change {
            "no enrollment record" => {
                std::fs::remove_file(root.join("issuer-original.json")).unwrap()
            }
            "no selection" => std::fs::remove_file(root.join("selected.json")).unwrap(),
            "no login" => std::fs::remove_file(root.join(&login)).unwrap(),
            "another login's bytes" => write(&root, &login, b"{}"),
            "another live login of the same person" => {
                // The proof opened below vouches for these bytes, so only
                // the enrollment record can say they are not the login.
                launch.person = Enrolled::new();
                write(&root, &login, launch.person.login());
            }
            "a changed selection" => {
                selected["bytes"] = 0.into();
                write(
                    &root,
                    "selected.json",
                    &serde_json::to_vec(&selected).unwrap(),
                );
            }
            "a record of an older form" => {
                original["schema"] = 0.into();
                rewrite(&original);
            }
            "a record with no consent" => {
                original.as_object_mut().unwrap().remove("enrollment");
                rewrite(&original);
            }
            "a consent for another principal" => {
                original["enrollment"]["subject"] = "another-subject".into();
                rewrite(&original);
            }
            "a selection no acknowledgement backs" => {
                // Whole, live bytes under a published name, and Ready beside
                // them: only the acknowledgement is missing.
                let next = uuid::Uuid::new_v4().to_string();
                let file = format!("generation-{next}.auth");
                write(&root, &file, launch.person.login());
                selected["private_file"] = file.into();
                selected["installed"]["generation"] = next.clone().into();
                write(
                    &root,
                    "selected.json",
                    &serde_json::to_vec(&selected).unwrap(),
                );
                let ready = serde_json::json!({"Ready":selected["installed"]});
                write(&root, "state.json", &serde_json::to_vec(&ready).unwrap());
                launch.request.phase = match launch.request.phase {
                    ipc::Phase::Acquire { execution, .. } => ipc::Phase::Acquire {
                        generation: next,
                        execution,
                    },
                    phase => phase,
                };
            }
            _ => {
                let mut ready = json(&root, "state.json");
                ready["Ready"]["generation"] = uuid::Uuid::new_v4().to_string().into();
                write(&root, "state.json", &serde_json::to_vec(&ready).unwrap());
            }
        }
        let before = contents(&root);
        let store = open(&root, launch.person.proof().await);
        assert!(launch.acquire(store).is_err(), "{change}");
        assert_eq!(contents(&root), before, "{change}: a refused lease wrote");
    }
}

#[tokio::test]
async fn a_command_of_another_launch_is_refused_before_the_lease_is_written() {
    for change in [
        "schema",
        "run",
        "nonce",
        "credential",
        "generation",
        "bound",
        "grace",
        "snapshot",
        "argv",
        "no command",
        "another phase",
        "bindings",
        "storage generation",
        "login secret",
    ] {
        let (mut launch, store) = installed().await;
        let request = &mut launch.request;
        match change {
            "schema" => request.schema = 2,
            "run" => request.run = uuid::Uuid::new_v4(),
            "nonce" => request.nonce = uuid::Uuid::nil(),
            "credential" => request.credential = "another-login".into(),
            "another phase" => request.phase = ipc::Phase::Bind {},
            "bindings" => launch.bindings.image = "another-image".into(),
            "storage generation" => launch.bindings.storage_generation.push('0'),
            "login secret" => launch.prepared.login = "another-secret".into(),
            _ => {
                let ipc::Phase::Acquire {
                    generation,
                    execution,
                } = &mut request.phase
                else {
                    unreachable!()
                };
                let command = execution.as_mut().unwrap();
                match change {
                    // The issuer's own generation is not the private one.
                    "generation" => generation.clone_from(&launch.bindings.storage_generation),
                    "bound" => command.bound_seconds += 1,
                    "grace" => command.grace_seconds += 1,
                    "snapshot" => command.snapshot.bytes += 1,
                    "argv" => command.argv.push("--more".into()),
                    _ => *execution = None,
                }
            }
        }
        let before = contents(&launch.root);
        assert_eq!(
            launch.acquire(store).err(),
            Some(CacheError::InvalidBinding),
            "{change}"
        );
        assert_eq!(contents(&launch.root), before, "{change}");
    }
}

#[tokio::test]
async fn a_held_lease_is_judged_again_before_its_binding_is_written_down() {
    for change in ["enrollment", "login", "expiry", "state", "lock"] {
        let (launch, store) = installed().await;
        let root = &launch.root;
        let mut held = launch.acquire(store).unwrap();
        held.intent_binding().unwrap();
        let mut leased = json(root, "state.json");
        match change {
            "enrollment" => {
                let mut original = json(root, "issuer-original.json");
                original["enrollment"]["workspace"] = "another-workspace".into();
                write(
                    root,
                    "issuer-original.json",
                    &serde_json::to_vec(&original).unwrap(),
                );
            }
            "login" => write(
                root,
                &format!("generation-{}.auth", launch.person.operation()),
                b"{}",
            ),
            "expiry" => held.store.expire(),
            "state" => {
                leased["Leased"]["nonce"] = uuid::Uuid::new_v4().to_string().into();
                write(root, "state.json", &serde_json::to_vec(&leased).unwrap());
            }
            _ => std::fs::remove_file(root.join("lease.lock")).unwrap(),
        }
        assert!(held.intent_binding().is_err(), "{change}");
        assert_eq!(
            json(root, "state.json"),
            leased,
            "{change}: it was released"
        );
    }
}
