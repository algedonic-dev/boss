use boss_core::actor::ActorId;
use boss_core::job::JobId;
use chrono::DateTime;
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::root_invocation::observer::factory_pod::{
    FACTORY_ACTOR_ANNOTATION, interpret_factory_pod_json,
};
use crate::root_invocation::{Lifecycle, OwnershipError};

fn binding() -> RootBinding {
    RootBinding {
        actor: ActorId::RegisteredAgent("agent-codex".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(1)),
        invocation: Uuid::from_u128(2),
        adapter: "factory-loop".into(),
    }
}

const LOGINS: [SeatLogin<'static>; 3] = [
    SeatLogin {
        actor: "agent-codex",
        home: ".codex",
    },
    SeatLogin {
        actor: "agent-claude",
        home: ".claude",
    },
    SeatLogin {
        actor: "agent-claude-b",
        home: ".claude-b",
    },
];

/// The launch under test, with every agent's login declared.
fn bind_factory_pod(template: &Value, binding: &RootBinding) -> Result<Value, FactoryPodRefusal> {
    super::bind_factory_pod(template, binding, &LOGINS)
}

/// What every container of a seat's pod must say for itself.
fn confined() -> Value {
    json!({"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}})
}

fn template() -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "any-seat",
            "namespace": "seats",
            "labels": {"app": "factory-seat"},
            "annotations": {"boss.dev/purpose": "a factory seat"}
        },
        "spec": {
            "restartPolicy": "Never",
            "automountServiceAccountToken": false,
            "securityContext": {"seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [
                {"name": "executor", "image": "seat", "securityContext": confined()},
                {"name": "helper", "securityContext": confined()}
            ]
        }
    })
}

/// The pod as the API server would answer it once the kubelet reports.
fn reported(mut pod: Value, uid: Uuid, state: Value) -> Value {
    pod["metadata"]["uid"] = json!(uid.to_string());
    pod["status"] = json!({"containerStatuses": [
        {"name": "helper", "restartCount": 0, "state": {"running": {}}},
        {"name": "executor", "restartCount": 0, "state": state},
    ]});
    pod
}

#[test]
fn the_observer_reads_the_lifecycle_of_exactly_the_invocation_that_was_bound() {
    let bound = bind_factory_pod(&template(), &binding()).unwrap();
    let uid = Uuid::from_u128(3);
    let read = |expected: &RootBinding, state: Value| {
        interpret_factory_pod_json(
            expected,
            uid,
            FACTORY_EXECUTOR_CONTAINER,
            Some(&reported(bound.clone(), uid, state)),
            DateTime::UNIX_EPOCH,
            Uuid::from_u128(4),
        )
    };
    for (state, lifecycle) in [
        (json!({"running": {}}), Lifecycle::Running),
        (json!({"terminated": {"exitCode": 0}}), Lifecycle::Stopped),
    ] {
        let observation = read(&binding(), state).unwrap();
        assert_eq!(observation.state, lifecycle);
        assert_eq!(observation.binding, binding());
    }
    let another = RootBinding {
        invocation: Uuid::from_u128(9),
        ..binding()
    };
    assert_eq!(
        read(&another, json!({"running": {}})),
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[test]
fn a_bound_pod_is_named_for_its_invocation_and_selected_by_one_label() {
    let bound = bind_factory_pod(&template(), &binding()).unwrap();
    let mut expected = template();
    expected["metadata"]["name"] = json!("factory-seat-00000000-0000-0000-0000-000000000002");
    expected["metadata"]["labels"][FACTORY_SEAT_LABEL] = json!("true");
    let annotations = &mut expected["metadata"]["annotations"];
    annotations["boss.dev/factory-actor"] = json!("agent-codex");
    annotations["boss.dev/factory-work-session"] = json!("00000000-0000-0000-0000-000000000001");
    annotations["boss.dev/factory-invocation"] = json!("00000000-0000-0000-0000-000000000002");
    // Everything the template said and the binding did not name stays.
    assert_eq!(bound, expected);

    // A DNS label, as a pod's hostname must be.
    let name = bound["metadata"]["name"].as_str().unwrap();
    assert!(name.len() <= 63, "{name}");
}

#[test]
fn a_binding_already_in_the_template_never_survives() {
    let mut copied = template();
    let stale = RootBinding {
        actor: ActorId::RegisteredAgent("agent-claude-b".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(7)),
        invocation: Uuid::from_u128(8),
        ..binding()
    };
    copied["metadata"] = bind_factory_pod(&template(), &stale).unwrap()["metadata"].clone();
    assert_eq!(
        bind_factory_pod(&copied, &binding()).unwrap(),
        bind_factory_pod(&template(), &binding()).unwrap()
    );
}

#[test]
fn a_template_without_labels_or_annotations_is_bound() {
    let mut bare = template();
    let metadata = bare["metadata"].as_object_mut().unwrap();
    metadata.remove("labels");
    metadata.remove("annotations");
    let bound = bind_factory_pod(&bare, &binding()).unwrap();
    assert_eq!(
        bound["metadata"]["labels"],
        json!({FACTORY_SEAT_LABEL: "true"})
    );
    assert_eq!(
        bound["metadata"]["annotations"][FACTORY_ACTOR_ANNOTATION],
        "agent-codex"
    );
}

#[test]
fn only_a_factory_loop_run_by_a_registered_agent_is_bound() {
    let conversation = RootBinding {
        adapter: "app-conversation".into(),
        ..binding()
    };
    assert_eq!(
        bind_factory_pod(&template(), &conversation),
        Err(FactoryPodRefusal::UnsupportedAdapter)
    );
    for invalid in [
        RootBinding {
            actor: "emp-david".parse().unwrap(),
            ..binding()
        },
        RootBinding {
            invocation: Uuid::nil(),
            ..binding()
        },
        RootBinding {
            work_session: JobId::from_uuid(Uuid::nil()),
            ..binding()
        },
    ] {
        assert_eq!(
            bind_factory_pod(&template(), &invalid),
            Err(FactoryPodRefusal::InvalidBinding)
        );
    }
}

/// `template()` with the value at `pointer`'s parent key replaced.
fn template_with(parent: &str, key: &str, value: Value) -> Value {
    let mut changed = template();
    changed.pointer_mut(parent).unwrap()[key] = value;
    changed
}

#[test]
fn a_template_whose_lifecycle_could_never_be_proved_is_refused_before_launch() {
    for (parent, key, value, refusal) in [
        ("", "kind", json!("Deployment"), FactoryPodRefusal::NotAPod),
        ("", "apiVersion", json!("v2"), FactoryPodRefusal::NotAPod),
        ("", "metadata", json!(null), FactoryPodRefusal::NotAPod),
        ("/metadata", "labels", json!([]), FactoryPodRefusal::NotAPod),
        (
            "/metadata",
            "annotations",
            json!("x"),
            FactoryPodRefusal::NotAPod,
        ),
        (
            "/spec",
            "containers",
            json!([{"name": "helper"}]),
            FactoryPodRefusal::NoSingleExecutor,
        ),
        (
            "/spec",
            "containers",
            json!([{"name": "executor"}, {"name": "executor"}]),
            FactoryPodRefusal::NoSingleExecutor,
        ),
        (
            "/spec",
            "restartPolicy",
            json!("OnFailure"),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec",
            "restartPolicy",
            json!(null),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec/containers/0",
            "restartPolicy",
            json!("Always"),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec/containers/0",
            "restartPolicyRules",
            json!([{"action": "Restart"}]),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
    ] {
        let changed = template_with(parent, key, value);
        assert_eq!(
            bind_factory_pod(&changed, &binding()),
            Err(refusal),
            "{parent}/{key}: {changed}"
        );
    }
}

#[test]
fn a_template_that_hands_the_pod_an_api_token_is_refused() {
    let mut defaulted = template();
    defaulted["spec"]
        .as_object_mut()
        .unwrap()
        .remove("automountServiceAccountToken");
    for tokened in [
        // Absent, the pod takes its ServiceAccount's own default: a mount.
        defaulted,
        template_with("/spec", "automountServiceAccountToken", json!(true)),
        template_with(
            "/spec",
            "volumes",
            json!([
                {"name": "work", "emptyDir": {}},
                {"name": "token", "projected": {"sources": [
                    {"configMap": {"name": "ca"}},
                    {"serviceAccountToken": {"path": "token"}}
                ]}}
            ]),
        ),
    ] {
        assert_eq!(
            bind_factory_pod(&tokened, &binding()),
            Err(FactoryPodRefusal::ApiToken),
            "{tokened}"
        );
    }
    let projected_ca = template_with(
        "/spec",
        "volumes",
        json!([{"name": "ca", "projected": {"sources": [{"configMap": {"name": "ca"}}]}}]),
    );
    assert!(bind_factory_pod(&projected_ca, &binding()).is_ok());
}

/// `template()` with one volume beside the executor.
fn with_volume(volume: Value) -> Value {
    template_with("/spec", "volumes", json!([volume]))
}

#[test]
fn a_secret_nobody_reviewed_for_a_seat_is_refused_wherever_the_pod_names_it() {
    let items = json!([{"key": "token", "path": "t"}]);
    let projected = |name: &str| {
        with_volume(json!({"name": "v", "projected": {"sources": [
            {"configMap": {"name": "ca"}}, {"secret": {"name": name, "items": items}}
        ]}}))
    };
    let env = |list: &str, name: &str| {
        template_with(
            "/spec",
            list,
            json!([{"name": "executor", "securityContext": confined(), "env": [
                {"name": "PLAIN", "value": "x"},
                {"name": "T", "valueFrom": {"secretKeyRef": {"name": name, "key": "token"}}}
            ]}]),
        )
    };
    let env_from = |name: &str| {
        template_with(
            "/spec/containers/1",
            "envFrom",
            json!([{"configMapRef": {"name": "c"}}, {"secretRef": {"name": name}}]),
        )
    };
    let mounted = |name: &str| {
        with_volume(json!({"name": "v", "secret": {"secretName": name, "items": items}}))
    };

    // dev-session-token is the dev session's own long-lived API token.
    for name in ["dev-session-token", "launcher-credential", ""] {
        for pod in [
            mounted(name),
            projected(name),
            env("containers", name),
            env("initContainers", name),
            env_from(name),
        ] {
            assert_eq!(
                bind_factory_pod(&pod, &binding()),
                Err(FactoryPodRefusal::UnreviewedSecret),
                "{pod}"
            );
        }
    }
    for name in FACTORY_SEAT_SECRETS {
        for pod in [
            mounted(name),
            projected(name),
            env("containers", name),
            env("initContainers", name),
        ] {
            assert!(bind_factory_pod(&pod, &binding()).is_ok(), "{pod}");
        }
        // Whole, as the machine token's rotating slots need: every reviewed
        // Secret but the one a person filled.
        let whole = with_volume(json!({"name": "v", "secret": {"secretName": name}}));
        for pod in [whole, env_from(name)] {
            let want = (name == "forge-read").then_some(FactoryPodRefusal::MoreThanTheToken);
            assert_eq!(bind_factory_pod(&pod, &binding()).err(), want, "{pod}");
        }
    }
    // A Secret reference that names nothing is not a reviewed one.
    assert_eq!(
        bind_factory_pod(
            &with_volume(json!({"name": "v", "secret": {"optional": true}})),
            &binding()
        ),
        Err(FactoryPodRefusal::UnreviewedSecret)
    );
}

#[test]
fn the_forges_read_token_is_given_by_its_one_key_and_never_more() {
    let env = template_with(
        "/spec/containers/0",
        "env",
        json!([{"name": "T", "valueFrom": {"secretKeyRef": {"name": "forge-read", "key": "k"}}}]),
    );
    let mut given = vec![env];
    // An empty list is the API's word for every key.
    for items in [
        json!(null),
        json!([]),
        json!([{"key": "kubeconfig", "path": "token"}]),
        json!([{"key": "token", "path": "token"}, {"key": "kubeconfig", "path": "k"}]),
        json!("token"),
    ] {
        given.push(with_volume(json!({"name": "v", "secret": {
            "secretName": "forge-read", "items": items
        }})));
        given.push(with_volume(json!({"name": "v", "projected": {"sources": [
            {"secret": {"name": "forge-read", "items": items}}
        ]}})));
    }
    for pod in given {
        assert_eq!(
            bind_factory_pod(&pod, &binding()),
            Err(FactoryPodRefusal::MoreThanTheToken),
            "{pod}"
        );
    }
}

#[test]
fn a_volume_nobody_reviewed_for_a_seat_is_refused() {
    for volume in [
        json!({"name": "v", "hostPath": {"path": "/var/lib/kubelet"}}),
        json!({"name": "v", "csi": {"driver": "secrets-store.csi.k8s.io"}}),
        json!({"name": "v", "ephemeral": {"volumeClaimTemplate": {}}}),
        json!({"name": "v", "persistentVolumeClaim": {"claimName": "boss-conductor-home"}}),
        json!({"name": "v", "projected": {"sources": [{"podCertificate": {"signerName": "s"}}]}}),
        json!({"name": "v", "projected": {}}),
        // Two sources in one volume, and none: neither says what it is.
        json!({"name": "v", "emptyDir": {}, "hostPath": {"path": "/"}}),
        json!({"name": "v"}),
        json!("v"),
    ] {
        assert_eq!(
            bind_factory_pod(&with_volume(volume.clone()), &binding()),
            Err(FactoryPodRefusal::UnreviewedVolume),
            "{volume}"
        );
    }
    let not_a_list = template_with("/spec", "volumes", json!({"name": "v"}));
    assert_eq!(
        bind_factory_pod(&not_a_list, &binding()),
        Err(FactoryPodRefusal::UnreviewedVolume)
    );
    for volume in [
        json!({"name": "v", "emptyDir": {}}),
        json!({"name": "v", "configMap": {"name": "c"}}),
        json!({"name": "v", "downwardAPI": {"items": []}}),
        json!({"name": "v", "persistentVolumeClaim": {"claimName": FACTORY_SEAT_CLAIM}}),
    ] {
        assert!(
            bind_factory_pod(&with_volume(volume.clone()), &binding()).is_ok(),
            "{volume}"
        );
    }
}

#[test]
fn a_pod_that_shares_its_node_is_refused() {
    for key in ["hostNetwork", "hostPID", "hostIPC"] {
        for value in [json!(true), json!("true")] {
            assert_eq!(
                bind_factory_pod(&template_with("/spec", key, value), &binding()),
                Err(FactoryPodRefusal::SharesTheNode),
                "{key}"
            );
        }
        assert!(bind_factory_pod(&template_with("/spec", key, json!(false)), &binding()).is_ok());
    }
    for list in ["containers", "initContainers"] {
        for (context, shares) in [
            (json!({"privileged": true}), true),
            (json!({"capabilities": {"add": ["SYS_ADMIN"]}}), true),
            (json!({"capabilities": {"add": "ALL"}}), true),
            (
                json!({
                    "privileged": false,
                    "allowPrivilegeEscalation": false,
                    "capabilities": {"add": [], "drop": ["ALL"]}
                }),
                false,
            ),
        ] {
            let pod = template_with(
                "/spec",
                list,
                json!([{"name": "executor", "securityContext": context}]),
            );
            let bound = bind_factory_pod(&pod, &binding());
            if shares {
                assert_eq!(bound, Err(FactoryPodRefusal::SharesTheNode), "{pod}");
            } else {
                assert!(bound.is_ok(), "{pod}");
            }
        }
    }

    for list in ["containers", "initContainers"] {
        let pod = template_with(
            "/spec",
            list,
            json!([{
                "name": "executor",
                "securityContext": confined(),
                "ports": [{"containerPort": 22}, {"containerPort": 22, "hostPort": 22}]
            }]),
        );
        assert_eq!(
            bind_factory_pod(&pod, &binding()),
            Err(FactoryPodRefusal::SharesTheNode),
            "{pod}"
        );
    }
}

#[test]
fn a_container_confined_less_than_a_seat_is_refused() {
    let with = |list: &str, context: Value| {
        template_with(
            "/spec",
            list,
            json!([{"name": "executor", "securityContext": context}]),
        )
    };
    let changed = |key: &str, value: Value| {
        let mut context = confined();
        context[key] = value;
        context
    };
    for list in ["containers", "initContainers"] {
        for context in [
            json!(null),
            json!({"capabilities": {"drop": ["ALL"]}}),
            json!({"allowPrivilegeEscalation": false}),
            changed("allowPrivilegeEscalation", json!(true)),
            changed("capabilities", json!({"drop": ["NET_RAW"]})),
            changed("seccompProfile", json!({"type": "Unconfined"})),
            changed("appArmorProfile", json!({"type": "Unconfined"})),
            changed("seLinuxOptions", json!({"type": "spc_t"})),
            changed("procMount", json!("Unmasked")),
        ] {
            let pod = with(list, context);
            assert_eq!(
                bind_factory_pod(&pod, &binding()),
                Err(FactoryPodRefusal::LessConfined),
                "{pod}"
            );
        }
    }
    // The pod's own settings reach every container that names none.
    let runtime = json!({"type": "RuntimeDefault"});
    for context in [
        json!(null),
        json!({"seccompProfile": {"type": "Unconfined"}}),
        json!({"seccompProfile": runtime, "seLinuxOptions": {"type": "spc_t"}}),
        json!({"seccompProfile": runtime, "appArmorProfile": {"type": "Unconfined"}}),
        json!({"seccompProfile": runtime, "sysctls": [{"name": "s", "value": "1"}]}),
    ] {
        let pod = template_with("/spec", "securityContext", context);
        assert_eq!(
            bind_factory_pod(&pod, &binding()),
            Err(FactoryPodRefusal::LessConfined),
            "{pod}"
        );
    }
    let annotated = template_with(
        "/metadata",
        "annotations",
        json!({"container.apparmor.security.beta.kubernetes.io/executor": "unconfined"}),
    );
    assert_eq!(
        bind_factory_pod(&annotated, &binding()),
        Err(FactoryPodRefusal::LessConfined)
    );

    // Who it runs as is the template's to say, and so is a profile of the
    // container's own.
    let mut own = with(
        "containers",
        json!({
            "allowPrivilegeEscalation": false,
            "capabilities": {"drop": ["ALL"]},
            "seccompProfile": runtime,
            "readOnlyRootFilesystem": true,
            "runAsUser": 0
        }),
    );
    own["spec"]["securityContext"] = json!({"runAsUser": 0, "fsGroup": 1500});
    assert!(bind_factory_pod(&own, &binding()).is_ok(), "{own}");
}

/// `template()` whose executor mounts the seats' volume as `mounts` say.
fn with_folders(list: &str, mounts: Value) -> Value {
    let mut pod = with_volume(
        json!({"name": "work", "persistentVolumeClaim": {"claimName": FACTORY_SEAT_CLAIM}}),
    );
    if list == "initContainers" {
        pod["spec"][list] = json!([{"name": "first", "securityContext": confined()}]);
    }
    pod["spec"][list][0]["volumeMounts"] = mounts;
    pod
}

#[test]
fn a_seat_is_given_its_own_agents_login_and_the_folders_the_template_names() {
    let tools = json!({
        "name": "work", "mountPath": "/work/tools", "subPath": "tools", "readOnly": true
    });
    for (actor, home) in [("agent-codex", ".codex"), ("agent-claude-b", ".claude-b")] {
        let seat = RootBinding {
            actor: ActorId::RegisteredAgent(actor.into()),
            ..binding()
        };
        let login = json!({
            "name": "work",
            "mountPath": format!("/work/home/{home}"),
            "subPath": format!("home/{home}"),
            "readOnly": false
        });
        let bound = bind_factory_pod(&with_folders("containers", json!([tools])), &seat).unwrap();
        let containers = &bound["spec"]["containers"];
        assert_eq!(containers[0]["volumeMounts"], json!([tools, login]));
        assert_eq!(containers[1], template()["spec"]["containers"][1]);
    }
}

#[test]
fn a_seat_whose_agent_has_no_one_login_home_of_its_own_is_refused() {
    let login = |actor, home| SeatLogin { actor, home };
    let codex = login("agent-codex", ".codex");
    let claude = login("agent-claude", ".claude");
    for logins in [
        vec![],
        vec![claude],
        vec![codex, codex],
        vec![codex, login("agent-codex", ".codex-2")],
        // Another agent's login under this agent's name.
        vec![login("agent-codex", ".claude"), claude],
        vec![login("agent-codex", "")],
        vec![login("agent-codex", ".")],
        vec![login("agent-codex", "..")],
        vec![login("agent-codex", "../.ssh")],
        vec![login("agent-codex", ".config/boss")],
    ] {
        for pod in [template(), with_folders("containers", json!([]))] {
            assert_eq!(
                super::bind_factory_pod(&pod, &binding(), &logins),
                Err(FactoryPodRefusal::NoLoginHome),
                "{logins:?}"
            );
        }
    }
    assert!(super::bind_factory_pod(&template(), &binding(), &[claude, codex]).is_ok());
}

#[test]
fn more_of_the_seats_volume_than_the_reviewed_folders_is_refused() {
    let mount = |path: &str, folder: Value, read_only: Value| json!({"name": "work", "mountPath": path, "subPath": folder, "readOnly": read_only});
    let mut expanded = mount("/work/tools", json!("tools"), json!(true));
    expanded["subPathExpr"] = json!("$(FOLDER)");
    for list in ["containers", "initContainers"] {
        for refused in [
            json!({"name": "work", "mountPath": "/work"}),
            json!({"name": "work", "mountPath": "/work", "readOnly": true}),
            mount("/work", json!(""), json!(true)),
            mount("/work/home", json!("home"), json!(true)),
            mount("/work/.ssh", json!(".ssh"), json!(true)),
            mount("/work/ssh", json!("ssh"), json!(true)),
            // Not even the seat's own login: the binding chooses it.
            mount("/work/home/.codex", json!("home/.codex"), json!(false)),
            mount("/work/tools", json!("tools/../.ssh"), json!(true)),
            // A reviewed folder at another path, writable, or silent.
            mount("/work/code", json!("boss"), json!(true)),
            mount("/work/tools", json!("tools"), json!(false)),
            mount("/work/tools", json!("tools"), json!(null)),
            expanded.clone(),
        ] {
            let pod = with_folders(list, json!([refused]));
            assert_eq!(
                bind_factory_pod(&pod, &binding()),
                Err(FactoryPodRefusal::UnreviewedFolder),
                "{list} {refused}"
            );
        }
        for (folder, writable) in FACTORY_SEAT_FOLDERS {
            let reviewed = mount(&format!("/work/{folder}"), json!(folder), json!(!writable));
            let pod = with_folders(list, json!([reviewed]));
            assert!(
                bind_factory_pod(&pod, &binding()).is_ok(),
                "{list} {folder}"
            );
        }
    }
}
