//! The first launcher credential is DECLARED, and every copy of its
//! declaration agrees (backlog 7bfa8db1; design b1a57de0 Q1, option A,
//! answered by David 2026-12-13 14:54Z; CLAUDE.md §9a).
//!
//! The same four places as the observer's
//! (`a_lifecycle_observer_credential_is_declared_once.rs`): the dispatcher
//! rule, the handler's constants, the launcher credential door's grammar,
//! directory and principal, and the registry row carried for the operator
//! to publish. Beside them, the two facts this credential's boundary
//! stands on: the jobs API starts without the Secret, and the Secret is
//! mounted where no seat can read it.
//!
//! The broker's name-scoped Role is pinned by
//! `a_declared_broker_secret_is_created_empty.rs`, and the binary's
//! registration by `cascade.rs`'s roster pins.

use boss_dispatcher::rules::registry::{RawRule, parse_raw_path};
use boss_dispatcher_handlers::handlers::{
    credential_rotate_launcher::{HANDLER, REGISTRY_KIND},
    credential_rotate_lifecycle_observer::slot_key,
};
use boss_jobs::credentials::seed::parse_credentials_toml;
use boss_jobs::launcher_credential::{DEFAULT_DIR, principal_of};
use boss_jobs::runner_credential::slot_of;
use boss_testing::{dispatcher_rules_dir, repo_root};

const ADAPTER: &str = "factory-loop";
const SECRET: &str = "launcher-credential";
const DECLARATION: &str = "infra/cluster/launcher-credential-declaration.toml";
const MANIFESTS: &str = "infra/cluster/manifests";

/// An arg's expr source `"\"boss\""` as the bare literal `boss`.
fn literal(rule: &RawRule, key: &str) -> String {
    let raw = rule.do_steps[0]
        .args
        .get(key)
        .unwrap_or_else(|| panic!("{} declares no `{key}`", rule.name));
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{}: `{key}` is not a string literal: {raw}", rule.name))
        .to_string()
}

fn launcher_rules() -> Vec<RawRule> {
    parse_raw_path(dispatcher_rules_dir())
        .expect("parse the rule directory")
        .rules
        .into_iter()
        .filter(|r| r.do_steps.iter().any(|s| s.handler == HANDLER))
        .collect()
}

/// One rule, for the one adapter decided, fired by a person's scope step
/// on this credential's rotate-a-credential packet and by nothing else.
#[test]
fn the_launcher_rule_is_the_factory_loops_scope_firing_into_its_own_secret() {
    let rules = launcher_rules();
    let [r] = rules.as_slice() else {
        panic!("one rule declares {HANDLER}, found {}", rules.len());
    };
    assert_eq!(r.do_steps.len(), 1);
    assert_eq!(r.on_event.as_deref(), Some("step.done.credential-rotation"));
    assert!(r.schedule.is_none(), "no clock starts a mint");
    assert_eq!(literal(r, "adapter"), ADAPTER);
    assert_eq!(
        slot_of(&slot_key(ADAPTER, "current")),
        Some((ADAPTER, "current")),
        "the launcher door reads this adapter's slots"
    );
    let credential = format!("{REGISTRY_KIND}-{ADAPTER}");
    assert_eq!(literal(r, "credential_id"), credential);
    assert_eq!(
        r.when.as_deref(),
        Some(
            format!("subject_id = \"{credential}\" AND workflow_kind = \"rotate-a-credential\"")
                .as_str()
        )
    );
    assert_eq!(literal(r, "secret_namespace"), "boss");
    assert_eq!(literal(r, "secret_name"), SECRET);
}

/// Only this handler writes the launcher Secret, and this handler writes
/// no other: the observer's value never lands in the launcher door's
/// directory, nor the launcher's in the observer's. No rule copies it into
/// another namespace, where a seat could mount it.
#[test]
fn no_other_handler_writes_the_launcher_secret_and_it_is_copied_nowhere() {
    let want = format!("\"{SECRET}\"");
    let mut writers = Vec::new();
    for r in parse_raw_path(dispatcher_rules_dir()).expect("rules").rules {
        for s in &r.do_steps {
            if s.handler == HANDLER || s.args.get("secret_name") == Some(&want) {
                writers.push((s.handler.clone(), s.args.get("secret_name").cloned()));
                assert!(!s.args.contains_key("also_in_namespaces"), "{}", r.name);
            }
        }
    }
    assert_eq!(writers, [(HANDLER.to_string(), Some(want))]);
}

/// THE JOBS API STARTS WITHOUT THE SECRET. Kubelet holds a pod in
/// ContainerCreating for a missing Secret volume unless it is `optional`,
/// and the converge creates declared Secrets only after the roll, so the
/// first deploy that carries this mount finds no Secret: required, it
/// would keep the system of record down. `optional` mounts an empty
/// directory, in which the door resolves no one
/// (`boss_jobs::launcher_credential`'s own tests). Mounted whole (a
/// subPath or an `items:` subset is never refreshed), read-only, once, at
/// the directory the door reads by default.
#[test]
fn the_jobs_api_mounts_the_launcher_secret_optionally_where_the_door_reads() {
    let path = repo_root().join(MANIFESTS).join("boss.yaml");
    let yaml = std::fs::read_to_string(path).expect("boss.yaml");
    let of = |needle: &str| -> Vec<&str> {
        yaml.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#') && l.contains(needle))
            .collect()
    };
    assert_eq!(
        of(&format!("secretName: {SECRET},")),
        [format!(
            "secret: {{secretName: {SECRET}, optional: true, defaultMode: 0400}}"
        )],
        "one whole, optional volume"
    );
    assert_eq!(
        of(&format!("name: {SECRET}")),
        [
            format!("- name: {SECRET}"),
            format!("- {{name: {SECRET}, mountPath: {DEFAULT_DIR}, readOnly: true}}"),
        ],
        "one volume and one read-only mount of it, at the door's directory"
    );
    for other in [
        boss_jobs::observer_credential::DEFAULT_DIR,
        boss_jobs::runner_credential::DEFAULT_DIR,
        boss_core::machine_token::DEFAULT_TOKEN_DIR,
    ] {
        assert_ne!(DEFAULT_DIR, other, "each door reads its own directory");
    }
}

/// No manifest but the jobs API's pod and the broker's grant names the
/// Secret, so no seat, and nothing in boss-dev, is given it. The launcher
/// itself is a later car, and extends this list when it lands.
#[test]
fn no_other_manifest_names_the_launcher_secret() {
    let mut named: Vec<String> = std::fs::read_dir(repo_root().join(MANIFESTS))
        .expect("the manifests")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.is_file())
        .filter(|p| {
            std::fs::read_to_string(p)
                .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
                .contains(SECRET)
        })
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    named.sort();
    assert_eq!(named, ["boss-credential-broker.yaml", "boss.yaml"]);
}

/// The registry row the handler demands before it mints: the rule's
/// credential, of the handler's kind, for the principal the door resolves,
/// saying it is pending until something presents it.
#[test]
fn the_declared_registry_row_is_the_rules_credential_for_the_doors_principal() {
    let text = std::fs::read_to_string(repo_root().join(DECLARATION))
        .unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    let rows = parse_credentials_toml(&text).unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    let rules = launcher_rules();
    let ([row], [rule]) = (rows.as_slice(), rules.as_slice()) else {
        panic!("one row for one rule: {} and {}", rows.len(), rules.len());
    };
    assert_eq!(row.id, literal(rule, "credential_id"));
    assert_eq!(row.kind, REGISTRY_KIND);
    assert_eq!(row.principal, principal_of(ADAPTER));
    assert!(
        row.storage_location.starts_with(&format!(
            "k8s Secret boss/{SECRET} keys {}",
            slot_key(ADAPTER, "current")
        )),
        "{}",
        row.storage_location
    );
    assert!(row.notes.starts_with("pending:"), "{}", row.notes);
    for forbidden in ["value", "token =", "secret ="] {
        assert!(
            !text.contains(&format!("\n{forbidden}")),
            "a declaration never carries `{forbidden}`"
        );
    }
}
