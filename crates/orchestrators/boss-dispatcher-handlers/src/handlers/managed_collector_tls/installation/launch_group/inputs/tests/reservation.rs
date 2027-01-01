//! An admitted command, the login it leases and the group it reserves. The
//! login is a synthetic one, put in a real store by the production
//! enrollment door (managed_cache/issuer/tests.rs has the lease's own tests).
use super::super::super::tests::group_authority;
use super::*;
use crate::launch_controller::managed_cache::verification::{self, tests::Enrolled};
use boss_jobs::credentials::generation::GenerationAuthority;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) struct Reserving {
    pub(super) store: Arc<FileBoundStore>,
    pub(super) owner: ServingOwner,
    pub(super) root: PathBuf,
    pub(super) logins: PathBuf,
    pub(super) person: Enrolled,
    pub(super) binding: crate::launch_installation::Bindings,
    pub(super) request: ipc::Request,
    pub(super) caller: ipc::Caller,
    pub(super) metadata: Arc<Metadata>,
}
/// Every file in a store by name and digest, so a refusal can be shown to
/// have changed none.
pub(super) fn contents(root: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| {
            (
                entry.file_name().into_string().unwrap(),
                crate::launch_controller::hash(&std::fs::read(entry.path()).unwrap()),
            )
        })
        .collect()
}
impl Reserving {
    pub(super) async fn new() -> Self {
        let (store, root) =
            crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
        let store = Arc::new(store);
        let owner = store.serving_owner().await.unwrap();
        let (mut request, mut binding, caller, mut metadata) = admission_fixture();
        let mut person = Enrolled::new();
        binding.credential = "dedicated-managed-login".into();
        binding.issuer = verification::ISSUER.into();
        binding.principal = "synthetic-subject".into();
        request.credential = binding.credential.clone();
        let row = &mut Arc::get_mut(&mut metadata).unwrap().credential;
        row["id"] = json!(binding.credential);
        row["issuer"] = json!(binding.issuer);
        row["principal"] = json!(binding.principal);
        let ipc::Phase::Acquire { generation, .. } = &mut request.phase else {
            unreachable!()
        };
        *generation = person.operation().to_string();
        install(&root, &binding);
        // Where the installation says its login store is (`install`).
        let logins = root.join("store");
        std::fs::create_dir(&logins).unwrap();
        // mode-bits-ok: private broker fixture directory, never an executable file
        let private = <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700);
        std::fs::set_permissions(&logins, private).unwrap();
        FileStore::open(&logins, uid(), person.proof().await)
            .unwrap()
            .install_initial(&binding)
            .unwrap();
        Self {
            store,
            owner,
            root,
            logins,
            person,
            binding,
            request,
            caller,
            metadata,
        }
    }
    pub(super) async fn admitted(&self) -> RetainedCommand {
        admit_command(
            &self.request,
            signed(&self.caller),
            self.metadata.clone(),
            || 0,
            self.store.clone(),
            self.owner.clone(),
        )
        .await
        .unwrap()
    }
    /// The login this launch leases, as its enrollment kept it.
    pub(super) fn login(&self) -> &[u8] {
        self.person.login()
    }
    pub(super) async fn login_store(&mut self) -> FileStore<Verified> {
        FileStore::open(&self.logins, uid(), self.person.proof().await).unwrap()
    }
    pub(super) async fn reserve(
        &mut self,
        retained: RetainedCommand,
        authority: Arc<dyn GenerationAuthority>,
    ) -> Result<Group, Unreserved> {
        let logins = self.login_store().await;
        retained.reserve_group(logins, authority, || 0).await
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.logins.join("state.json")).unwrap()).unwrap()
    }
    /// The groups and attempts the protected root holds, by name.
    fn groups(&self) -> Vec<String> {
        contents(&self.root)
            .into_keys()
            .filter(|name| name.starts_with("launch-group-"))
            .collect()
    }
    fn leased(&self) -> bool {
        let lease = &self.state()["Leased"];
        lease["run"] == self.request.run.to_string()
            && lease["nonce"] == self.request.nonce.to_string()
    }
}
pub(super) fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[tokio::test]
async fn an_admitted_command_spends_its_lease_into_one_durable_group() {
    let mut launch = Reserving::new().await;
    let authority = group_authority(&launch.store).await;
    let retained = launch.admitted().await;
    let admission = json!({"name":retained.name,"sha256":retained.sha256});
    let prepared = serde_json::to_value(&retained.command.prepared).unwrap();
    let group = launch
        .reserve(retained, authority.clone())
        .await
        .ok()
        .unwrap();

    let run = launch.request.run;
    let name = format!("launch-group-{run}.json");
    assert_eq!(launch.groups(), [name.as_str()], "an attempt was reserved");
    let kept = std::fs::read(launch.root.join(&name)).unwrap();
    assert_eq!(kept, group.original);
    let intent = &serde_json::from_slice::<Value>(&kept).unwrap()["intent"];
    assert_eq!(
        intent["lease_binding"],
        json!({"schema":1,"run":run,"nonce":launch.request.nonce,
            "credential":launch.binding.credential,"issuer":launch.binding.issuer,
            "principal":launch.binding.principal,
            "issuer_storage_generation":launch.binding.storage_generation,
            "cache_generation":launch.person.operation()})
    );
    assert_eq!(
        intent["request"],
        serde_json::to_value(&launch.request).unwrap()
    );
    assert_eq!(
        intent["bindings"],
        serde_json::to_value(&launch.binding).unwrap()
    );
    assert_eq!(intent["prepared"], prepared);
    assert_eq!(intent["admission"], admission);
    // Named, not copied: the whole originals are in the admission.
    assert_eq!(
        intent["controller"],
        json!({"kind":"Pod","metadata":{"namespace":"boss-dev","name":"controller",
            "uid":launch.caller.pod_uid}})
    );
    assert_eq!(
        intent["controller_account"],
        json!({"kind":"ServiceAccount","metadata":{"namespace":"boss-dev","name":"dev-session",
            "uid":launch.caller.service_account_uid}})
    );
    for (object, kind) in [
        (Object::Workspace, "PersistentVolumeClaim"),
        (Object::Job, "Job"),
    ] {
        let (request, _) = object.requested(intent, run).unwrap();
        assert_eq!(request["kind"], kind);
        assert!(
            group.response(object).await.is_err(),
            "{kind} was attempted"
        );
    }
    // No byte of the login is in the intent.
    let login: Value = serde_json::from_slice(launch.person.login()).unwrap();
    let text = String::from_utf8(kept).unwrap();
    for token in ["id_token", "access_token", "refresh_token"] {
        assert!(!text.contains(login["tokens"][token].as_str().unwrap()));
    }

    // The generation waits for this group, the store's lock is free, and the
    // login is still this run's: closing the store released no lease.
    assert!(authority.seal().await.is_err());
    assert!(launch.leased());
    drop(launch.login_store().await);
    let (store, owner) = (launch.store.clone(), launch.owner.clone());
    let resumed = Group::resume(store, owner, run, launch.request.nonce, authority.clone())
        .await
        .unwrap();
    assert_eq!(resumed.original, group.original);

    // A run has one group: asked again, nothing is leased or written.
    let before = (contents(&launch.logins), launch.groups());
    let again = launch.admitted().await;
    assert_eq!(
        launch.reserve(again, authority).await.err(),
        Some(Unreserved::Nothing)
    );
    assert_eq!((contents(&launch.logins), launch.groups()), before);
}

/// Everything that can be judged without the lease is judged before it is
/// taken: nothing here returns a lease, so a refusal after it costs the login.
/// One login serves every case, because none of them may touch it.
#[tokio::test]
async fn a_refusal_that_needs_no_lease_leaves_the_login_ready() {
    let mut launch = Reserving::new().await;
    let own = group_authority(&launch.store).await;
    let foreign = crate::handlers::managed_collector_tls::tests::launch_group_fixture().await;
    let foreign = group_authority(&Arc::new(foreign)).await;
    for change in [
        "an expired caller",
        "a changed admission",
        "a lost admission",
        "an installation replaced since",
        "a lost installation",
        "a group already there",
        "a Job too large to send",
        "an intent too large to keep",
        "another installation's generation",
        "another phase",
    ] {
        install(&launch.root, &launch.binding);
        let mut authority = own.clone();
        let mut retained = launch.admitted().await;
        let admission = launch.root.join(&retained.name);
        let mut now = 0;
        match change {
            "an expired caller" => now = launch.caller.expires_at,
            "a changed admission" => {
                let mut kept: Value =
                    serde_json::from_slice(&std::fs::read(&admission).unwrap()).unwrap();
                kept["clock_samples"] = json!([1, 1]);
                std::fs::write(&admission, serde_json::to_vec(&kept).unwrap()).unwrap();
            }
            "a lost admission" => std::fs::remove_file(&admission).unwrap(),
            "an installation replaced since" => {
                let mut next = launch.binding.clone();
                next.binary_version = "installed since the admission".into();
                install(&launch.root, &next);
            }
            "a lost installation" => {
                std::fs::remove_file(launch.root.join("managed-metadata/installation.json"))
                    .unwrap();
            }
            "a group already there" => {
                let (run, held) = (launch.request.run, launch.store.clone());
                held.filesystem(move |root, uid| {
                    retain(root, &Group::file(run), b"another nonce's intent", uid)
                })
                .await
                .unwrap();
            }
            "a Job too large to send" => {
                retained.command.prepared.image = format!(
                    "registry.invalid/{}@sha256:{}",
                    "a".repeat(CREATE_REQUEST_LIMIT),
                    "a".repeat(64)
                );
            }
            "an intent too large to keep" => {
                retained.command.prepared.transcript_pattern = "a".repeat(LIMIT as usize);
            }
            "another installation's generation" => authority = foreign.clone(),
            _ => retained.request.phase = ipc::Phase::Bind {},
        }
        let before = (contents(&launch.logins), launch.groups());
        assert!(before.0.contains_key("state.json") && !launch.leased());
        let logins = launch.login_store().await;
        assert_eq!(
            retained
                .reserve_group(logins, authority, move || now)
                .await
                .err(),
            Some(Unreserved::Nothing),
            "{change}"
        );
        assert_eq!(
            (contents(&launch.logins), launch.groups()),
            before,
            "{change}"
        );
        for group in launch.groups() {
            std::fs::remove_file(launch.root.join(group)).unwrap();
        }
    }
    // The control: what every case was refused with is otherwise accepted.
    install(&launch.root, &launch.binding);
    let retained = launch.admitted().await;
    assert!(launch.reserve(retained, own).await.is_ok());
}

/// The login store's own refusal: another run holds the login, or this
/// command asks for a generation the store does not select. No intent is
/// written, and the store is left to whoever holds it.
#[tokio::test]
async fn a_refused_lease_reserves_no_group() {
    for change in ["leased already", "another generation", "another enrollment"] {
        let mut launch = Reserving::new().await;
        let authority = group_authority(&launch.store).await;
        match change {
            "leased already" => {
                let retained = launch.admitted().await;
                let store = launch.login_store().await;
                let mut request = launch.request.clone();
                request.nonce = uuid::Uuid::new_v4();
                let command = &retained.command;
                drop(
                    issuer::acquire_verified(&request, &command.prepared, &launch.binding, store)
                        .unwrap(),
                );
            }
            "another generation" => {
                let ipc::Phase::Acquire { generation, .. } = &mut launch.request.phase else {
                    unreachable!()
                };
                *generation = uuid::Uuid::new_v4().to_string();
            }
            // Installed since the login was enrolled: the store holds the
            // enrollment to every binding it was made under.
            _ => {
                launch.binding.binary_version = "installed since the enrollment".into();
                install(&launch.root, &launch.binding);
            }
        }
        let retained = launch.admitted().await;
        let before = contents(&launch.logins);
        assert_eq!(
            launch.reserve(retained, authority.clone()).await.err(),
            Some(Unreserved::Lease),
            "{change}"
        );
        assert_eq!(contents(&launch.logins), before, "{change}");
        assert!(launch.groups().is_empty(), "{change}");
        authority.seal().await.unwrap();
    }
}

/// A generation that closed before the group was registered: the lease and
/// the intent stand, the answer names both, and nothing may be sent.
#[tokio::test]
async fn a_group_its_generation_refuses_is_named_and_keeps_its_lease() {
    let mut launch = Reserving::new().await;
    let authority = group_authority(&launch.store).await;
    authority.seal().await.unwrap();
    let retained = launch.admitted().await;
    let name = Group::file(launch.request.run);
    assert_eq!(
        launch.reserve(retained, authority.clone()).await.err(),
        Some(Unreserved::Group(name.clone()))
    );
    assert!(launch.leased());
    assert_eq!(launch.groups(), [name]);
    let (store, owner) = (launch.store.clone(), launch.owner.clone());
    let (run, nonce) = (launch.request.run, launch.request.nonce);
    assert!(
        Group::resume(store, owner, run, nonce, authority)
            .await
            .is_err(),
        "a closed generation took a group"
    );
}

/// Between the lease and the intent, which is where a killed process stops:
/// the login says whose it is, no intent is there, and until the intent is
/// kept no other broker opens the login store. The clock is read last before
/// the lease, so taking the operation lock there holds the reservation at
/// exactly that point.
#[tokio::test]
async fn the_login_store_stays_locked_until_the_intent_is_kept() {
    let mut launch = Reserving::new().await;
    let authority = group_authority(&launch.store).await;
    let retained = launch.admitted().await;
    let logins = launch.login_store().await;
    let (resume, held) = std::sync::mpsc::channel::<()>();
    let (store, stopped) = (launch.store.clone(), std::sync::Mutex::new(Some(held)));
    let clock = move || {
        let operation = custody::operation_lock(&store.root, uid()).unwrap();
        let held = stopped.lock().unwrap().take().unwrap();
        std::thread::spawn(move || {
            let _ = held.recv();
            drop(operation);
        });
        0
    };
    let reserving = tokio::spawn(retained.reserve_group(logins, authority.clone(), clock));
    let leased = async {
        while !launch.leased() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), leased)
        .await
        .expect("the login was leased");
    // Long enough for a store closed too early to have been closed.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(launch.groups().is_empty());
    let proof = launch.person.proof().await;
    assert!(
        FileStore::open(&launch.logins, uid(), proof).is_err(),
        "another broker opened the store before the intent was kept"
    );
    resume.send(()).unwrap();
    assert!(reserving.await.unwrap().is_ok());
    assert_eq!(launch.groups(), [Group::file(launch.request.run)]);
}

/// An installation lost once the login is leased keeps no intent, and the
/// answer still names where one might have been.
#[tokio::test]
async fn an_installation_lost_after_the_lease_keeps_no_intent() {
    let mut launch = Reserving::new().await;
    let authority = group_authority(&launch.store).await;
    let retained = launch.admitted().await;
    let logins = launch.login_store().await;
    let serving = launch.root.join("installation-serving.lock");
    let clock = move || {
        std::fs::remove_file(&serving).unwrap();
        0
    };
    assert_eq!(
        retained.reserve_group(logins, authority, clock).await.err(),
        Some(Unreserved::Group(Group::file(launch.request.run)))
    );
    assert!(launch.leased());
    assert!(launch.groups().is_empty());
}

/// The caller's wait is not the reservation's life: one that stops waiting
/// at its first poll still leaves a whole registered group, never a lease
/// with no intent.
#[tokio::test]
async fn a_reservation_outlives_the_caller_that_stops_waiting() {
    let mut launch = Reserving::new().await;
    let authority = group_authority(&launch.store).await;
    let retained = launch.admitted().await;
    let logins = launch.login_store().await;
    {
        let mut waiting = Box::pin(retained.reserve_group(logins, authority.clone(), || 0));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
    }
    let (run, nonce) = (launch.request.run, launch.request.nonce);
    let whole = async {
        // The lock is free only when the reservation has ended.
        loop {
            let proof = launch.person.proof().await;
            if FileStore::open(&launch.logins, uid(), proof).is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), whole)
        .await
        .expect("the reservation ended");
    assert!(launch.leased());
    assert!(authority.seal().await.is_err(), "it was not registered");
    let (store, owner) = (launch.store.clone(), launch.owner.clone());
    Group::resume(store, owner, run, nonce, authority)
        .await
        .ok()
        .unwrap();
}
