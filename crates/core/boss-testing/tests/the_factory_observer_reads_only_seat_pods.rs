//! The factory observer's pod reads one kind of thing, seat pods, and holds
//! one credential, its own (backlog 7bfa8db1, next_action step 3; designs
//! 89530c55 and 38d4db5b Q1).
//!
//! WHY. The observer attests whether a root executor is running or has
//! stopped, and an executor's owner is released on that word. So the
//! observer must be able to read what it attests and nothing an executor
//! could use to speak for it: it holds no estate machine token (every
//! agent door holds that), no Secret but the observer credential, no
//! write anywhere, and no read beyond one named pod in the seats'
//! namespace. Each of those is a line of
//! infra/cluster/manifests/boss-factory-observer.yaml that a later edit
//! could widen in a diff that reads as housekeeping; this holds them.
//!
//! WHAT IS READ. `rbac::estate()` — what the converge applies, in every
//! namespace it applies it, plus every other manifest under `infra/` — so a
//! grant to the observer's account added in ANY file is seen. And three
//! facts that live twice: the binary the pod runs against the `[[bin]]`
//! boss-jobs declares, the credential directory against the jobs API
//! door's default, and the converge's image patch against the
//! Deployment's name and container (CLAUDE.md §9a).
//!
//! tree-wide pin — it reads the rendered estate and infra/forge, which no
//! changed-file map attributes to this crate, so every scoped gate runs it
//! (`tree_wide_pins` in infra/gate.sh).

use boss_testing::rbac::{self, Estate, Node, Object, Value, reach, yaml_bool};
use boss_testing::repo_root;

const NS: &str = "boss";
const ACCOUNT: &str = "factory-observer";
const DEPLOYMENT: &str = "factory-observer";
const CONTAINER: &str = "observer";
const SEATS: &str = "boss-dev";
const ROLE: &str = "factory-observer-reads-seat-pods";
const CREDENTIAL_SECRET: &str = "lifecycle-observer-credential";
const MACHINE_TOKEN_SECRET: &str = "boss-machine-token";
const BINARY: &str = "boss-factory-observer";
const LABEL: &str = "boss/boss-factory-observer.yaml";

fn items<'a>(node: &'a Node, key: &str) -> Vec<&'a Node> {
    match node.get(key).map(|n| &n.value) {
        Some(Value::Seq(items)) => items.iter().collect(),
        _ => Vec::new(),
    }
}

fn text<'a>(node: &'a Node, key: &str) -> &'a str {
    node.get(key).and_then(Node::str).unwrap_or("")
}

/// Does `binding` grant anything to the observer's account?
fn reaches_the_observer(binding: &Object) -> Result<bool, String> {
    Ok(binding
        .subjects()?
        .iter()
        .any(|s| reach(s, binding.namespace.as_deref()).includes(Some(NS), ACCOUNT)))
}

fn findings(estate: &Estate) -> Vec<String> {
    let objects = match estate.objects() {
        Ok(objects) => objects,
        Err(e) => return vec![e],
    };
    let mut out = Vec::new();

    // The account: its own, with no token mounted by default.
    let accounts: Vec<&Object> = objects
        .iter()
        .filter(|o| {
            o.kind == "ServiceAccount" && o.name == ACCOUNT && o.namespace.as_deref() == Some(NS)
        })
        .collect();
    match accounts.as_slice() {
        [sa] => {
            if sa
                .root
                .get("automountServiceAccountToken")
                .and_then(yaml_bool)
                != Some(false)
            {
                out.push(format!(
                    "{}: must declare automountServiceAccountToken: false",
                    sa.label()
                ));
            }
        }
        other => out.push(format!(
            "ServiceAccount {NS}/{ACCOUNT} is declared {} times, not once",
            other.len()
        )),
    }

    // Every grant to it: exactly one binding, of exactly one rule.
    let mut bindings = Vec::new();
    for o in objects
        .iter()
        .filter(|o| matches!(o.kind.as_str(), "RoleBinding" | "ClusterRoleBinding"))
    {
        match reaches_the_observer(o) {
            Ok(true) => bindings.push(o),
            Ok(false) => {}
            Err(e) => out.push(e),
        }
    }
    let wanted = |b: &&Object| {
        b.kind == "RoleBinding"
            && b.namespace.as_deref() == Some(SEATS)
            && b.role_ref()
                .is_ok_and(|r| r.kind == "Role" && r.name == ROLE)
    };
    if bindings.len() != 1 || !bindings.iter().all(wanted) {
        out.push(format!(
            "{NS}/{ACCOUNT} must be bound once, to Role {SEATS}/{ROLE}, and by nothing else: \
             {:?}",
            bindings.iter().map(|b| b.label()).collect::<Vec<_>>()
        ));
    }
    let roles: Vec<&Object> = objects
        .iter()
        .filter(|o| o.kind == "Role" && o.name == ROLE && o.namespace.as_deref() == Some(SEATS))
        .collect();
    match roles.as_slice() {
        [role] => match role.rules() {
            Ok(rules) => {
                let only_get_pods = rules.len() == 1
                    && rules[0].api_groups == [""]
                    && rules[0].resources == ["pods"]
                    && rules[0].verbs == ["get"]
                    && rules[0].resource_names.is_empty()
                    && rules[0].non_resource_urls.is_empty();
                if !only_get_pods {
                    out.push(format!(
                        "{}: the observer may `get` pods and nothing else — no list, no \
                         watch, no other resource: {rules:?}",
                        role.label()
                    ));
                }
            }
            Err(e) => out.push(e),
        },
        other => out.push(format!(
            "Role {SEATS}/{ROLE} is declared {} times, not once",
            other.len()
        )),
    }

    // Who runs as it: the observer's Deployment, and nothing else.
    let runners: Vec<&Object> = objects
        .iter()
        .filter(|o| o.namespace.as_deref() == Some(NS))
        .filter(|o| o.names_service_accounts().iter().any(|n| n == ACCOUNT))
        .collect();
    let deployment = match runners.as_slice() {
        [d] if d.kind == "Deployment" && d.name == DEPLOYMENT => *d,
        other => {
            out.push(format!(
                "only Deployment {NS}/{DEPLOYMENT} may run as {NS}/{ACCOUNT}: {:?}",
                other.iter().map(|o| o.label()).collect::<Vec<_>>()
            ));
            return out;
        }
    };
    let Some(pod) = deployment.pod_spec() else {
        out.push(format!("{}: no pod spec", deployment.label()));
        return out;
    };
    if pod.get("automountServiceAccountToken").and_then(yaml_bool) != Some(false) {
        out.push(format!(
            "{}: the pod mounts its token through its own projected volume, so it must \
             declare automountServiceAccountToken: false",
            deployment.label()
        ));
    }
    let volumes = items(pod, "volumes");
    let secrets: Vec<&str> = volumes
        .iter()
        .flat_map(|v| {
            let mut named: Vec<&str> = v
                .path(&["secret", "secretName"])
                .and_then(Node::str)
                .into_iter()
                .collect();
            for source in v
                .path(&["projected", "sources"])
                .map(|s| match &s.value {
                    Value::Seq(items) => items.iter().collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default()
            {
                named.extend(source.path(&["secret", "name"]).and_then(Node::str));
            }
            named
        })
        .collect();
    if secrets != [CREDENTIAL_SECRET] {
        out.push(format!(
            "{}: the pod's one Secret is {CREDENTIAL_SECRET} — never {MACHINE_TOKEN_SECRET}, \
             which every agent door holds (design 89530c55): {secrets:?}",
            deployment.label()
        ));
    }
    let credential = volumes
        .iter()
        .find(|v| v.path(&["secret", "secretName"]).and_then(Node::str) == Some(CREDENTIAL_SECRET));
    if let Some(v) = credential {
        if v.path(&["secret", "optional"]).and_then(yaml_bool) != Some(true) {
            out.push(format!(
                "{}: the credential Secret must be optional — until the converge creates it \
                 the pod starts and waits",
                deployment.label()
            ));
        }
        if v.path(&["secret", "items"]).is_some() {
            out.push(format!(
                "{}: the credential Secret is mounted WHOLE, never an items: subset, which \
                 the kubelet never refreshes",
                deployment.label()
            ));
        }
    }
    let containers: Vec<&Node> = items(pod, "containers")
        .into_iter()
        .chain(items(pod, "initContainers"))
        .collect();
    let [observer] = containers.as_slice() else {
        out.push(format!(
            "{}: one container, `{CONTAINER}`, and no other: {:?}",
            deployment.label(),
            containers
                .iter()
                .map(|c| text(c, "name"))
                .collect::<Vec<_>>()
        ));
        return out;
    };
    if text(observer, "name") != CONTAINER {
        out.push(format!(
            "{}: its container is `{}`, not `{CONTAINER}` — the converge's image patch names \
             `{CONTAINER}`",
            deployment.label(),
            text(observer, "name")
        ));
    }
    if observer.get("envFrom").is_some() {
        out.push(format!(
            "{}: no envFrom — a ConfigMap or Secret poured into the environment is a grant \
             this file does not show",
            deployment.label()
        ));
    }
    let command: Vec<&str> = items(observer, "command")
        .into_iter()
        .filter_map(Node::str)
        .collect();
    if command != [format!("/usr/local/bin/{BINARY}").as_str()] {
        out.push(format!(
            "{}: runs {command:?}, not /usr/local/bin/{BINARY}",
            deployment.label()
        ));
    }
    let env = |name: &str| {
        items(observer, "env")
            .into_iter()
            .find(|e| text(e, "name") == name)
            .map(|e| text(e, "value").to_string())
    };
    if env("BOSS_OBSERVER_NAMESPACE").as_deref() != Some(SEATS) {
        out.push(format!(
            "{}: BOSS_OBSERVER_NAMESPACE must be {SEATS}, the only namespace its Role reads",
            deployment.label()
        ));
    }
    let dir = boss_jobs::observer_credential::DEFAULT_DIR;
    if env(boss_jobs::observer_credential::DIR_ENV).as_deref() != Some(dir) {
        out.push(format!(
            "{}: {} must be {dir}, the directory the jobs API's door reads the same Secret \
             from",
            deployment.label(),
            boss_jobs::observer_credential::DIR_ENV
        ));
    }
    let credential_mount = items(observer, "volumeMounts").into_iter().find(|m| {
        credential.is_some_and(|v| text(v, "name") == text(m, "name"))
            && text(m, "mountPath") == dir
    });
    match credential_mount {
        None => out.push(format!(
            "{}: container `{CONTAINER}` mounts no volume of {CREDENTIAL_SECRET} at {dir}",
            deployment.label()
        )),
        Some(m) => {
            if m.get("readOnly").and_then(yaml_bool) != Some(true) || m.get("subPath").is_some() {
                out.push(format!(
                    "{}: the credential is mounted read-only and whole, never by subPath",
                    deployment.label()
                ));
            }
        }
    }
    out
}

#[test]
fn the_factory_observer_reads_only_seat_pods_and_holds_only_its_credential() {
    let found = findings(rbac::estate());
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[test]
fn a_wider_observer_is_refused_by_name() {
    let estate = rbac::estate();
    let refused = |e: Estate, needle: &str| {
        let found = findings(&e);
        assert!(
            found.iter().any(|f| f.contains(needle)),
            "expected a finding holding `{needle}`, got: {found:#?}"
        );
    };
    // A list beside the get: a list of every pod in boss-dev, the dev pod
    // and every gate's included.
    refused(
        estate.edited(LABEL, "    verbs: [get]\n", "    verbs: [get, list]\n"),
        "may `get` pods and nothing else",
    );
    // A second binding of the account, in any file.
    refused(
        estate.with_file(
            "boss",
            "widened.yaml",
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: RoleBinding\nmetadata:\n  name: \
             widened\n  namespace: boss\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  \
             kind: ClusterRole\n  name: view\nsubjects:\n  - kind: ServiceAccount\n    name: \
             factory-observer\n    namespace: boss\n",
        ),
        "must be bound once",
    );
    // The estate token beside its own credential.
    refused(
        estate.edited(
            LABEL,
            "      volumes:\n",
            "      volumes:\n        - name: machine-token\n          secret: {secretName: \
             boss-machine-token, optional: true}\n",
        ),
        "the pod's one Secret is",
    );
    // Its own credential by subset.
    refused(
        estate.edited(
            LABEL,
            "            optional: true\n            defaultMode: 0400\n",
            "            optional: true\n            defaultMode: 0400\n            items: [{key: \
             factory-loop.current, path: factory-loop.current}]\n",
        ),
        "mounted WHOLE",
    );
    // Another workload running as the observer's account.
    refused(
        estate.with_file(
            "boss",
            "imposter.yaml",
            "apiVersion: v1\nkind: Pod\nmetadata:\n  name: imposter\n  namespace: boss\nspec:\n  \
             serviceAccountName: factory-observer\n  containers:\n    - name: imposter\n      \
             image: 10.20.0.15:3000/david/boss:latest\n",
        ),
        "may run as",
    );
}

/// The binary the pod runs is one boss-jobs builds, under that name, and
/// the boss image carries every workspace binary named `boss-*`.
#[test]
fn the_pod_runs_a_binary_boss_jobs_declares() {
    let cargo = std::fs::read_to_string(repo_root().join("crates/core/boss-jobs/Cargo.toml"))
        .expect("boss-jobs' Cargo.toml");
    // Each [[bin]] table runs to the next table header.
    let declared = cargo
        .split("[[bin]]")
        .skip(1)
        .map(|table| {
            table
                .lines()
                .take_while(|l| !l.trim_start().starts_with('['))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .find(|b| b.contains(&format!("name = \"{BINARY}\"")))
        .unwrap_or_else(|| panic!("boss-jobs declares no [[bin]] {BINARY}"));
    assert!(
        declared.contains("path = \"src/bin/boss_factory_observer.rs\""),
        "{declared}"
    );
    assert!(
        !declared.contains("required-features"),
        "the image builds the workspace with `postgres`, but the gate's default build \
         would skip a binary behind a feature: {declared}"
    );
}

/// The converge's image patch names the Deployment and container the
/// manifest declares: the apply pins the build already converged, so
/// without the patch the observer runs one build behind its source, and
/// on its first converge a build without its binary.
#[test]
fn the_converge_moves_the_observer_to_the_build_it_made() {
    let runner = std::fs::read_to_string(repo_root().join("infra/forge/cluster-deploy-runner.sh"))
        .expect("cluster-deploy-runner.sh");
    let patch =
        format!("$K set image -n {NS} deploy/{DEPLOYMENT} \"{CONTAINER}=$REGISTRY:$HEAD\" || true");
    assert_eq!(
        runner.lines().filter(|l| l.trim() == patch).count(),
        1,
        "infra/forge/cluster-deploy-runner.sh must carry `{patch}` once"
    );
}
