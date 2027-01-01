//! Nothing a factory seat's pod holds, and no identity in the seats'
//! namespace, can write that pod's annotations or status (backlog
//! 7bfa8db1, next_action step 4; designs a9365399 and b1a57de0).
//!
//! WHY. The annotations say whose root a seat pod is and the status says
//! whether it stopped, and an agent's owner is released on that word. So
//! the executor in the pod must be unable to write either, by its own
//! identity or by one it can borrow. `bind_factory_pod` refuses a pod that
//! carries an API token, a Secret or volume nobody reviewed, a share of its
//! node or a container confined less than the template's, and its own tests
//! hold that. Three facts are outside what one manifest shows, and this
//! holds them:
//!   * the template a launcher will bind
//!     (infra/cluster/factory-seat-pod.yaml) is one it accepts, gives the
//!     seat the Secrets the dev container's doors already read, and starts
//!     nothing until a launcher names the seat;
//!   * what fills each of those Secrets is a forge or estate token, never a
//!     cluster credential. The broker is declared to fill all three. A
//!     person filled `forge-read` before that, so it is mounted by the one
//!     key the broker writes;
//!   * who may write a pod in boss-dev, name by name. The dev session may
//!     create Jobs there, and a Job runs as ANY ServiceAccount of the
//!     namespace, so the list covers every one of them and not only the
//!     seat's own.
//!
//! And one fact about what it reads (design a58f8eab Q3): of the volume the
//! seats work on, the pod is given the code, the worktrees, the tools and
//! its own agent's login, and never the SSH folders or another's login.
//!
//! tree-wide pin — it reads the rendered estate, the dispatcher rules and
//! infra/dev, which no changed-file map attributes to this crate, so every
//! scoped gate runs it (`tree_wide_pins` in infra/gate.sh).

use std::collections::{BTreeMap, BTreeSet};

use boss_jobs::root_invocation::RootBinding;
use boss_jobs::root_invocation::observer::factory_pod::launch::{
    FACTORY_EXECUTOR_CONTAINER, FACTORY_LOOP_ADAPTER, FACTORY_SEAT_CLAIM, FACTORY_SEAT_FOLDERS,
    FACTORY_SEAT_LABEL, FACTORY_SEAT_SECRETS, FactoryPodRefusal, SeatLogin, bind_factory_pod,
};
use boss_testing::rbac::{self, Estate, Reach, credential_reach, reach};
use boss_testing::{dispatcher_rules_dir, repo_root, scratch_dir};
use serde_json::Value;

const TEMPLATE: &str = "infra/cluster/factory-seat-pod.yaml";
const DEV_POD: &str = "infra/cluster/manifests/boss-dev.yaml";
const SEATS: &str = "boss-dev";

fn documents(path: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(repo_root().join(path))
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    yaml_serde::Deserializer::from_str(&text)
        .map(|doc| serde::Deserialize::deserialize(doc).unwrap_or_else(|e| panic!("{path}: {e}")))
        .collect()
}

fn template() -> Value {
    let mut docs = documents(TEMPLATE);
    assert_eq!(docs.len(), 1, "{TEMPLATE} is one Pod");
    docs.remove(0)
}

/// Agent to login home, of every harness the tree declares: a new agent is
/// in this list by declaring one.
fn declared_logins() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(repo_root().join("infra/platform/harnesses")).expect("harnesses")
    {
        let path = entry.expect("an entry").path();
        if path.extension().is_none_or(|x| x != "toml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("a harness");
        let file: toml::Value =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let word = |v: &toml::Value| v.as_str().expect("a word").to_string();
        out.push((
            word(&file["actor"]),
            word(&file["transcript"]["home_default"]),
        ));
    }
    out.sort();
    out
}

fn bind(pod: &Value, actor: &str) -> Result<Value, FactoryPodRefusal> {
    let declared = declared_logins();
    let logins: Vec<SeatLogin<'_>> = declared
        .iter()
        .map(|(actor, home)| SeatLogin { actor, home })
        .collect();
    bind_factory_pod(pod, &binding(actor), &logins)
}

fn binding(actor: &str) -> RootBinding {
    serde_json::from_value(serde_json::json!({
        "actor": actor,
        "work_session": "00000000-0000-0000-0000-000000000001",
        "invocation": "00000000-0000-0000-0000-000000000002",
        "adapter": FACTORY_LOOP_ADAPTER,
    }))
    .expect("a root binding")
}

fn container<'a>(spec: &'a Value, name: &str) -> &'a Value {
    spec["containers"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["name"] == name))
        .unwrap_or_else(|| panic!("a container named {name}"))
}

/// Secret name to the directory `container` mounts it at.
fn secret_mounts(spec: &Value, container: &Value) -> BTreeMap<String, String> {
    let mounts = container["volumeMounts"].as_array().expect("volumeMounts");
    spec["volumes"]
        .as_array()
        .expect("volumes")
        .iter()
        .filter_map(|v| Some((v["secret"]["secretName"].as_str()?, v["name"].as_str()?)))
        .filter_map(|(secret, volume)| {
            let at = mounts.iter().find(|m| m["name"] == volume)?;
            Some((secret.to_string(), at["mountPath"].as_str()?.to_string()))
        })
        .collect()
}

#[test]
fn the_template_is_a_seat_pod_the_launcher_can_bind_and_the_converge_never_applies() {
    let pod = bind(&template(), "agent-codex").expect("the template binds");
    assert_eq!(pod["metadata"]["namespace"], SEATS);
    let file = rbac::estate()
        .files
        .iter()
        .find(|f| f.label == TEMPLATE)
        .expect("the estate reads the template");
    assert_eq!(
        file.instance, None,
        "the converge renders {TEMPLATE} into no namespace"
    );

    // Nor does a converged manifest under another name declare one, as a
    // copy of the template would.
    assert!(converged_seats(rbac::estate()).is_empty());
    let copied = rbac::estate().with_file("boss", "another-name.yaml", &file.text);
    assert_eq!(converged_seats(&copied), ["boss/another-name.yaml"]);
}

/// Every file the converge renders that declares a seat's pod, alone or as a
/// workload's template: by the template's purpose, the launcher's label or a
/// seat pod's name.
fn converged_seats(estate: &Estate) -> Vec<String> {
    let mut out = Vec::new();
    for file in estate.files.iter().filter(|f| f.instance.is_some()) {
        let objects = rbac::read_stream(&file.label, &file.text).unwrap_or_else(|e| panic!("{e}"));
        let is_seat = |(key, node): (&str, &rbac::Node)| match key {
            "boss.dev/purpose" => node.str() == Some("factory-seat"),
            "name" => node.str().is_some_and(|n| n.starts_with("factory-seat-")),
            _ => key == FACTORY_SEAT_LABEL,
        };
        if objects
            .iter()
            .any(|o| o.root.walk().into_iter().any(is_seat))
        {
            out.push(file.label.clone());
        }
    }
    out
}

/// The seat reads each Secret where the doors it runs already look, and the
/// image is the one its CLIs run in today: both facts live in boss-dev.yaml
/// too (CLAUDE.md §9a).
#[test]
fn the_seat_is_given_the_dev_containers_door_secrets_at_the_same_paths() {
    let seat = template();
    let executor = container(&seat["spec"], FACTORY_EXECUTOR_CONTAINER);
    let given = secret_mounts(&seat["spec"], executor);
    assert_eq!(
        given.keys().map(String::as_str).collect::<Vec<_>>(),
        FACTORY_SEAT_SECRETS,
        "every reviewed Secret, and each mounted"
    );
    let dev = documents(DEV_POD)
        .into_iter()
        .find(|d| d["kind"] == "Deployment" && d["metadata"]["name"] == "boss-dev")
        .expect("the dev pod");
    let dev = &dev["spec"]["template"]["spec"];
    let session = container(dev, "dev");
    let sessions = secret_mounts(dev, session);
    for (secret, path) in &given {
        assert_eq!(sessions.get(secret), Some(path), "{secret}");
    }
    assert_eq!(executor["image"], session["image"]);
}

/// Every mount of the seats' volume in any container of `pod`.
fn seat_volume_mounts(pod: &Value) -> Vec<Value> {
    let spec = &pod["spec"];
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let names: Vec<Value> = list(&spec["volumes"])
        .into_iter()
        .filter(|v| v["persistentVolumeClaim"]["claimName"] == FACTORY_SEAT_CLAIM)
        .map(|v| v["name"].clone())
        .collect();
    ["containers", "initContainers"]
        .iter()
        .flat_map(|containers| list(&spec[*containers]))
        .flat_map(|container| list(&container["volumeMounts"]))
        .filter(|mount| names.contains(&mount["name"]))
        .collect()
}

/// The SSH folders, the other places on the volume that hold a login or a
/// placed token, and the login of every agent but `actor`.
fn forbidden_to(actor: &str) -> Vec<String> {
    let others = declared_logins()
        .into_iter()
        .filter(|(agent, _)| agent != actor)
        .map(|(_, home)| format!("home/{home}"));
    [
        ".ssh",
        "ssh",
        "home/.ssh",
        "home/.config",
        "home/.boss-train",
        "home/.kube",
        "home/.gemini",
        "home/.claude.json",
    ]
    .map(str::to_string)
    .into_iter()
    .chain(others)
    .collect()
}

/// Which forbidden folders `pod` opens: itself, one above it or one inside.
fn opened(pod: &Value, actor: &str) -> Vec<String> {
    let parts = |path: &str| -> Vec<String> {
        let words = path.split('/').filter(|w| !w.is_empty() && *w != ".");
        words.map(str::to_string).collect()
    };
    let given: Vec<Vec<String>> = seat_volume_mounts(pod)
        .iter()
        .map(|m| parts(m["subPath"].as_str().unwrap_or("")))
        .collect();
    let mut out = forbidden_to(actor);
    out.retain(|folder| {
        let folder = parts(folder);
        given
            .iter()
            .any(|g| folder.starts_with(g) || g.starts_with(&folder))
    });
    out
}

#[test]
fn a_seat_reaches_the_reviewed_folders_and_its_own_login_alone() {
    let folder = |folder: &str, writable: bool| {
        serde_json::json!({
            "name": "work",
            "mountPath": format!("/work/{folder}"),
            "subPath": folder,
            "readOnly": !writable,
        })
    };
    let shared = FACTORY_SEAT_FOLDERS.map(|(name, writable)| folder(name, writable));
    assert_eq!(seat_volume_mounts(&template()), shared, "{TEMPLATE}");

    let logins = declared_logins();
    assert!(!logins.is_empty(), "no harness declares a login");
    for (actor, home) in &logins {
        let pod = bind(&template(), actor).unwrap_or_else(|e| panic!("{actor}: {e}"));
        let mut want = shared.to_vec();
        want.push(folder(&format!("home/{home}"), true));
        assert_eq!(seat_volume_mounts(&pod), want, "{actor}");
        assert_eq!(opened(&pod, actor), [""; 0], "{actor}");
    }
    assert_eq!(
        bind(&template(), "agent-with-no-harness"),
        Err(FactoryPodRefusal::NoLoginHome)
    );
    // The SSH folders are the ones the dev pod keeps on that volume.
    let dev = std::fs::read_to_string(repo_root().join(DEV_POD)).expect("the dev pod");
    for kept in ["/work/ssh/sshd_config", "/work/.ssh/"] {
        assert!(dev.contains(kept), "{DEV_POD} no longer keeps {kept}");
    }
}

/// The whole volume, a parent of a forbidden folder, the folder or
/// something in it: each is seen here and refused at the launch.
#[test]
fn a_mount_that_would_open_a_login_or_an_ssh_folder_is_seen_and_refused() {
    let with = |sub_path: Option<&str>| {
        let mut pod = template();
        let mut mount = serde_json::json!({
            "name": "work",
            "mountPath": format!("/work/{}", sub_path.unwrap_or("")),
            "readOnly": true,
        });
        if let Some(folder) = sub_path {
            mount["subPath"] = folder.into();
        }
        let mounts = pod["spec"]["containers"][0]["volumeMounts"].as_array_mut();
        mounts.expect("volumeMounts").push(mount);
        pod
    };
    let seat = "agent-codex";
    let forbidden = forbidden_to(seat);
    for whole in [None, Some(""), Some(".")] {
        assert_eq!(opened(&with(whole), seat), forbidden, "{whole:?}");
        let refused = bind(&with(whole), seat);
        assert_eq!(refused, Err(FactoryPodRefusal::UnreviewedFolder));
    }
    let in_home: Vec<&String> = forbidden
        .iter()
        .filter(|f| f.starts_with("home/"))
        .collect();
    assert_eq!(
        opened(&with(Some("home")), seat).iter().collect::<Vec<_>>(),
        in_home
    );
    assert!(bind(&with(Some("home")), seat).is_err());
    for folder in &forbidden {
        for reached in [folder.clone(), format!("{folder}/inside")] {
            let pod = with(Some(&reached));
            assert_eq!(
                opened(&pod, seat),
                std::slice::from_ref(folder),
                "{reached}"
            );
            let refused = bind(&pod, seat);
            assert_eq!(
                refused,
                Err(FactoryPodRefusal::UnreviewedFolder),
                "{reached}"
            );
        }
    }
}

/// The unbound template refuses before a roster read, even when the
/// published list is unavailable.
#[test]
fn the_template_starts_no_seat_until_a_launcher_names_one() {
    let seat = template();
    let executor = container(&seat["spec"], FACTORY_EXECUTOR_CONTAINER);
    let command: Vec<&str> = executor["command"]
        .as_array()
        .expect("command")
        .iter()
        .chain(executor["args"].as_array().expect("args"))
        .map(|word| word.as_str().expect("a word"))
        .collect();
    let [program, seat_name] = command.as_slice() else {
        panic!("the loop and one seat: {command:?}");
    };
    let script = program
        .strip_prefix("/work/boss/")
        .expect("a script of the checkout");
    let work = scratch_dir("factory-seat-pod");
    boss_testing::write_exec(&work.join("boss"), "#!/bin/bash\nexit 1\n");
    let path = format!("{}:/usr/bin:/bin", work.display());
    let run = std::process::Command::new("timeout")
        .args(["-k", "1", "10", "bash"])
        .arg(repo_root().join(script))
        .arg(seat_name)
        .env("PATH", path)
        .env("HOME", work)
        .env_remove("FACTORY_SEATS")
        .env("FACTORY_CLI", "/bin/false")
        .output()
        .expect("bash runs the loop");
    let said = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(64), "{said}");
    assert!(said.contains("nothing is run"), "{said}");
}

/// `(Secret, handler)` of every dispatcher rule that writes one of the
/// seat's Secrets into the seats' namespace.
fn rule_writers() -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for entry in std::fs::read_dir(dispatcher_rules_dir()).expect("the rules") {
        let path = entry.expect("an entry").path();
        if path.extension().is_none_or(|x| x != "toml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("a rule");
        let file: toml::Value =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for rule in file["rule"].as_array().expect("rules") {
            for step in rule
                .get("do")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
            {
                let arg = |key: &str| {
                    step.get("args")
                        .and_then(|a| a.get(key))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim_matches('"')
                        .to_string()
                };
                let here = arg("secret_namespace") == SEATS
                    || arg("also_in_namespaces")
                        .split(',')
                        .any(|ns| ns.trim() == SEATS);
                let name = arg("secret_name");
                if here && FACTORY_SEAT_SECRETS.contains(&name.as_str()) {
                    let handler = step["handler"].as_str().expect("a handler");
                    out.insert((name, handler.to_string()));
                }
            }
        }
    }
    out
}

/// A Secret's contents are in no manifest, so what is held is who fills
/// each one: the broker, through the forge's issuer for the two forge tokens
/// and the estate's own for the machine token. `forge-read` joined them with
/// rule broker-rotates-the-forge-read-token (design 6061e46a, car 20148803),
/// whose handler stores a token of one forge user, boss-reader, scoped
/// read:repository: the cluster's API does not know it. Until that rule's
/// first rotation the value is the one a person placed, and a rotation
/// replaces the `token` key alone, so it is mounted by that key and nothing
/// else in it reaches the seat.
#[test]
fn what_fills_a_seats_secrets_is_never_a_cluster_credential() {
    let want: BTreeSet<(String, String)> = [
        ("boss-dev-forge-token", "credential.rotate.forgejo"),
        ("boss-machine-token", "credential.rotate.self-issued"),
        ("forge-read", "credential.rotate.forgejo"),
    ]
    .map(|(secret, handler)| (secret.into(), handler.into()))
    .into();
    assert_eq!(rule_writers(), want);

    let seat = template();
    let read_token = seat["spec"]["volumes"]
        .as_array()
        .expect("volumes")
        .iter()
        .find(|v| v["secret"]["secretName"] == "forge-read")
        .expect("the read token's volume");
    assert_eq!(
        read_token["secret"]["items"],
        serde_json::json!([{"key": "token", "path": "token"}])
    );

    // And the tree declares none of them as a ServiceAccount's token.
    for o in rbac::estate().objects().expect("the estate") {
        if o.kind == "Secret" && FACTORY_SEAT_SECRETS.contains(&o.name.as_str()) {
            let kind = o.root.get("type").and_then(rbac::Node::str);
            assert_ne!(
                kind,
                Some("kubernetes.io/service-account-token"),
                "{}",
                o.label()
            );
        }
    }
}

/// Every grant in force in the seats' namespace that could write a pod, or
/// become an identity that can: `who: what`, over every subject of every
/// binding. A role no manifest declares cannot be read, so it is listed.
fn reaches_past_a_seat(estate: &Estate) -> BTreeSet<String> {
    let objects = estate.objects().unwrap_or_else(|e| panic!("{e}"));
    let mut out = BTreeSet::new();
    for binding in &objects {
        let here = match binding.kind.as_str() {
            "ClusterRoleBinding" => true,
            "RoleBinding" => binding.namespace.as_deref() == Some(SEATS),
            _ => false,
        };
        if !here {
            continue;
        }
        let role = binding.role_ref().unwrap_or_else(|e| panic!("{e}"));
        let mut what = BTreeSet::new();
        let mut declared = false;
        for o in objects.iter().filter(|o| {
            o.kind == role.kind
                && o.name == role.name
                && (o.kind == "ClusterRole" || o.namespace == binding.namespace)
        }) {
            declared = true;
            for rule in o.rules().unwrap_or_else(|e| panic!("{e}")) {
                for reached in credential_reach(&rule) {
                    let resource = reached.split(" (").next().unwrap_or(&reached).to_string();
                    what.insert(if resource == "secrets" {
                        format!("secrets {:?}", rule.resource_names)
                    } else {
                        resource
                    });
                }
            }
        }
        if !declared {
            what.insert(format!("{} {}, declared nowhere", role.kind, role.name));
        }
        for subject in binding.subjects().unwrap_or_else(|e| panic!("{e}")) {
            let who = match reach(&subject, binding.namespace.as_deref()) {
                Reach::Account { namespace, name } => format!("{namespace}/{name}"),
                _ => format!("{} {}", subject.kind, subject.name),
            };
            out.extend(what.iter().map(|w| format!("{who}: {w}")));
        }
    }
    out
}

/// None of these writes a pod that already exists. A Job starts other pods,
/// which no launch record names; an exec ends or enters a seat's process
/// and leaves its pod's metadata and status to the API server; the broker,
/// which is `boss/boss`, fills the seat's three Secrets, each `get` and
/// `patch` on that one name, and a Secret is not a pod. A launcher's own
/// grant on pods joins this list, as `boss/<its account>: pods`, in the car
/// that adds it.
#[test]
fn nobody_in_the_seats_namespace_can_write_a_pods_annotations_or_status() {
    let want: BTreeSet<String> = [
        "boss-dev/boss-conductor: batch/jobs",
        "boss-dev/dev-session: batch/jobs",
        "boss-dev/dev-session: pods/exec",
        "boss-dev/dev-session: secrets [\"boss-dev-forge-token\"]",
        "boss/boss: secrets [\"boss-dev-forge-token\"]",
        "boss/boss: secrets [\"boss-machine-token\"]",
        "boss/boss: secrets [\"forge-read\"]",
    ]
    .map(str::to_string)
    .into();
    assert_eq!(reaches_past_a_seat(rbac::estate()), want);
}

#[test]
fn a_grant_that_could_write_a_seats_pod_is_seen() {
    let estate = rbac::estate();
    let before = reaches_past_a_seat(estate);
    let granted = |kind: &str, subject: &str, resource: &str, verb: &str| {
        let (role, space) = if kind == "RoleBinding" {
            ("Role", "  namespace: boss-dev\n")
        } else {
            ("ClusterRole", "")
        };
        let text = format!(
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: {role}\nmetadata:\n  name: widened\n\
             {space}rules:\n  - apiGroups: [\"\"]\n    resources: [{resource}]\n    verbs: \
             [{verb}]\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: {kind}\nmetadata:\n  \
             name: widened\n{space}roleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: \
             {role}\n  name: widened\nsubjects:\n  - {subject}\n"
        );
        let after = reaches_past_a_seat(&estate.with_file("boss", "widened.yaml", &text));
        after.difference(&before).cloned().collect::<Vec<_>>()
    };
    let seat = "{kind: ServiceAccount, name: default, namespace: boss-dev}";
    for (resource, verb) in [
        ("pods", "patch"),
        ("pods/status", "update"),
        ("pods/ephemeralcontainers", "patch"),
        ("nodes/proxy", "get"),
        ("serviceaccounts/token", "create"),
    ] {
        for kind in ["RoleBinding", "ClusterRoleBinding"] {
            assert_eq!(
                granted(kind, seat, resource, verb),
                [format!("boss-dev/default: {resource}")],
                "{kind} {verb}"
            );
        }
    }
    let everyone = "{kind: Group, name: \"system:serviceaccounts:boss-dev\", apiGroup: \
                    rbac.authorization.k8s.io}";
    assert_eq!(
        granted("RoleBinding", everyone, "pods", "update"),
        ["Group system:serviceaccounts:boss-dev: pods"]
    );
    // The control: a read adds nothing.
    assert!(granted("RoleBinding", seat, "pods", "get").is_empty());
}
