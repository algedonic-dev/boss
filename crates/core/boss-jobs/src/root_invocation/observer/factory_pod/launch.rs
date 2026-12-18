//! Bind a factory pod at launch, so the isolated observer can read it
//! (design a9365399 Q1, David 2026-12-11; backlog 7bfa8db1).
//!
//! WHY. The design has a launcher, never the executor, write the binding
//! (canonical actor, work-session, invocation) as pod annotations, and the
//! observer read pods under one label selector. The reader
//! ([`super::interpret_factory_pod_json`]) landed first and nothing wrote
//! what it reads. This is the write half, beside the reader so the keys, the
//! executor's name and the restart rule are one definition each.
//!
//! WHAT IT DOES. [`bind_factory_pod`] takes a v1 Pod template and one
//! [`RootBinding`] and answers the exact manifest a launcher would create.
//! It refuses a template whose pod the reader could never answer Running or
//! Stopped for: the launch is the last moment that is cheap to learn.
//!
//! WHAT IT DOES NOT DO. It is pure: it creates no pod, reads no cluster and
//! nothing calls it as of 2026-12-12. It resolves no alias (a caller passes
//! the canonical actor its own boundary resolved) and grants nothing. That
//! only the launcher may write the annotations on a LIVE pod is the cluster
//! Role's to hold; here the pod is kept from carrying an identity that could:
//! a ServiceAccount token of its own, a Secret or claim not named below, a
//! share of its node, or a container confined less than the template's. A
//! Secret's contents are not visible in a manifest, so what fills the ones
//! named here, and who may write a pod in the seats' namespace, is pinned over
//! the whole tree by crates/core/boss-testing/tests/
//! a_factory_seat_pod_cannot_speak_for_itself.rs, beside the template itself
//! (infra/cluster/factory-seat-pod.yaml).

use serde_json::{Map, Value, json};

use super::{RootBinding, binding_annotations, never_restarts, unique_container};

/// The one adapter whose lifecycle a pod's status is evidence for, and whose
/// launches are recorded (`super::launch_record`).
pub const FACTORY_LOOP_ADAPTER: &str = "factory-loop";
/// The one label the observer selects factory pods by; its value is `true`.
pub const FACTORY_SEAT_LABEL: &str = "boss.dev/factory-seat";
/// The container whose lifecycle is the root's. Any other container in the
/// pod is a helper and says nothing about the root.
pub const FACTORY_EXECUTOR_CONTAINER: &str = "executor";

/// Every Secret a factory seat's pod may be given: the forge's write and
/// read tokens and the estate machine token. Each opens the forge or the
/// jobs API, and none the cluster's API, so none lets the executor rewrite
/// its own binding.
pub const FACTORY_SEAT_SECRETS: [&str; 3] =
    ["boss-dev-forge-token", "boss-machine-token", "forge-read"];
/// The one of those a person filled before the broker was declared to, and
/// the one key the broker writes in it
/// (broker-rotates-the-forge-read-token.toml). A rotation replaces that key
/// and leaves any other there, so a seat is given the key and never the
/// Secret whole.
const FORGE_READ_KEY: (&str, &str) = ("forge-read", "token");
/// The one claim a factory seat's pod may mount: the volume seats work on
/// (design b1a57de0 decision 3).
pub const FACTORY_SEAT_CLAIM: &str = "boss-dev-work";
/// Where the dev container mounts that volume. A seat's folders keep their
/// paths, because a git worktree and the doors' symlinks name each other by
/// absolute path.
const SEAT_VOLUME_PATH: &str = "/work";
/// The folders of that volume a seat is given, and whether it may write
/// there: the code, the worktrees and the tools (design a58f8eab Q3,
/// emp-david 2026-12-17). The volume also holds the SSH folders, the
/// placed tokens under home/.config and every agent's CLI login, so it is
/// never mounted whole; a seat's own login is the one folder
/// [`bind_factory_pod`] adds.
///
/// `boss/.git` is written because every worktree's index, refs and objects
/// are in it. `.ssh`, `ssh` and the rest stay out by not being here.
pub const FACTORY_SEAT_FOLDERS: [(&str, bool); 8] = [
    ("boss", false),
    ("boss/.git", true),
    ("boss/.claude/worktrees", true),
    ("wt", true),
    ("tools", false),
    ("home/.local/bin", false),
    ("home/.local/lib", false),
    ("home/.local/share/claude", false),
];

/// One agent's CLI login, as the harness that signs as it declares it:
/// `actor` and `[transcript] home_default` of a file in
/// infra/platform/harnesses/.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeatLogin<'a> {
    pub actor: &'a str,
    /// One directory under the volume's `home`.
    pub home: &'a str,
}

/// Why a pod was not bound. Each names the one thing to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FactoryPodRefusal {
    #[error("the root binding is invalid: a registered agent and non-nil ids are required")]
    InvalidBinding,
    #[error("pod status is lifecycle evidence for the factory-loop adapter alone")]
    UnsupportedAdapter,
    #[error("the template is not a v1 Pod with object metadata, labels and annotations")]
    NotAPod,
    #[error("the template must have exactly one container named `executor`")]
    NoSingleExecutor,
    #[error("the executor may restart; its effective restartPolicy must be Never, with no rules")]
    ExecutorMayRestart,
    #[error(
        "the pod would carry a ServiceAccount token; set automountServiceAccountToken: false and \
         project none, so the executor cannot rewrite its own binding"
    )]
    ApiToken,
    #[error(
        "the pod would be given a Secret that is not one of FACTORY_SEAT_SECRETS; one nobody \
         reviewed could hold a cluster credential, and the executor could rewrite its own binding"
    )]
    UnreviewedSecret,
    #[error(
        "the pod would be given more of the Secret forge-read than its `token` key; a person filled \
         it before the broker was declared to, so anything else in it was reviewed by nobody"
    )]
    MoreThanTheToken,
    #[error(
        "the pod would mount a volume nobody reviewed for a seat: only emptyDir, configMap, \
         downwardAPI, the seats' own claim and the reviewed Secrets are"
    )]
    UnreviewedVolume,
    #[error(
        "the pod would be given more of the seats' volume than FACTORY_SEAT_FOLDERS: each mount \
         names one of those folders as its subPath, at the same path under /work, and says \
         readOnly as the list does"
    )]
    UnreviewedFolder,
    #[error(
        "no harness declares one login home that is this agent's alone, so there is no login to \
         give the seat"
    )]
    NoLoginHome,
    #[error(
        "the pod would share its node: no host namespace, privileged container or added \
         capability, because the node's own identity can write the pod's status"
    )]
    SharesTheNode,
    #[error(
        "a container would be confined less than a seat is: each needs allowPrivilegeEscalation: \
         false, capabilities.drop [ALL] and seccomp RuntimeDefault, and no security setting \
         nobody reviewed"
    )]
    LessConfined,
}

/// The name of the pod `binding` is launched as: the launcher gives it and
/// the observer asks for it. It is the invocation's, so launching one
/// invocation twice asks the API server for a name already taken rather than
/// starting a second root.
pub fn factory_pod_name(binding: &RootBinding) -> String {
    format!("factory-seat-{}", binding.invocation)
}

/// The manifest that launches `template` as the factory pod of `binding`:
/// the template with its name, the observer's label and the binding's
/// annotations set. Whatever the template said for those is replaced, so a
/// manifest copied from a live seat cannot carry that seat's binding.
///
/// `logins` is every agent's declared login, not the seat's alone: the
/// seat's is found by the binding's own actor, so a caller cannot bind one
/// agent and hand it another's, and one that is declared twice, nowhere or
/// for two agents is refused.
pub fn bind_factory_pod(
    template: &Value,
    binding: &RootBinding,
    logins: &[SeatLogin<'_>],
) -> Result<Value, FactoryPodRefusal> {
    crate::root_invocation::validate_binding(binding)
        .map_err(|_| FactoryPodRefusal::InvalidBinding)?;
    if binding.adapter != FACTORY_LOOP_ADAPTER {
        return Err(FactoryPodRefusal::UnsupportedAdapter);
    }
    if template["apiVersion"].as_str() != Some("v1") || template["kind"].as_str() != Some("Pod") {
        return Err(FactoryPodRefusal::NotAPod);
    }
    let spec = &template["spec"];
    let executor = unique_container(&spec["containers"], FACTORY_EXECUTOR_CONTAINER)
        .ok_or(FactoryPodRefusal::NoSingleExecutor)?;
    if !never_restarts(spec, executor) {
        return Err(FactoryPodRefusal::ExecutorMayRestart);
    }
    if carries_api_token(spec) {
        return Err(FactoryPodRefusal::ApiToken);
    }
    review_volumes(&spec["volumes"])?;
    review_folders(spec)?;
    review_containers(spec)?;
    let login = login_home(logins, &binding.actor.to_string())?;

    let mut pod = template.clone();
    // A template that mounts none of the volume is given no login from it.
    if let Some(volume) = seat_volumes(spec).first() {
        give_login(
            &mut pod,
            folder_mount(volume, &format!("home/{login}"), true),
        )?;
    }
    let metadata = pod["metadata"]
        .as_object_mut()
        .ok_or(FactoryPodRefusal::NotAPod)?;
    metadata.insert("name".into(), json!(factory_pod_name(binding)));
    object_under(metadata, "labels")?.insert(FACTORY_SEAT_LABEL.into(), json!("true"));
    let annotations = object_under(metadata, "annotations")?;
    // AppArmor's older spelling, which the API server still reads.
    if annotations
        .keys()
        .any(|key| key.starts_with("container.apparmor.security.beta.kubernetes.io/"))
    {
        return Err(FactoryPodRefusal::LessConfined);
    }
    for (key, value) in binding_annotations(binding) {
        annotations.insert(key.into(), json!(value));
    }
    Ok(pod)
}

/// Absent, `automountServiceAccountToken` is the ServiceAccount's choice, and
/// its default is to mount: only an explicit false carries none.
fn carries_api_token(spec: &Value) -> bool {
    let projected = |volume: &Value| {
        volume["projected"]["sources"]
            .as_array()
            .is_some_and(|sources| {
                sources
                    .iter()
                    .any(|source| source.get("serviceAccountToken").is_some())
            })
    };
    spec["automountServiceAccountToken"].as_bool() != Some(false)
        || spec["volumes"]
            .as_array()
            .is_some_and(|volumes| volumes.iter().any(projected))
}

/// Every volume has one source, and it is a kind a seat was reviewed for. A
/// kind this does not know is refused: it could carry a credential or the
/// node's own files.
fn review_volumes(volumes: &Value) -> Result<(), FactoryPodRefusal> {
    if volumes.is_null() {
        return Ok(());
    }
    let volumes = volumes
        .as_array()
        .ok_or(FactoryPodRefusal::UnreviewedVolume)?;
    for volume in volumes {
        let (kind, source) = only_source(volume).ok_or(FactoryPodRefusal::UnreviewedVolume)?;
        match kind {
            "configMap" | "downwardAPI" | "emptyDir" => {}
            "persistentVolumeClaim" if source["claimName"] == FACTORY_SEAT_CLAIM => {}
            "secret" => review_secret(&source["secretName"], &item_keys(source))?,
            "projected" => {
                let sources = source["sources"]
                    .as_array()
                    .ok_or(FactoryPodRefusal::UnreviewedVolume)?;
                for part in sources {
                    match only_source(part) {
                        Some(("configMap" | "downwardAPI", _)) => {}
                        Some(("secret", secret)) => {
                            review_secret(&secret["name"], &item_keys(secret))?;
                        }
                        _ => return Err(FactoryPodRefusal::UnreviewedVolume),
                    }
                }
            }
            _ => return Err(FactoryPodRefusal::UnreviewedVolume),
        }
    }
    Ok(())
}

/// The names the pod gives the seats' volume.
fn seat_volumes(spec: &Value) -> Vec<&Value> {
    let volumes = spec["volumes"].as_array().into_iter().flatten();
    volumes
        .filter(|v| v["persistentVolumeClaim"]["claimName"] == FACTORY_SEAT_CLAIM)
        .map(|v| &v["name"])
        .collect()
}

/// The one way a folder of the seats' volume is mounted.
fn folder_mount(volume: &Value, folder: &str, writable: bool) -> Value {
    json!({
        "name": volume,
        "mountPath": format!("{SEAT_VOLUME_PATH}/{folder}"),
        "subPath": folder,
        "readOnly": !writable,
    })
}

/// Every mount of the seats' volume, in any container, is exactly one of the
/// reviewed folders. Compared whole, so a mount with no subPath, a parent of
/// a folder, or a field nobody reviewed is refused.
fn review_folders(spec: &Value) -> Result<(), FactoryPodRefusal> {
    let volumes = seat_volumes(spec);
    let unreviewed = |mount: &Value| {
        let name = &mount["name"];
        volumes.contains(&name)
            && !FACTORY_SEAT_FOLDERS
                .iter()
                .any(|(folder, writable)| *mount == folder_mount(name, folder, *writable))
    };
    let refused = ["containers", "initContainers"]
        .into_iter()
        .filter_map(|list| spec[list].as_array())
        .flatten()
        .filter_map(|container| container["volumeMounts"].as_array())
        .flatten()
        .any(unreviewed);
    if refused {
        return Err(FactoryPodRefusal::UnreviewedFolder);
    }
    Ok(())
}

/// The one directory declared as `actor`'s login, and as no other agent's.
fn login_home<'a>(logins: &[SeatLogin<'a>], actor: &str) -> Result<&'a str, FactoryPodRefusal> {
    let mut own = logins.iter().filter(|login| login.actor == actor);
    let (Some(login), None) = (own.next(), own.next()) else {
        return Err(FactoryPodRefusal::NoLoginHome);
    };
    let one_directory = !matches!(login.home, "" | "." | "..") && !login.home.contains('/');
    let shared = logins.iter().filter(|l| l.home == login.home).count() != 1;
    if !one_directory || shared {
        return Err(FactoryPodRefusal::NoLoginHome);
    }
    Ok(login.home)
}

/// The executor's alone: a helper container runs no CLI.
fn give_login(pod: &mut Value, mount: Value) -> Result<(), FactoryPodRefusal> {
    pod["spec"]["containers"]
        .as_array_mut()
        .and_then(|all| {
            all.iter_mut()
                .find(|c| c["name"] == FACTORY_EXECUTOR_CONTAINER)
        })
        .and_then(Value::as_object_mut)
        .ok_or(FactoryPodRefusal::NoSingleExecutor)?
        .entry("volumeMounts")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or(FactoryPodRefusal::UnreviewedFolder)?
        .push(mount);
    Ok(())
}

/// The one key of a volume, or of a projected source, that says what fills
/// it. None when it has no such key or more than one.
fn only_source(volume: &Value) -> Option<(&str, &Value)> {
    let mut sources = volume.as_object()?.iter().filter(|(key, _)| *key != "name");
    let (kind, source) = sources.next()?;
    sources.next().is_none().then_some((kind, source))
}

/// `keys` are the ones the pod names; none is the API's word for all of them.
fn review_secret(name: &Value, keys: &[&Value]) -> Result<(), FactoryPodRefusal> {
    let name = name
        .as_str()
        .filter(|name| FACTORY_SEAT_SECRETS.contains(name))
        .ok_or(FactoryPodRefusal::UnreviewedSecret)?;
    let (forge_read, token) = FORGE_READ_KEY;
    let only_the_token = !keys.is_empty() && keys.iter().all(|key| **key == *token);
    if name == forge_read && !only_the_token {
        return Err(FactoryPodRefusal::MoreThanTheToken);
    }
    Ok(())
}

/// The keys a Secret volume, or a projected Secret, narrows itself to.
fn item_keys(source: &Value) -> Vec<&Value> {
    let items = source["items"].as_array().into_iter().flatten();
    items.map(|item| &item["key"]).collect()
}

/// No container, init containers included, reads a Secret nobody reviewed
/// into its environment, holds more of the node than a plain one does, or is
/// confined less than the template's own.
fn review_containers(spec: &Value) -> Result<(), FactoryPodRefusal> {
    let set = |value: &Value| !matches!(value, Value::Null | Value::Bool(false));
    if ["hostNetwork", "hostPID", "hostIPC"]
        .iter()
        .any(|key| set(&spec[*key]))
    {
        return Err(FactoryPodRefusal::SharesTheNode);
    }
    let containers = ["containers", "initContainers"]
        .into_iter()
        .filter_map(|list| spec[list].as_array())
        .flatten();
    for container in containers {
        let context = &container["securityContext"];
        let added = &context["capabilities"]["add"];
        let adds_none = added.is_null() || added.as_array().is_some_and(Vec::is_empty);
        let mut ports = container["ports"].as_array().into_iter().flatten();
        let opens_the_node = ports.any(|port| set(&port["hostPort"]));
        if set(&context["privileged"]) || !adds_none || opens_the_node {
            return Err(FactoryPodRefusal::SharesTheNode);
        }
        if !is_confined(&spec["securityContext"], context) {
            return Err(FactoryPodRefusal::LessConfined);
        }
        for entry in container["env"].as_array().into_iter().flatten() {
            if let Some(key) = entry["valueFrom"].get("secretKeyRef") {
                review_secret(&key["name"], &[&key["key"]])?;
            }
        }
        for source in container["envFrom"].as_array().into_iter().flatten() {
            if let Some(secret) = source.get("secretRef") {
                review_secret(&secret["name"], &[])?;
            }
        }
    }
    Ok(())
}

/// Whether a container with `own` securityContext, in a pod with `pod`'s, is
/// confined as the seat template's is. A setting neither list names is
/// refused: an SELinux type or an unmasked /proc loosens it too.
fn is_confined(pod: &Value, own: &Value) -> bool {
    const POD: [&str; 7] = [
        "fsGroup",
        "fsGroupChangePolicy",
        "runAsGroup",
        "runAsNonRoot",
        "runAsUser",
        "seccompProfile",
        "supplementalGroups",
    ];
    const OWN: [&str; 8] = [
        "allowPrivilegeEscalation",
        "capabilities",
        "privileged",
        "readOnlyRootFilesystem",
        "runAsGroup",
        "runAsNonRoot",
        "runAsUser",
        "seccompProfile",
    ];
    let names_only = |context: &Value, reviewed: &[&str]| match context {
        Value::Null => true,
        Value::Object(named) => named.keys().all(|key| reviewed.contains(&key.as_str())),
        _ => false,
    };
    // A container's own profile replaces the pod's.
    let seccomp = match &own["seccompProfile"] {
        Value::Null => &pod["seccompProfile"],
        profile => profile,
    };
    let dropped = own["capabilities"]["drop"].as_array();
    names_only(pod, &POD)
        && names_only(own, &OWN)
        && own["allowPrivilegeEscalation"].as_bool() == Some(false)
        && dropped.is_some_and(|dropped| dropped.iter().any(|capability| capability == "ALL"))
        && *seccomp == json!({"type": "RuntimeDefault"})
}

fn object_under<'a>(
    metadata: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, FactoryPodRefusal> {
    metadata
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(FactoryPodRefusal::NotAPod)
}

#[cfg(test)]
mod tests;
