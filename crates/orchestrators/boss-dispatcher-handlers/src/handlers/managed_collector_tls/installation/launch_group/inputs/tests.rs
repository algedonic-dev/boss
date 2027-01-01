//! The launch admission's causal tests, ported from the saved ref
//! feat/verify-managed-issuer-publication at 4409719770 (inputs.rs). The
//! fixtures are main's scope fixtures: the run and credential rows are bare.
use super::*;
use crate::launch_controller::managed_cache::ipc::tests::{signed, signed_with_token};
use crate::launch_metadata::CacheError;
use async_trait::async_trait;
use serde_json::json;

#[derive(Clone)]
struct Metadata {
    run: Value,
    credential: Value,
    objects: Vec<(Resource, String, Value)>,
}
#[async_trait]
impl crate::launch_metadata::Metadata for Metadata {
    async fn run(&self, _: uuid::Uuid) -> Result<Value, CacheError> {
        Ok(self.run.clone())
    }
    async fn credential(&self, _: &str) -> Result<Value, CacheError> {
        Ok(self.credential.clone())
    }
    async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError> {
        self.objects
            .iter()
            .find(|(r, n, _)| *r == resource && n == name)
            .map(|(_, _, v)| v.clone())
            .ok_or(CacheError::Unavailable)
    }
}

/// Answers the base reads, except that the second read of `changed` comes
/// back different: an input that moved while the admission was judging it.
struct ChangingMetadata {
    base: Arc<Metadata>,
    changed: &'static str,
    calls: std::sync::Mutex<std::collections::BTreeMap<&'static str, usize>>,
}
impl ChangingMetadata {
    fn second(&self, key: &'static str) -> bool {
        let mut calls = self.calls.lock().unwrap();
        let count = calls.entry(key).or_default();
        *count += 1;
        *count == 2 && self.changed == key
    }
}
#[async_trait]
impl crate::launch_metadata::Metadata for ChangingMetadata {
    async fn run(&self, id: uuid::Uuid) -> Result<Value, CacheError> {
        let mut value = self.base.run(id).await?;
        if self.second("run") {
            value["status"] = json!("closed");
        }
        Ok(value)
    }
    async fn credential(&self, id: &str) -> Result<Value, CacheError> {
        let mut value = self.base.credential(id).await?;
        if self.second("credential") {
            value["principal"] = json!("changed-after-observation");
        }
        Ok(value)
    }
    async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError> {
        if self.changed == "native_error" {
            return Err(CacheError::Unavailable);
        }
        let mut value = self.base.native(resource, name).await?;
        let key = if resource == Resource::Pod {
            "pod"
        } else {
            "account"
        };
        if self.second(key) {
            value["metadata"]["uid"] = json!(uuid::Uuid::new_v4());
        }
        Ok(value)
    }
}

/// The model, effort and profile the fixture's run was dispatched with.
const MODEL: &str = "gpt-fixture";
const EFFORT: &str = "high";

/// The command the launcher makes for that run: the compiled harness row's
/// own template, filled from the run and led by the installed binary. Read
/// off the row, never typed here, so a change to the row's words is not a
/// change to these tests.
fn launched_argv(binary: &str) -> (Vec<String>, String) {
    let row: toml::Value = toml::from_str(std::str::from_utf8(HARNESS).unwrap()).unwrap();
    let (profile, sandbox) = row["sandbox"].as_table().unwrap().iter().next().unwrap();
    let mut argv: Vec<String> = row["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| {
            word.as_str()
                .unwrap()
                .replace("{model}", MODEL)
                .replace("{effort}", EFFORT)
                .replace("{sandbox}", sandbox.as_str().unwrap())
                .replace("{last_message}", "/workspace/artifacts/last-message.txt")
        })
        .collect();
    argv[0] = binary.into();
    (argv, profile.clone())
}

/// What the launcher registered on the run before anything was asked for
/// (launch_cluster.rs), and the Pod it launched from.
fn register(
    run: &mut Value,
    binding: &crate::launch_installation::Bindings,
    execution: &ipc::Execution,
    caller: &ipc::Caller,
    profile: &str,
) {
    let expectation = &run["steps"][0]["metadata"]["worker_start_expectation"];
    let intent = json!({"schema":1,"backend":"cluster","status":"starting",
        "harness":binding.harness,"generation":binding.generation,
        "actor":expectation["actor"],"launched_by":expectation["observer"],
        "declared_model":MODEL,"observed_model":null,"snapshot":execution.snapshot,
        "prompt_sha256":execution.prompt_sha256,"bound_seconds":execution.bound_seconds,
        "grace_seconds":execution.grace_seconds,"dir":"/synthetic/launch",
        "controller":{"pod_name":caller.pod_name,"pod_uid":caller.pod_uid}});
    run["metadata"] = json!({"model":MODEL,"effort":EFFORT,"profile":profile,
        "cluster_launch_intent":intent});
}

fn admission_fixture() -> (
    ipc::Request,
    crate::launch_installation::Bindings,
    ipc::Caller,
    Arc<Metadata>,
) {
    let (record, mut run, objects, caller, mut request) = scope::tests::fixture();
    let mut binding = record.bindings;
    binding.generation = "e".repeat(40);
    binding.harness_sha256 = crate::launch_controller::hash(HARNESS);
    let (argv, profile) = launched_argv(&binding.binary);
    let execution = ipc::Execution {
        bound_seconds: record.prepared.bound.as_secs(),
        grace_seconds: 5,
        snapshot: record.prepared.snapshot,
        prompt_sha256: record.prompt_sha256,
        argv,
    };
    register(&mut run, &binding, &execution, &caller, &profile);
    request.phase = ipc::Phase::Acquire {
        generation: binding.storage_generation.clone(),
        execution: Some(execution),
    };
    (
        request,
        binding,
        caller,
        Arc::new(Metadata {
            run,
            objects,
            credential: scope::tests::credential(),
        }),
    )
}

#[tokio::test]
async fn admission_binds_signed_caller_to_independent_current_originals() {
    let (request, binding, caller, metadata) = admission_fixture();
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert_eq!(
        serde_json::to_value(&observed.request).unwrap(),
        serde_json::to_value(&request).unwrap()
    );
    assert_eq!(
        observed.authentication.original()["caller"],
        json!({"pod_name":"controller","pod_uid":caller.pod_uid,
            "service_account_uid":caller.service_account_uid,"expires_at":caller.expires_at})
    );
    assert_eq!(
        observed.clock_samples,
        vec![0, 0],
        "expiry is judged before the reads and again after"
    );
    let command = observed.result.unwrap();
    assert_eq!(command.prepared.run, request.run.to_string());
    assert_eq!(command.bindings, binding);
    assert_eq!(
        command.controller["metadata"]["uid"],
        caller.pod_uid.to_string()
    );
    assert_eq!(
        command.account["metadata"]["uid"],
        caller.service_account_uid.to_string()
    );
    assert_eq!(observed.originals.as_array().unwrap().len(), 8);
}

#[tokio::test]
async fn admission_rereads_all_current_inputs_and_expiry_before_returning_a_candidate() {
    for changed in [
        "run",
        "credential",
        "pod",
        "account",
        "native_error",
        "expiry",
    ] {
        let (request, binding, caller, base) = admission_fixture();
        let clock_reads = std::cell::Cell::new(0);
        let observed = capture_command(
            &request,
            &binding,
            signed(&caller),
            Arc::new(ChangingMetadata {
                base,
                changed,
                calls: Default::default(),
            }),
            || {
                let reads = clock_reads.get();
                clock_reads.set(reads + 1);
                if changed == "expiry" && reads > 0 {
                    caller.expires_at
                } else {
                    0
                }
            },
        )
        .await;
        assert!(observed.result.is_err(), "changed {changed} was accepted");
        let originals = observed.originals.as_array().unwrap();
        assert!(
            originals.len() >= 3,
            "{changed} discarded observed originals"
        );
        if changed == "native_error" {
            assert_eq!(originals.last().unwrap()["result"]["Err"], "Unavailable");
        }
    }
}

#[tokio::test]
async fn admission_refuses_foreign_or_expired_caller_and_retains_rejected_observations() {
    for change in [
        "pod_uid",
        "account_uid",
        "deleted",
        "principal",
        "run",
        "expiry",
        "missing_name",
        "other_account",
        "pending",
    ] {
        let (request, binding, mut caller, mut metadata) = admission_fixture();
        let source = Arc::get_mut(&mut metadata).unwrap();
        match change {
            "pod_uid" => source.objects[0].2["metadata"]["uid"] = json!(uuid::Uuid::new_v4()),
            "account_uid" => source.objects[1].2["metadata"]["uid"] = json!(uuid::Uuid::new_v4()),
            "deleted" => {
                source.objects[0].2["metadata"]["deletionTimestamp"] = json!("2026-10-17T00:00:00Z")
            }
            "principal" => source.credential["principal"] = json!("foreign-principal"),
            "run" => source.run["status"] = json!("closed"),
            "expiry" => caller.expires_at = 0,
            "missing_name" => caller.pod_name = None,
            // Two guards no test held (review 0a90b3ca A4).
            "other_account" => source.objects[0].2["spec"]["serviceAccountName"] = json!("default"),
            "pending" => source.objects[0].2["status"]["phase"] = json!("Pending"),
            _ => unreachable!(),
        }
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        assert!(observed.result.is_err(), "{change}");
        if !matches!(change, "expiry" | "missing_name") {
            assert!(
                !observed.originals.as_array().unwrap().is_empty(),
                "{change}"
            );
        }
    }
}

#[test]
fn commands_use_protected_harness_bindings_and_exact_registered_expectation() {
    let (request, binding, _, metadata) = admission_fixture();
    let run = metadata.run.clone();
    let ipc::Phase::Acquire {
        execution: Some(execution),
        ..
    } = request.phase.clone()
    else {
        unreachable!()
    };
    let prepared = prepare_command(&request, &binding, &run).unwrap();
    assert_eq!(prepared.actor, "agent-codex");
    assert_eq!(prepared.image, binding.image);
    assert_eq!(prepared.login, binding.secret);
    assert_eq!(prepared.home_env, "CODEX_HOME");
    assert_eq!(prepared.runtime_event, "thread.started");
    assert_eq!(prepared.argv, execution.argv);
    for change in [
        "actor",
        "closed",
        "prompt",
        "snapshot",
        "binary",
        "harness",
        "generation",
    ] {
        let mut current = run.clone();
        let mut bound = binding.clone();
        let mut command = execution.clone();
        match change {
            "actor" => current["steps"][0]["assignee_id"] = json!("different-actor"),
            "closed" => current["status"] = json!("closed"),
            "prompt" => command.prompt_sha256 = "f".repeat(64),
            "snapshot" => command.snapshot.sha256 = "f".repeat(64),
            "binary" => command.argv[0] = "/bin/sh".into(),
            "harness" => bound.harness_sha256 = "f".repeat(64),
            "generation" => bound.storage_generation = "different installed generation".into(),
            _ => unreachable!(),
        }
        let mut attempted = request.clone();
        if let ipc::Phase::Acquire { execution, .. } = &mut attempted.phase {
            *execution = Some(command);
        }
        assert!(
            prepare_command(&attempted, &bound, &current).is_err(),
            "{change} changed the admitted command"
        );
    }
}

/// Main reads every registry row bare (backlog f2eac973); the saved ref
/// unwrapped a `data` envelope. An Acquire with no command is not one either.
#[test]
fn a_command_needs_its_execution_and_a_bare_run_row() {
    let (request, binding, _, metadata) = admission_fixture();
    prepare_command(&request, &binding, &metadata.run).unwrap();
    let enveloped = json!({ "data": metadata.run });
    assert!(prepare_command(&request, &binding, &enveloped).is_err());
    let mut bare = request.clone();
    if let ipc::Phase::Acquire { execution, .. } = &mut bare.phase {
        *execution = None;
    }
    assert!(prepare_command(&bare, &binding, &metadata.run).is_err());
}

/// The admission store's own bound reaches only admissions: the protected
/// store's LIMIT still refuses the same bytes under any other name (saved
/// ref, inputs.rs). An admission's name is fresh, so a name already kept is
/// never replaced and never taken as this admission (review 81c4633a F2).
#[tokio::test]
async fn admission_storage_bound_does_not_relax_unrelated_originals_and_never_replaces_a_kept_record()
 {
    let (store, path) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    store
        .filesystem(move |root, uid| {
            let bytes = vec![b'x'; ADMISSION_LIMIT as usize];
            assert!(retain(root, "unrelated-overflow.json", &bytes, uid).is_err());
            assert_eq!(
                publish_new(root, "a.staging", "a.private", &bytes, uid),
                Ok(())
            );
            assert_eq!(read(root, "a.private", uid, ADMISSION_LIMIT)?, bytes);
            let mut changed = bytes.clone();
            changed[0] = b'y';
            assert_eq!(
                publish_new(root, "b.staging", "a.private", &changed, uid),
                Err(Unpublished::Staging),
                "a kept record was replaced"
            );
            assert_eq!(read(root, "a.private", uid, ADMISSION_LIMIT)?, bytes);
            let mut over = bytes;
            over.push(b'x');
            assert_eq!(
                publish_new(root, "c.staging", "c.private", &over, uid),
                Err(Unpublished::Nothing)
            );
            Ok(())
        })
        .await
        .unwrap();
    let mut names = entries(&path, "");
    names.sort();
    assert_eq!(names, ["a.private", "b.staging"]);
}

/// Review 81c4633a F2: a write that fails after a prefix never leaves that
/// prefix under the final admission name. The part stays under its staging
/// name, which is never read as an admission, and the refusal names it.
#[tokio::test]
async fn an_interrupted_admission_write_leaves_no_final_name_and_names_its_staging() {
    let (store, path) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let left = store
        .filesystem(move |root, uid| {
            Ok(publish_new_with(
                root,
                "launch-admission-x.staging",
                "launch-admission-x.private",
                b"{\"schema\":1,\"eligible\":true}",
                uid,
                |file, bytes| {
                    file.write_all(&bytes[..7])?;
                    Err(std::io::Error::other("injected after a prefix"))
                },
            ))
        })
        .await
        .unwrap();
    assert_eq!(left, Err(Unpublished::Staging));
    assert!(admissions(&path).is_empty(), "a part took the final name");
    assert_eq!(
        std::fs::read(path.join("launch-admission-x.staging")).unwrap(),
        b"{\"schem"
    );
}

/// An admission too large to keep whole is never kept in part, and never
/// yields a command (saved ref, inputs.rs).
#[tokio::test]
async fn oversized_admission_never_yields_a_consumable_candidate() {
    let (request, binding, caller, mut metadata) = admission_fixture();
    Arc::get_mut(&mut metadata).unwrap().run["retention_padding"] = json!("x".repeat(2100 * 1024));
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_ok());
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    let owner = store.serving_owner().await.unwrap();
    install(&root, &binding);
    assert_eq!(
        observed.retain(store, owner).await.err(),
        Some(Unretained::Nothing)
    );
    assert!(
        entries(&root, "launch-admission-").is_empty(),
        "a partial admission was kept"
    );
}

/// An admitted command is handed on only once everything its admission saw
/// is durable under the held installation, larger than the protected store's
/// LIMIT, and the handed-on command still holds that installation (saved ref,
/// inputs.rs; main's ServingOwner refuses a second owner where the saved ref
/// had try_quiesce).
#[tokio::test]
async fn admitted_command_requires_durable_originals_before_it_can_be_consumed() {
    let (request, binding, caller, mut metadata) = admission_fixture();
    Arc::get_mut(&mut metadata).unwrap().run["retention_padding"] = json!("x".repeat(140 * 1024));
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    let expected = observed.originals.clone();
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    install(&root, &binding);
    let owner = store.serving_owner().await.unwrap();
    let retained = observed.retain(store.clone(), owner).await.unwrap();
    assert_eq!(retained.command.prepared.run, request.run.to_string());
    assert_eq!(
        serde_json::to_value(&retained.request).unwrap(),
        serde_json::to_value(&request).unwrap()
    );
    let name = retained.name.clone();
    assert!(name.starts_with("launch-admission-") && name.ends_with(".private"));
    let bytes = retained
        .store
        .filesystem(move |root, uid| read(root, &name, uid, ADMISSION_LIMIT))
        .await
        .unwrap();
    assert!(
        bytes.len() as u64 > LIMIT,
        "exercise the actual admission bound, beyond unrelated TLS originals"
    );
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["schema"], json!(1));
    assert_eq!(
        saved["installation"],
        json!(retained.owner.original().installation)
    );
    assert_eq!(saved["custody_sha256"], json!(retained.owner.custody));
    assert_eq!(saved["originals"], expected);
    assert_eq!(saved["request"], serde_json::to_value(&request).unwrap());
    assert_eq!(saved["eligible"], json!(true));
    assert_eq!(
        saved["authentication"]["caller"]["pod_uid"],
        json!(caller.pod_uid)
    );
    assert_eq!(saved["clock_samples"], json!([0, 0]));
    assert_eq!(saved["bindings"], serde_json::to_value(&binding).unwrap());
    assert_eq!(saved["installed_bindings"]["belongs"], json!(true));
    assert_eq!(retained.sha256, crate::launch_controller::hash(&bytes));
    assert_eq!(entries(&root, "launch-admission-").len(), 1, "staging left");
    assert!(
        store.serving_owner().await.is_err(),
        "a retained admission must still own its installation"
    );
    drop(retained);
    store.serving_owner().await.unwrap();
}

/// New on main (68e53553 S4): a refused admission is kept whole too, marked
/// not eligible, and yields no command, so a refusal names what it saw. An
/// owner whose installation is lost keeps nothing and yields nothing.
#[tokio::test]
async fn a_refused_admission_is_kept_and_yields_no_command() {
    let (request, binding, caller, mut metadata) = admission_fixture();
    Arc::get_mut(&mut metadata).unwrap().credential["principal"] = json!("foreign-principal");
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_err());
    let expected = observed.originals.clone();
    assert!(!expected.as_array().unwrap().is_empty());
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    install(&root, &binding);
    let owner = store.serving_owner().await.unwrap();
    let left = observed.retain(store.clone(), owner.clone()).await.err();
    let kept = admissions(&root);
    assert_eq!(kept.len(), 1, "the refusal kept no admission");
    let name = kept[0].file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(
        left,
        Some(Unretained::Kept(name)),
        "the refusal names its record"
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&kept[0]).unwrap()).unwrap();
    assert_eq!(saved["eligible"], json!(false));
    assert_eq!(saved["originals"], expected);
    assert_eq!(saved["request"], serde_json::to_value(&request).unwrap());

    // The same admitted command, retained by an owner from another
    // installation, is refused before anything is written.
    let (request, binding, caller, metadata) = admission_fixture();
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_ok());
    let (foreign, _) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let foreign = foreign.serving_owner().await.unwrap();
    assert_eq!(
        observed.retain(store, foreign).await.err(),
        Some(Unretained::Nothing)
    );
    assert_eq!(
        admissions(&root).len(),
        1,
        "a foreign owner kept an admission"
    );
}

/// The retained admissions in a protected root, by path: whole records under
/// their final name only, never a staging part.
fn admissions(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    entries(root, "launch-admission-")
        .into_iter()
        .filter(|name| name.ends_with(".private"))
        .map(|name| root.join(name))
        .collect()
}

/// The names in a protected root beginning `prefix`, staging parts included,
/// leaving out the root's own lock, custody and installation files.
fn entries(root: &std::path::Path, prefix: &str) -> Vec<String> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| {
            name.starts_with(prefix) && (name.ends_with(".private") || name.ends_with(".staging"))
        })
        .collect()
}

/// The held installation's own bindings, written where it keeps them
/// (managed-metadata/installation.json, read by scope::FileRecords), so an
/// admission can be proven against them. Returns the bytes written.
fn install(root: &std::path::Path, binding: &crate::launch_installation::Bindings) -> Vec<u8> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let directory = root.join("managed-metadata");
    if !directory.exists() {
        std::fs::create_dir(&directory).unwrap();
    }
    // mode-bits-ok: the broker's private metadata directory, never an executable.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let owner = std::fs::metadata(root).unwrap().uid();
    let bytes = serde_json::to_vec(&json!({"schema":1,"bindings":binding,
        "store_root":root.join("store"),"owner":owner}))
    .unwrap();
    let path = directory.join("installation.json");
    let _ = std::fs::remove_file(&path);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(&bytes)
        .unwrap();
    bytes
}

/// Review 81c4633a F1: a kept admission names the exact bindings it judged,
/// and proves them against the held installation's own, so two admissions
/// that differ only in a binding no predicate reads still differ on disk,
/// and a refusal keeps the binding it was refused under.
#[tokio::test]
async fn a_kept_admission_names_the_installed_bindings_it_judged() {
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    let owner = store.serving_owner().await.unwrap();
    let saved = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap()
    };

    // Same observations, a binary_version no predicate reads: the installed
    // one is admitted, the other is kept, refused, under its own value.
    let (request, installed, caller, metadata) = admission_fixture();
    let installed_bytes = install(&root, &installed);
    let mut other = installed.clone();
    other.binary_version = "a different binary version".into();
    let first = capture_command(
        &request,
        &installed,
        signed(&caller),
        metadata.clone(),
        || 0,
    )
    .await;
    let second = capture_command(&request, &other, signed(&caller), metadata, || 0).await;
    assert!(first.result.is_ok() && second.result.is_ok());
    let retained = first.retain(store.clone(), owner.clone()).await.unwrap();
    let kept = saved(&retained.name);
    assert_eq!(kept["bindings"], serde_json::to_value(&installed).unwrap());
    assert_eq!(
        kept["installed_bindings"],
        json!({"name":"managed-metadata/installation.json",
            "sha256":crate::launch_controller::hash(&installed_bytes),"belongs":true})
    );
    assert_eq!(kept["eligible"], json!(true));
    drop(retained);
    let Err(Unretained::Kept(name)) = second.retain(store.clone(), owner.clone()).await else {
        panic!("bindings the installation does not hold were admitted");
    };
    let refused = saved(&name);
    assert_eq!(refused["bindings"], serde_json::to_value(&other).unwrap());
    assert_eq!(refused["installed_bindings"]["belongs"], json!(false));
    assert_eq!(
        refused["installed_bindings"]["sha256"],
        json!(crate::launch_controller::hash(&installed_bytes))
    );
    assert_eq!(refused["eligible"], json!(false));

    // A binding the credential row disagrees with: refused at capture, and
    // the kept record names the binding it was judged under.
    let (request, mut foreign, caller, metadata) = admission_fixture();
    foreign.principal = "a principal the credential row does not name".into();
    install(&root, &foreign);
    let observed = capture_command(&request, &foreign, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_err());
    let Err(Unretained::Kept(name)) = observed.retain(store.clone(), owner.clone()).await else {
        panic!("a refused admission was not kept");
    };
    let refused = saved(&name);
    assert_eq!(refused["bindings"], serde_json::to_value(&foreign).unwrap());
    assert_eq!(refused["installed_bindings"]["belongs"], json!(true));
    assert_eq!(refused["eligible"], json!(false));

    // No installed bindings to prove against: kept, refused, and saying so.
    std::fs::remove_file(root.join("managed-metadata/installation.json")).unwrap();
    let (request, binding, caller, metadata) = admission_fixture();
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_ok());
    let Err(Unretained::Kept(name)) = observed.retain(store, owner).await else {
        panic!("an admission was proven against no installed bindings");
    };
    let refused = saved(&name);
    assert_eq!(
        refused["installed_bindings"],
        json!({"name":"managed-metadata/installation.json","sha256":null,"belongs":false})
    );
    assert_eq!(refused["eligible"], json!(false));
    assert_eq!(admissions(&root).len(), 4);
}

/// Review 0a90b3ca A2: every word of a launch command is matched to an
/// original. Each of these was admitted: only argv[0], the prompt's hash and
/// the snapshot's hash were compared. The run's registered launch intent and
/// the compiled harness row settle the rest.
#[tokio::test]
async fn a_command_is_admitted_only_as_the_run_registered_it() {
    let (request, binding, caller, metadata) = admission_fixture();
    let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
    assert!(observed.result.is_ok(), "the registered command itself");
    type Change = fn(&mut ipc::Execution);
    let asked: [(&str, Change); 12] = [
        ("an added word", |e| e.argv.push("--any-flag".into())),
        ("a dropped word", |e| {
            e.argv.remove(1);
        }),
        ("another subcommand", |e| {
            e.argv[1] = "any-subcommand".into()
        }),
        ("another model", |e| {
            let at = e.argv.iter().position(|w| w == MODEL).unwrap();
            e.argv[at] = "another-model".into();
        }),
        ("a ten-year bound", |e| {
            e.bound_seconds = 10 * 365 * 24 * 60 * 60
        }),
        ("a longer grace", |e| e.grace_seconds += 1),
        ("snapshot commit", |e| e.snapshot.commit = "1".repeat(40)),
        ("snapshot main", |e| e.snapshot.main = "1".repeat(40)),
        ("snapshot tree", |e| e.snapshot.tree = "1".repeat(40)),
        ("snapshot bytes", |e| e.snapshot.bytes += 1),
        ("snapshot members", |e| {
            e.snapshot.members_sha256 = "1".repeat(64)
        }),
        ("snapshot member bytes", |e| e.snapshot.members_bytes += 1),
    ];
    let mut admitted = Vec::new();
    for (name, change) in asked {
        let (mut request, binding, caller, metadata) = admission_fixture();
        let ipc::Phase::Acquire {
            execution: Some(execution),
            ..
        } = &mut request.phase
        else {
            unreachable!()
        };
        change(execution);
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        if observed.result.is_ok() {
            admitted.push(name.to_string());
        }
    }
    // The other side of each comparison: what the run registered.
    for (key, value) in [
        ("schema", json!(2)),
        ("backend", json!("process")),
        ("status", json!("finished")),
        ("harness", json!("another-harness")),
        ("generation", json!("f".repeat(40))),
        ("actor", json!("another-actor")),
        ("launched_by", json!("another-observer")),
        ("declared_model", json!("another-model")),
        ("snapshot", Value::Null),
        ("prompt_sha256", json!("f".repeat(64))),
        ("bound_seconds", json!(1)),
        ("grace_seconds", Value::Null),
    ] {
        let (request, binding, caller, mut metadata) = admission_fixture();
        let run = &mut Arc::get_mut(&mut metadata).unwrap().run;
        run["metadata"]["cluster_launch_intent"][key] = value;
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        if observed.result.is_ok() {
            admitted.push(format!("intent {key}"));
        }
    }
    for key in ["effort", "profile", "cluster_launch_intent"] {
        for value in [Value::Null, json!("another")] {
            let (request, binding, caller, mut metadata) = admission_fixture();
            let run = &mut Arc::get_mut(&mut metadata).unwrap().run;
            run["metadata"][key] = value.clone();
            let observed =
                capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
            if observed.result.is_ok() {
                admitted.push(format!("run {key} {value}"));
            }
        }
    }
    assert_eq!(admitted, Vec::<String>::new(), "admitted unregistered");
}

/// Review 0a90b3ca A3: a second dev-session Pod, running, with its own valid
/// signed name and uid (boss-dev-standby is one), was admitted for a run
/// another Pod launched. The run names the Pod that launched it, and a run
/// that names none admits nobody.
#[tokio::test]
async fn a_run_is_launched_only_from_the_pod_registered_on_it() {
    let (request, binding, _, mut metadata) = admission_fixture();
    let second = ipc::Caller {
        pod_name: Some("second-controller".into()),
        pod_uid: uuid::Uuid::from_u128(9),
        service_account_uid: uuid::Uuid::from_u128(2),
        expires_at: 60,
    };
    let source = Arc::get_mut(&mut metadata).unwrap();
    let mut pod = source.objects[0].2.clone();
    pod["metadata"]["name"] = json!("second-controller");
    pod["metadata"]["uid"] = json!(second.pod_uid);
    source
        .objects
        .push((Resource::Pod, "second-controller".into(), pod));
    let observed = capture_command(&request, &binding, signed(&second), metadata, || 0).await;
    assert!(observed.result.is_err(), "another Pod launched this run");

    for (what, controller) in [
        ("no controller", Value::Null),
        (
            "the name of a recreated Pod",
            json!({"pod_name":"controller","pod_uid":uuid::Uuid::from_u128(9)}),
        ),
        (
            "another name for the uid",
            json!({"pod_name":"second-controller","pod_uid":uuid::Uuid::from_u128(1)}),
        ),
    ] {
        let (request, binding, caller, mut metadata) = admission_fixture();
        let run = &mut Arc::get_mut(&mut metadata).unwrap().run;
        run["metadata"]["cluster_launch_intent"]["controller"] = controller;
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        assert!(observed.result.is_err(), "{what}");
    }
}

/// Review f08fc664 A1: an installation.json that `FileRecords` refuses as
/// foreign proves no bindings here either, though its bindings are the ones
/// judged.
#[tokio::test]
async fn an_installation_the_record_reader_refuses_proves_no_admission() {
    for (what, key, value) in [
        ("a foreign owner", "owner", json!(u32::MAX)),
        ("a relative store root", "store_root", json!("store")),
        (
            "a store root that climbs",
            "store_root",
            json!("/broker/../store"),
        ),
        ("an unknown field", "unknown", json!(true)),
    ] {
        let (store, root) =
            crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
        let store = Arc::new(store);
        let owner = store.serving_owner().await.unwrap();
        let (request, binding, caller, metadata) = admission_fixture();
        let mut installation: Value = serde_json::from_slice(&install(&root, &binding)).unwrap();
        installation[key] = value;
        std::fs::write(
            root.join("managed-metadata/installation.json"),
            serde_json::to_vec(&installation).unwrap(),
        )
        .unwrap();
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        assert!(observed.result.is_ok(), "{what}");
        let Err(Unretained::Kept(name)) = observed.retain(store, owner).await else {
            panic!("{what} proved an admission");
        };
        let kept: Value = serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap();
        assert_eq!(
            kept["installed_bindings"]["belongs"],
            json!(false),
            "{what}"
        );
        assert_eq!(kept["eligible"], json!(false), "{what}");
    }
}

/// Review 0a90b3ca A1: the admission takes its bindings from the installation
/// it holds. No caller hands them in, an installation that declares none the
/// record reader accepts admits nothing, and one that moves while the command
/// is judged is caught by the read under the operation lock.
#[tokio::test]
async fn an_admission_reads_its_bindings_from_the_installation_it_holds() {
    /// Replaces installation.json as the admission reads the caller's Pod.
    struct Moving {
        base: Arc<Metadata>,
        root: std::path::PathBuf,
        next: crate::launch_installation::Bindings,
    }
    #[async_trait]
    impl crate::launch_metadata::Metadata for Moving {
        async fn run(&self, id: uuid::Uuid) -> Result<Value, CacheError> {
            self.base.run(id).await
        }
        async fn credential(&self, id: &str) -> Result<Value, CacheError> {
            self.base.credential(id).await
        }
        async fn native(&self, resource: Resource, name: &str) -> Result<Value, CacheError> {
            install(&self.root, &self.next);
            self.base.native(resource, name).await
        }
    }
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    let owner = store.serving_owner().await.unwrap();
    let (request, binding, caller, metadata) = admission_fixture();
    let admit = |metadata: Arc<dyn crate::launch_metadata::Metadata>| {
        admit_command(
            &request,
            signed(&caller),
            metadata,
            || 0,
            store.clone(),
            owner.clone(),
        )
    };

    // Nothing installed yet: nothing to judge against, nothing kept.
    assert_eq!(
        admit(metadata.clone()).await.err(),
        Some(Unretained::Nothing)
    );
    assert!(admissions(&root).is_empty());

    install(&root, &binding);
    let retained = admit(metadata.clone()).await.unwrap();
    assert_eq!(retained.command.bindings, binding);
    drop(retained);

    // Another installed generation: the run registered this one.
    let mut other = binding.clone();
    other.generation = "f".repeat(40);
    install(&root, &other);
    let Err(Unretained::Kept(name)) = admit(metadata.clone()).await else {
        panic!("a generation the run did not register was admitted");
    };
    let kept: Value = serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap();
    assert_eq!(kept["bindings"], serde_json::to_value(&other).unwrap());
    assert_eq!(kept["installed_bindings"]["belongs"], json!(true));

    // Replaced between the read and the retention, by a binding no predicate
    // reads: kept under what was judged, and refused.
    install(&root, &binding);
    let mut next = binding.clone();
    next.binary_version = "installed while it was judged".into();
    let moving = Arc::new(Moving {
        base: metadata,
        root: root.clone(),
        next,
    });
    let Err(Unretained::Kept(name)) = admit(moving).await else {
        panic!("an installation replaced under the admission was admitted");
    };
    let kept: Value = serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap();
    assert_eq!(kept["bindings"], serde_json::to_value(&binding).unwrap());
    assert_eq!(kept["installed_bindings"]["belongs"], json!(false));
    assert_eq!(kept["eligible"], json!(false));
}

/// 68e53553 S4: a kept admission holds the proof that its caller was signed
/// for, refused or not, and the command is handed on beside the same proof.
/// Before, it held four caller fields that anything could have written.
#[tokio::test]
async fn a_kept_admission_carries_the_proof_of_its_signed_caller() {
    let (store, root) =
        crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
    let store = Arc::new(store);
    let owner = store.serving_owner().await.unwrap();
    let (request, binding, caller, metadata) = admission_fixture();
    install(&root, &binding);
    let expected = json!({"pod_name":"controller","pod_uid":caller.pod_uid,
        "service_account_uid":caller.service_account_uid,"expires_at":caller.expires_at});
    let (proof, token) = signed_with_token(&caller);
    let retained = admit_command(
        &request,
        proof,
        metadata.clone(),
        || 0,
        store.clone(),
        owner.clone(),
    )
    .await
    .unwrap();
    let kept = |name: &str, token: &str| {
        let bytes = std::fs::read(root.join(name)).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        for part in token.split('.') {
            assert!(!text.contains(part), "a kept admission holds the token");
        }
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let admitted = kept(&retained.name, &token);
    assert_eq!(admitted["authentication"]["caller"], expected);
    assert_eq!(
        admitted["authentication"]["workload_token_sha256"],
        json!(crate::launch_controller::hash(token.as_bytes()))
    );
    assert_eq!(
        &admitted["authentication"],
        retained.authentication.original(),
        "the command is handed on beside another proof than the kept one"
    );
    assert!(
        admitted.get("caller").is_none(),
        "the caller is written twice"
    );
    drop(retained);

    // Signed for, and refused by what is registered: a signature is not
    // permission, and the refusal still names whose it was.
    let mut foreign = metadata;
    Arc::get_mut(&mut foreign).unwrap().run["status"] = json!("closed");
    let (proof, token) = signed_with_token(&caller);
    let original = proof.original().clone();
    let Err(Unretained::Kept(name)) =
        admit_command(&request, proof, foreign, || 0, store, owner).await
    else {
        panic!("a signature admitted a closed run");
    };
    let refused = kept(&name, &token);
    assert_eq!(refused["authentication"], original);
    assert_eq!(
        original["workload_token_sha256"],
        json!(crate::launch_controller::hash(token.as_bytes()))
    );
    assert_eq!(refused["eligible"], json!(false));
}

/// Review f08fc664 A3: a retention that stops part way says what it left.
/// Reporting a staging residue as `Nothing` failed no test.
#[tokio::test]
async fn a_retention_that_stops_part_way_names_what_it_left() {
    type Publish = fn(&custody::ProtectedRoot, &str, &str, &[u8], u32) -> Result<(), Unpublished>;
    #[derive(Debug, PartialEq)]
    enum Left {
        Nothing,
        Staging,
        Unconfirmed,
    }
    let stages: [(&str, Publish, Left); 5] = [
        (
            "refused before the staging name",
            |_, _, _, _, _| Err(Unpublished::Nothing),
            Left::Nothing,
        ),
        (
            "a write that failed after a prefix",
            |root, staging, name, bytes, uid| {
                publish_new_with(root, staging, name, bytes, uid, |file, bytes| {
                    file.write_all(&bytes[..7])?;
                    Err(std::io::Error::other("injected after a prefix"))
                })
            },
            Left::Staging,
        ),
        (
            "a directory sync that failed after the rename",
            |root, staging, name, bytes, uid| {
                publish_new(root, staging, name, bytes, uid)?;
                Err(Unpublished::Unconfirmed)
            },
            Left::Unconfirmed,
        ),
        (
            "a record that does not read back",
            |root, staging, name, bytes, uid| publish_new(root, staging, name, &bytes[..7], uid),
            Left::Unconfirmed,
        ),
        (
            "an installation lost after the record was kept",
            |root, staging, name, bytes, uid| {
                publish_new(root, staging, name, bytes, uid)?;
                rustix::fs::unlinkat(
                    &**root,
                    "installation-serving.lock",
                    rustix::fs::AtFlags::empty(),
                )
                .unwrap();
                Ok(())
            },
            Left::Unconfirmed,
        ),
    ];
    for (what, publish, left) in stages {
        let (store, root) =
            crate::handlers::managed_collector_tls::tests::launch_admission_fixture().await;
        let store = Arc::new(store);
        let owner = store.serving_owner().await.unwrap();
        let (request, binding, caller, metadata) = admission_fixture();
        install(&root, &binding);
        let observed = capture_command(&request, &binding, signed(&caller), metadata, || 0).await;
        assert!(observed.result.is_ok(), "{what}");
        let refusal = observed
            .retain_with(store, owner, publish)
            .await
            .err()
            .unwrap_or_else(|| panic!("{what} handed on a command"));
        let (answered, named) = match refusal {
            Unretained::Nothing => (Left::Nothing, vec![]),
            Unretained::Staging(name) => (Left::Staging, vec![name]),
            Unretained::Unconfirmed(name) => (Left::Unconfirmed, vec![name]),
            Unretained::Kept(name) | Unretained::AnotherGroup(name) => {
                panic!("{what} was confirmed as {name}")
            }
        };
        assert_eq!(answered, left, "{what}");
        // The name answered is the one file on disk, and no other is left.
        assert_eq!(entries(&root, "launch-admission-"), named, "{what}");
    }
}

#[cfg(test)]
#[path = "tests/acknowledge.rs"]
mod acknowledge;
#[cfg(test)]
#[path = "tests/broker.rs"]
mod broker;
#[cfg(test)]
#[path = "tests/collection_file.rs"]
mod collection_file;
#[cfg(test)]
#[path = "tests/publication.rs"]
mod publication;
#[cfg(test)]
#[path = "tests/publish.rs"]
mod publish;
#[cfg(test)]
#[path = "tests/records.rs"]
mod records;
#[cfg(test)]
#[path = "tests/recover.rs"]
mod recover;
#[cfg(test)]
#[path = "tests/reservation.rs"]
mod reservation;
#[cfg(test)]
#[path = "tests/run_file.rs"]
mod run_file;
#[cfg(test)]
#[path = "tests/running.rs"]
mod running;
