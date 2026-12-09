//! THE TRUST-AREA LIST IS COMPILED INTO boss-jobs (backlog 6986138a,
//! design a1ccfebb D1).
//!
//! The admission tag registry (e5c3ed96, design 187ab077 D3) serves the
//! trust area as one of its six kinds, and its values are the rows of
//! `infra/platform/trust-areas.toml` — the one list `boss triage
//! --trust-boundary` and `boss mark` already check a mark against. D1
//! decided the jobs API compiles that file in, as it already compiles
//! superseded-areas.toml and handoffs.toml, rather than load it at run
//! time: a bad list then fails at the car's gate, never at boot as a
//! dark system of record or a silent empty list.
//!
//! What this pins: the compiled copy parses, is not empty, and is the
//! same list the file in this tree declares — so the compiled reader and
//! boss-cli's worktree reader (which parses through the same function)
//! cannot read two different lists out of one file.

use boss_jobs::trust_areas;

#[test]
fn the_compiled_trust_areas_are_the_rows_of_the_one_list() {
    let compiled = trust_areas::compiled().expect("the compiled trust-area list parses");
    assert!(
        !compiled.is_empty(),
        "{} compiled in with no area",
        trust_areas::TRUST_AREAS_PATH
    );
    let text =
        std::fs::read_to_string(boss_testing::repo_root().join(trust_areas::TRUST_AREAS_PATH))
            .expect("the trust-area list is in the tree");
    assert_eq!(
        compiled,
        trust_areas::areas(&text).expect("the tree's trust-area list parses"),
        "the compiled list is the tree's list"
    );
}

#[test]
fn a_list_with_no_area_is_refused_never_read_as_empty() {
    let err = trust_areas::areas("# nothing declared\n").expect_err("an empty list is refused");
    assert!(err.contains("declares no [[area]] row"), "{err}");
    assert!(trust_areas::areas("[[area]]\nname = 1\n").is_err());
}
