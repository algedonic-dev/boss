//! The token every gate clones with, Secret boss-dev/forge-read, is a
//! READ-ONLY token of boss-reader that the credential broker mints
//! (design 6061e46a, question Q1, David 2026-12-16; backlog 9723009a).
//! Until then it was placed by hand, with no registry row, and the tree's
//! own notes said it might hold a site admin's write token.
//!
//! ONE rule declares it, not two: every consumer is a Secret mount, so
//! the value is delivered the moment it is installed and no host's record
//! stands between the proof and the revoke
//! (`boss_gcp_root_tree_token_rules.rs` is the off-host shape).
//!
//! Two copies of its facts live elsewhere and are held equal here
//! (CLAUDE.md §9a): the broker's grant on the one Secret, and the registry
//! row the tree carries for the operator to publish. And it shares
//! boss-reader's token ledger with root's tree token on boss-gcp, so each
//! must spare the other.

use std::collections::BTreeSet;

use boss_dispatcher::rules::registry::{RawRegistry, RawRule, parse_raw_path};
use boss_jobs::credentials::seed::parse_credentials_toml;
use boss_testing::{dispatcher_rules_dir, repo_root};

const ROTATE: &str = "broker-rotates-the-forge-read-token";
/// The repository-read proof: a read token is proven by reading the
/// repository it exists to clone.
const HANDLER: &str = "credential.rotate.forgejo";
/// Every handler that mints a token of a forge user: instances of each
/// one's credentials are in the ledger a forgejo revoke reads.
const FORGEJO_HANDLERS: [&str; 2] = [HANDLER, "credential.rotate.forgejo-registry"];
const CREDENTIAL: &str = "forge-read";
const DECLARATION: &str = "infra/cluster/forge-read-declaration.toml";
const BROKER_MANIFEST: &str = "infra/cluster/manifests/boss-credential-broker.yaml";

fn rules() -> RawRegistry {
    parse_raw_path(dispatcher_rules_dir()).expect("parse the rule directory")
}

fn rotate(reg: &RawRegistry) -> &RawRule {
    reg.rules
        .iter()
        .find(|r| r.name == ROTATE)
        .unwrap_or_else(|| panic!("rule {ROTATE} is in the authored directory"))
}

/// The rules that mint or revoke a token of a forge user.
fn forgejo_rules(reg: &RawRegistry) -> Vec<&RawRule> {
    reg.rules
        .iter()
        .filter(|r| {
            r.do_steps
                .first()
                .is_some_and(|s| FORGEJO_HANDLERS.contains(&s.handler.as_str()))
        })
        .collect()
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

fn spared(rule: &RawRule) -> BTreeSet<String> {
    literal(rule, "spare")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn the_gates_read_token_is_minted_for_boss_reader_when_its_rotation_is_signed() {
    let reg = rules();
    let rotate = rotate(&reg);
    assert_eq!(
        rotate.on_event.as_deref(),
        Some("step.done.credential-rotation"),
        "it fires on a signed scope step and on nothing else"
    );
    assert!(
        rotate.schedule.is_none(),
        "no clock mints it: declaring the credential rotates nothing"
    );
    assert_eq!(
        rotate.when.as_deref(),
        Some(r#"subject_id = "forge-read" AND workflow_kind = "rotate-a-credential""#)
    );
    assert_eq!(rotate.do_steps.len(), 1, "one handler");
    assert_eq!(rotate.do_steps[0].handler, HANDLER);

    assert_eq!(literal(rotate, "secret_namespace"), "boss-dev");
    assert_eq!(literal(rotate, "secret_name"), CREDENTIAL);
    assert_eq!(literal(rotate, "secret_key"), "token");
    // Not david, a Forgejo site admin whose read:repository token reads
    // every repository on the forge (design 0af333ee).
    assert_eq!(literal(rotate, "forge_user"), "boss-reader");
    assert_eq!(
        literal(rotate, "scopes"),
        "read:repository",
        "a gate clones; a branch's own code can read this value during its gate \
         (backlog ba255e0e), so it must never write"
    );
    assert_eq!(literal(rotate, "verify_repo"), "david/boss");
    assert!(
        !rotate.do_steps[0].args.contains_key("delivery"),
        "every consumer mounts the Secret, which is the handler's default"
    );
    let others: Vec<&str> = reg
        .rules
        .iter()
        .filter(|r| r.name != ROTATE)
        .filter(|r| {
            r.when
                .as_deref()
                .is_some_and(|w| w.contains(r#"subject_id = "forge-read""#))
        })
        .map(|r| r.name.as_str())
        .collect();
    assert!(
        others.is_empty(),
        "nothing else fires on this credential's packets: {others:?}"
    );
}

#[test]
fn the_spared_tokens_are_every_other_declared_holder() {
    let reg = rules();
    let inventory: toml::Value =
        toml::from_str(&read("infra/platform/forge-tokens.toml")).expect("the inventory parses");
    let mut want: BTreeSet<String> = inventory["token"]
        .as_array()
        .expect("[[token]] rows")
        .iter()
        .filter(|t| t["consumer"].as_str() != Some("UNKNOWN"))
        .map(|t| t["name"].as_str().expect("a name").to_string())
        .collect();
    want.extend(
        forgejo_rules(&reg)
            .into_iter()
            .map(|r| literal(r, "secret_name"))
            .filter(|secret| secret != CREDENTIAL)
            .map(|secret| format!("{secret}-*")),
    );
    assert!(
        want.contains("boss-gcp-root-tree-token-*"),
        "control: the other token of boss-reader is a declared holder: {want:?}"
    );
    assert_eq!(
        spared(rotate(&reg)),
        want,
        "{ROTATE}'s `spare` must name every token another consumer is declared to hold"
    );
}

/// The other direction: a rotation of any other forge token must not be
/// able to revoke the one every gate clones with. boss-gcp's read token
/// is the near case, because it is in the same account's ledger.
#[test]
fn every_other_forgejo_rotation_spares_the_gates_read_token() {
    let reg = rules();
    let mine = format!("{CREDENTIAL}-*");
    let others: Vec<&RawRule> = forgejo_rules(&reg)
        .into_iter()
        .filter(|r| literal(r, "secret_name") != CREDENTIAL)
        .collect();
    assert!(
        others
            .iter()
            .filter(|r| literal(r, "forge_user") == "boss-reader")
            .count()
            >= 2,
        "control: boss-gcp's read token, its rotation and its delivery twin, shares the ledger"
    );
    for r in others {
        assert!(
            spared(r).contains(&mine),
            "{}: its `spare` must name {mine}, or a rotation of it could revoke the token \
             every gate clones with",
            r.name
        );
    }
}

/// The grant is this one Secret, read and patched, to the broker alone.
/// That the Role exists and is bound is held for every broker rule by
/// boss-testing's a_declared_broker_secret_is_created_empty.rs; what is
/// held here is that it reaches nothing else.
#[test]
fn the_brokers_grant_names_the_one_secret_and_no_other() {
    let manifest = read(BROKER_MANIFEST);
    let roles: Vec<&str> = manifest
        .split("\n---")
        .filter(|d| d.contains("\nkind: Role\n"))
        .filter(|d| {
            d.lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .any(|l| l.contains("resourceNames:") && l.contains(CREDENTIAL))
        })
        .collect();
    assert_eq!(roles.len(), 1, "one Role grants {CREDENTIAL}");
    let role = roles[0];
    assert!(
        role.contains("  name: credential-broker-forge-read\n")
            && role.contains("  namespace: boss-dev\n"),
        "{role}"
    );
    let grant: Vec<&str> = role
        .lines()
        .skip_while(|l| *l != "rules:")
        .skip(1)
        .map(str::trim)
        .collect();
    assert_eq!(
        grant,
        [
            "- apiGroups: [\"\"]",
            "resources: [secrets]",
            "resourceNames: [forge-read]",
            "verbs: [get, patch]",
        ],
        "one rule: this Secret, read and patched, and nothing else in the namespace"
    );
}

/// The registry row the rotation door demands, as the tree carries it for
/// the operator to publish (`boss tenant publish` in the instance
/// repository): it parses as the registry's own loader parses it, and it
/// is the rule's credential. That it names every workload that mounts the
/// Secret is a tree-wide fact, held by boss-testing's
/// the_gates_read_token_names_every_mount.rs.
#[test]
fn the_declared_registry_row_is_the_rules_credential() {
    let text = read(DECLARATION);
    let rows = parse_credentials_toml(&text).unwrap_or_else(|e| panic!("{DECLARATION}: {e}"));
    assert_eq!(
        rows.len(),
        1,
        "one row, appended verbatim to seeds/credentials.toml"
    );
    let row = &rows[0];
    let reg = rules();
    let rotate = rotate(&reg);
    assert_eq!(row.id, CREDENTIAL, "the rule's `when` names this id");
    assert_eq!(row.kind, "forgejo-access-token");
    // Exactly this: the forge token audit takes a row whose principal
    // contains `david` as one of david's tokens.
    assert_eq!(
        row.principal,
        format!("user {}", literal(rotate, "forge_user"))
    );
    assert_eq!(row.scopes, vec![literal(rotate, "scopes")]);
    assert_eq!(
        row.storage_location,
        format!(
            "k8s Secret {}/{} key {}",
            literal(rotate, "secret_namespace"),
            literal(rotate, "secret_name"),
            literal(rotate, "secret_key")
        ),
        "the row says where the broker writes"
    );
    assert!(!row.consumers.is_empty(), "the row says who reads it");
}
