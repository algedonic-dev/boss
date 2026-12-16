//! The first lifecycle observer credential is DECLARED, and every copy of
//! its declaration agrees (backlog 7bfa8db1; design 38d4db5b Q1, answered
//! as proposed by David 2026-12-08 14:47Z; CLAUDE.md §9a).
//!
//! The broker's `credential.rotate.lifecycle-observer` handler landed as
//! source nothing called (car 18779b0d). What makes it callable is data,
//! and the data lives in four places that must say the same thing:
//!
//! - the dispatcher rule, whose args ARE the declaration the handler
//!   parses (adapter, Secret, registry id) and whose `when` is the one
//!   Subject a rotation packet is opened on, of the one protocol kind;
//! - the handler's own constants — its registered name, the registry kind
//!   it demands, the slot keys it writes — read here from the handler
//!   module, never retyped;
//! - the observer credential door's grammar and principal
//!   (`boss_jobs::observer_credential`, `boss_jobs::runner_credential::slot_of`):
//!   an adapter the door would never read a slot of can never be minted
//!   for, and the row's principal is the one the door resolves;
//! - the registry row, carried in the tree for the operator to publish
//!   (a registry row is instance data: `docs/tenant-contract.md`,
//!   "Credentials are declared, never carried"), which the handler
//!   requires before it mints anything.
//!
//! The Role that lets the broker write the Secret by name is pinned by
//! `a_declared_broker_secret_is_created_empty.rs`, and the binary's
//! registration by `cascade.rs`'s roster pins; this file does not repeat
//! them.

use boss_dispatcher::rules::registry::{RawRegistry, RawRule, parse_raw_path};
use boss_dispatcher_handlers::handlers::credential_rotate_lifecycle_observer::{
    HANDLER, REGISTRY_KIND, slot_key,
};
use boss_jobs::credentials::seed::parse_credentials_toml;
use boss_jobs::observer_credential::principal_of;
use boss_jobs::runner_credential::slot_of;
use boss_testing::{dispatcher_rules_dir, repo_root};

/// The first adapter (7bfa8db1 run 8fea2636's engineering call): the
/// factory loop, `infra/dev/factory-loop.sh` — the BOSS-supervised
/// process whose start beside a live interactive session under the same
/// actor is the collision 7bfa8db1 measured.
const FIRST_ADAPTER: &str = "factory-loop";
/// The one Secret every observer credential lives in, one key per
/// adapter and slot — the directory the door reads is its mount.
const SECRET: &str = "lifecycle-observer-credential";
const DECLARATION: &str = "infra/cluster/lifecycle-observer-credential-declaration.toml";

fn rules() -> RawRegistry {
    parse_raw_path(dispatcher_rules_dir()).expect("parse the rule directory")
}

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

fn observer_rules(reg: &RawRegistry) -> Vec<&RawRule> {
    reg.rules
        .iter()
        .filter(|r| r.do_steps.iter().any(|s| s.handler == HANDLER))
        .collect()
}

/// Every rule that hands the handler a declaration fires on a rotation's
/// SCOPE step and nothing else (the handler mints a first credential and
/// refuses every rotation, so there is no delivery twin and no clock), for
/// the one Subject its args name, into the one Secret.
#[test]
fn every_observer_rule_is_one_adapters_scope_firing_into_the_one_secret() {
    let reg = rules();
    let observed = observer_rules(&reg);
    let adapters: Vec<String> = observed.iter().map(|r| literal(r, "adapter")).collect();
    assert!(
        adapters.iter().any(|a| a == FIRST_ADAPTER),
        "control: a rule declares the {FIRST_ADAPTER} adapter to {HANDLER}; found {adapters:?}"
    );
    for r in &observed {
        assert_eq!(r.do_steps.len(), 1, "{}: one handler", r.name);
        assert_eq!(
            r.on_event.as_deref(),
            Some("step.done.credential-rotation"),
            "{}: a person's scope step starts a mint, and nothing else does",
            r.name
        );
        assert!(r.schedule.is_none(), "{}: no clock", r.name);
        let adapter = literal(r, "adapter");
        let key = slot_key(&adapter, "current");
        assert_eq!(
            slot_of(&key),
            Some((adapter.as_str(), "current")),
            "{}: adapter {adapter:?} is not a name the observer door reads a slot of",
            r.name
        );
        let credential = literal(r, "credential_id");
        assert_eq!(
            credential,
            format!("{REGISTRY_KIND}-{adapter}"),
            "{}: one registry id per adapter, named after it",
            r.name
        );
        // The Subject AND the protocol: a packet of another kind carrying
        // a credential-rotation step on this Subject is not this
        // protocol's rotation. The handler refuses it too (and a packet
        // that is not real); the rule row is the half that keeps the
        // firing from happening at all (backlog 06e6f8c6, A1 of review
        // b3ed5904; review 5108b4da F2 — this pin used to forbid it).
        assert_eq!(
            r.when.as_deref(),
            Some(
                format!(
                    "subject_id = \"{credential}\" AND workflow_kind = \"rotate-a-credential\""
                )
                .as_str()
            ),
            "{}: fires for this credential's rotate-a-credential packets only",
            r.name
        );
        assert_eq!(literal(r, "secret_namespace"), "boss", "{}", r.name);
        assert_eq!(literal(r, "secret_name"), SECRET, "{}", r.name);
    }
    let mut unique = adapters.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        adapters.len(),
        "one rule per adapter: {adapters:?}"
    );
}

/// Only this handler writes the observer Secret: no other broker rule
/// names it, so no other issuer's slots or provenance can land beside an
/// observer's, and the door's directory holds observer slots alone.
#[test]
fn no_other_handler_is_declared_onto_the_observer_secret() {
    let reg = rules();
    let mut others = Vec::new();
    for r in &reg.rules {
        for s in &r.do_steps {
            if s.handler != HANDLER
                && s.args.get("secret_name").map(String::as_str)
                    == Some(format!("\"{SECRET}\"").as_str())
            {
                others.push(format!("{} ({})", r.name, s.handler));
            }
        }
    }
    assert!(others.is_empty(), "{SECRET} is written by {others:?}");
}

/// The jobs API mounts the observer Secret WHOLE, `optional`, read-only,
/// once, at the directory its observer credential door reads by default
/// (`boss_jobs::observer_credential::DEFAULT_DIR`) — the first of the two
/// readers the registry row waits for (backlog 7bfa8db1; the declaration's
/// "WHY THE ROW WAITS"). Without it the broker's verification by effect,
/// GET /api/jobs/observer-credential, could never resolve a minted value.
/// Whole, because a subPath or an `items:` subset is never refreshed by
/// kubelet and a later adapter's slots must appear without an edit (the
/// runner door's mount, review of 8e5de104 4(a)); `optional`, because the
/// door refuses nothing and the system of record boots without the Secret
/// (DR rule 62dac114). The observer pod's own mount, the second reader, is
/// pinned by boss-testing's `the_factory_observer_reads_only_seat_pods.rs`.
#[test]
fn the_jobs_api_mounts_the_whole_observer_secret_where_the_door_reads() {
    let yaml = std::fs::read_to_string(repo_root().join("infra/cluster/manifests/boss.yaml"))
        .expect("boss.yaml");
    let lines: Vec<&str> = yaml.lines().collect();

    let at = lines
        .iter()
        .position(|l| l.trim() == format!("secretName: {SECRET}"))
        .unwrap_or_else(|| panic!("boss.yaml mounts no volume of Secret {SECRET}"));
    let volume = lines[..at]
        .iter()
        .rev()
        .find_map(|l| l.trim().strip_prefix("- name: "))
        .expect("the volume's name");
    let block: Vec<&str> = lines[at..]
        .iter()
        .take_while(|l| !l.trim_start().starts_with("- ") && !l.trim_start().starts_with('#'))
        .map(|l| l.trim())
        .collect();
    assert!(
        block.contains(&"optional: true"),
        "{volume}: the door refuses nothing, so the system of record boots without the \
         Secret: {block:?}"
    );
    assert!(
        !block.iter().any(|l| l.starts_with("items:")),
        "{volume}: the WHOLE Secret, never an items: subset: {block:?}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.trim() == format!("secretName: {SECRET}"))
            .count(),
        1,
        "one volume of {SECRET} in boss.yaml"
    );

    let mounts: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| l.starts_with(&format!("- {{name: {volume},")))
        .collect();
    assert_eq!(
        mounts.len(),
        1,
        "{volume} is mounted once, on the container running the jobs API: {mounts:?}"
    );
    let mount = mounts[0];
    assert!(
        mount.contains(&format!(
            "mountPath: {},",
            boss_jobs::observer_credential::DEFAULT_DIR
        )),
        "{volume} must be mounted at the observer door's default directory: {mount}"
    );
    assert!(mount.contains("readOnly: true"), "{mount}");
    assert!(
        !mount.contains("subPath"),
        "a subPath mount is never refreshed by kubelet: {mount}"
    );
    // Two doors, two directories: the runner door's mount must not be the
    // observer's, or a runner's slot would read as an observer's (the
    // reason the broker writes a DEDICATED Secret).
    assert_ne!(
        boss_jobs::observer_credential::DEFAULT_DIR,
        boss_jobs::runner_credential::DEFAULT_DIR
    );
}

/// The registry row the handler demands before it mints — the rule's own
/// credential id, of the handler's kind, for the principal the door
/// resolves — parsed by the registry's own loader, naming where the value
/// lives and saying it is pending until its readers exist.
#[test]
fn the_declared_registry_row_is_the_rules_credential_for_the_doors_principal() {
    let text = std::fs::read_to_string(repo_root().join(DECLARATION))
        .unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    let rows = parse_credentials_toml(&text).unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    let raw: toml::Value = toml::from_str(&text).expect("parses");
    assert_eq!(
        raw.as_table().map(|t| t.len()),
        Some(1),
        "nothing but the [[credential]] rows"
    );
    let reg = rules();
    let observed = observer_rules(&reg);
    assert_eq!(
        rows.len(),
        observed.len(),
        "one row per declared adapter, appended verbatim to seeds/credentials.toml"
    );
    for r in observed {
        let adapter = literal(r, "adapter");
        let id = literal(r, "credential_id");
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("{DECLARATION} declares no row {id} for rule {}", r.name));
        assert_eq!(
            row.kind, REGISTRY_KIND,
            "{id}: the kind the handler demands"
        );
        assert_eq!(
            row.principal,
            principal_of(&adapter),
            "{id}: the principal the observer door resolves its slots to"
        );
        assert!(
            row.storage_location.starts_with(&format!(
                "k8s Secret {}/{} keys {}",
                literal(r, "secret_namespace"),
                literal(r, "secret_name"),
                slot_key(&adapter, "current")
            )),
            "{id}: the row says where the broker writes: {}",
            row.storage_location
        );
        assert!(
            row.notes.starts_with("pending:"),
            "{id}: the row must say nothing reads it yet: {:?}",
            row.notes
        );
    }
    for forbidden in ["value", "token =", "secret ="] {
        assert!(
            !text.contains(&format!("\n{forbidden}")),
            "a declaration never carries `{forbidden}`"
        );
    }
}
