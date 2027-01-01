//! The decision record keeps the VSM mapping: the code that spoke it is
//! gone.
//!
//! `boss-cybernetics` was the only code that named the Viable System
//! Model's levels. It has left the tree, so the record is the only copy
//! of which BOSS concept plays each one (backlog 6872efd4). Until then
//! this file also ordered the two changes; that arm went with the crate
//! (backlog 9458ceef).
//!
//! Stafford Beer is the namesake and CLAUDE.md puts cybernetics first
//! among the three founding lineages. Retiring the only S2
//! implementation without recording what plays S2 is how a founding
//! idea quietly becomes decoration — which is the sharper version of
//! the declared-but-unenforced class the a2358e7c sweep hunts.

//! tree-wide pin — the record must retain the VSM mapping whichever
//! scoped car changes it; running this target does not require running
//! every unrelated boss-testing target (urgent271a2f6e).

use boss_testing::repo_root;

const MAPPING_HEADING: &str = "### The Viable System Model, mapped";

fn decision_record() -> String {
    std::fs::read_to_string(repo_root().join("docs/architecture-decisions.md"))
        .expect("the decision record is readable")
}

#[test]
fn the_record_carries_the_mapping() {
    let text = decision_record();
    assert!(
        text.contains(MAPPING_HEADING),
        "docs/architecture-decisions.md must carry the VSM mapping \
         (heading: {MAPPING_HEADING})"
    );
}

#[test]
fn the_mapping_names_each_level_it_claims_to_map() {
    let text = decision_record();
    let from = text
        .find(MAPPING_HEADING)
        .expect("the mapping section exists");
    // Bounded to the section itself: S1 appears elsewhere in a 2,000
    // line document, so a whole-file search would pass on prose that
    // has nothing to do with this.
    let section = &text[from..];
    let end = section[MAPPING_HEADING.len()..]
        .find("\n## ")
        .map(|i| i + MAPPING_HEADING.len())
        .unwrap_or(section.len());
    let section = &section[..end];
    for level in ["**S1**", "**S2**", "**S3**"] {
        assert!(
            section.contains(level),
            "the mapping must say what plays {level}; a section that \
             names a level without naming its BOSS concept is the \
             decoration this is meant to prevent"
        );
    }
    // The gap is load-bearing and must not be quietly dropped: four of
    // the five responsibilities have successors and the inbox does not.
    assert!(
        section.contains("station"),
        "the mapping must name the station as S2's mechanism and as the \
         successor the durable inbox is waiting on (design 8382bbb2)"
    );
}
