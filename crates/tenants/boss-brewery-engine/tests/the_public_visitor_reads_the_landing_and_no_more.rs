//! What a stranger reads of the brewery is two rows of its policy seed
//! (design d9dd9123, backlog 9274e151).
//!
//! The gateway signs a sessionless read of a path this tenant declared in
//! `[gateway] public_reads` as `public:visitor`, role `public-window`, and
//! core grants that role nothing. So a declared read with no grant here is
//! a landing page that answers 403, and a grant beyond the landing's reads
//! is a stranger's. Both are pinned, against the seed's own files.

use boss_policy_client::{Action, Resource, Scope};

fn seeds() -> std::path::PathBuf {
    boss_testing::repo_root().join("examples/brewery/seeds")
}

#[test]
fn the_public_visitor_reads_the_landing_and_no_more() {
    let rules =
        boss_policy_client::seed_loader::load_policy_rules(&seeds().join("policy_rules.toml"))
            .expect("policy_rules.toml");
    let mut got: Vec<(Resource, Action, Scope)> = rules
        .into_iter()
        .filter(|r| r.role == boss_core::roles::PUBLIC_WINDOW_ROLE && r.active)
        .map(|r| (r.resource, r.action, r.scope))
        .collect();
    got.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    assert_eq!(
        got,
        [
            (Resource::job(), Action::Read, Scope::All),
            (Resource::workflow(), Action::Read, Scope::All),
        ],
        "public-window's grants moved: each row is readable by anyone on the internet"
    );
}

/// The grants are for these paths. `/api/events/public-tail` asks no
/// policy: its curated topic list is what bounds it.
#[test]
fn the_grants_are_for_the_reads_this_tenant_declares() {
    let text = std::fs::read_to_string(seeds().join("tenant.toml")).expect("tenant.toml");
    let tenant: toml::Value = toml::from_str(&text).expect("tenant.toml parses");
    let declared: Vec<&str> = tenant["gateway"]["public_reads"]
        .as_array()
        .expect("public_reads")
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert_eq!(
        declared,
        [
            "/api/workflows",
            "/api/jobs/live",
            "/api/events/public-tail"
        ],
        "what a stranger may ask for moved: judge public-window's grants with it"
    );
}
