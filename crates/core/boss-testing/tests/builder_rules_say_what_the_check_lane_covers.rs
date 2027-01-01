//! The builder rules send a builder to the shared check lane, say when it
//! is there to be asked, and say what a pass there leaves unproven
//! (backlog 0ce148fc, its car 2).
//!
//! WHY A PIN. The rules reach a builder from the checkout it is briefed
//! from, and the `checks` row reaches the record when a train converges, so
//! neither can be ordered after the other. The rule therefore names what to
//! read first, and what it names has to be what the shipped row says. And a
//! lane pass was measured to say less than it looks: on 2026-12-15 a
//! boss-jobs check built none of the 156 test files behind its `postgres`
//! feature (run b80f6165). Each claim of the rule is held to the file that
//! makes it true (CLAUDE.md §9a).

use boss_testing::repo_root;

fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The rule's own paragraph.
fn lane_rule() -> String {
    let rules = read("infra/platform/documents/builder-rules.md");
    let mut found = rules
        .lines()
        .filter(|line| line.starts_with("THE SHARED CHECK LANE"));
    let rule = found.next().expect("builder-rules.md has the lane's rule");
    assert_eq!(found.next(), None, "one paragraph states the lane's rule");
    rule.to_string()
}

fn says(rule: &str, what: &str) {
    assert!(rule.contains(what), "the lane's rule must say {what:?}");
}

#[test]
fn the_rule_asks_through_the_conductor_on_a_branch_that_is_not_the_cars() {
    let rule = lane_rule();
    says(
        &rule,
        "`BOSS_AGENT_RUN=<your run id> boss check check/<run8> --ask`",
    );
    says(&rule, "push origin HEAD:check/<run8>`");
    // The verb's own word for a check that judged nothing.
    let verb = read("crates/orchestrators/boss-cli/src/check.rs");
    assert!(verb.contains("const NOT_JUDGED_EXIT: i32 = 75;"));
    says(&rule, "Exit 75 is NOT JUDGED, never a red and never a pass");
}

/// A builder asks only when the live row seats the lane beside workers.
/// The temporary w-2 placement leaves builders on their workers.
#[test]
fn the_rule_waits_for_the_row_that_seats_the_lane() {
    let rule = lane_rule();
    let row: toml::Value =
        toml::from_str(&read("infra/platform/stations/checks.toml")).expect("checks.toml parses");
    let row = &row["station"][0];
    let seats: Vec<&String> = row["host_budgets"]
        .as_table()
        .expect("the row budgets a host")
        .keys()
        .collect();
    let read_first = rule
        .find("`boss-api GET /api/stations/checks/versions`")
        .expect("the rule names the read that shows the lane is there");
    let ask = rule.find("boss check check/<run8> --ask").expect("the ask");
    assert!(read_first < ask, "the read comes before the ask");
    says(
        &rule,
        "ask only if the `active` row's `host_budgets` names `host:w-1`",
    );
    says(&rule, "until then use the worker");
    let from: i64 = rule
        .split("(version ")
        .nth(1)
        .and_then(|rest| rest.split(" or later)").next())
        .and_then(|n| n.parse().ok())
        .expect("the rule names the first version to ask under");
    let shipped = row["version"].as_integer().expect("a version");
    match seats.as_slice() {
        [seat] if seat.as_str() == "host:w-1" => {
            assert!(
                from <= shipped,
                "the rule waits for version {from}, and the tree ships {shipped}"
            );
        }
        [seat] if seat.as_str() == "host:w-2" => {}
        _ => panic!("the row budgets one supported host: {seats:?}"),
    }
}

/// What the rule says a pass leaves out is what the lane leaves out.
#[test]
fn the_rule_says_what_a_pass_does_not_cover() {
    let rule = lane_rule();
    let lane = read("infra/check-lane/run.sh");
    let runs: Vec<&str> = lane
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cargo ") || line.starts_with("bash "))
        .collect();
    assert_eq!(
        runs,
        [
            r#"bash infra/gate.sh --lint 2>&1 | tee "$LOG""#,
            r#"cargo test "${args[@]}" 2>&1 | tee "$LOG""#,
        ],
        "the lane runs something else now: say so in the rule"
    );
    assert!(
        !lane.contains("features"),
        "the lane names features now: say in the rule what a pass covers"
    );
    let jobs: toml::Value =
        toml::from_str(&read("crates/core/boss-jobs/Cargo.toml")).expect("the manifest parses");
    assert_eq!(
        jobs["features"]["default"].as_array().map(Vec::len),
        Some(0),
        "boss-jobs has default features now: its lane pass covers more than the rule says"
    );
    for what in [
        "WHAT A PASS DOES NOT COVER",
        "A boss-jobs pass there ran NONE of its database tests",
        "`wt-cargo test -p boss-jobs --all-features",
        "Its tests never replace the pre-flight (rule 16) or the gate (rule 7).",
    ] {
        says(&rule, what);
    }
}

/// The lane's pre-flight is rule 16's command, and the rule sends a builder
/// to it with what it leaves to the gate (item 7bfa8db1).
/// The rule names the pre-flight and never spells its command: only the
/// `{{invariant:pre-flight}}` quote may (gate 6d4be6c1, boss-cli
/// `the_builder_document_quotes_the_preflight_door`).
#[test]
fn the_rule_says_what_the_lanes_pre_flight_is_and_is_not() {
    let rule = lane_rule();
    for what in [
        "`BOSS_AGENT_RUN=<your run id> boss check check/<run8> --ask --pre-flight`",
        "it runs rule 16's pre-flight over the pushed commit",
        "the result's `check` says `pre-flight`",
        "run rule 16's in your worker as well and gate on that one",
        "WHAT ITS PASS DOES NOT COVER: the build, the suites and every test that opens a database",
        "It never replaces the gate (rule 7).",
    ] {
        says(&rule, what);
    }
    let verb = read("crates/orchestrators/boss-cli/src/check.rs");
    let width: u64 = verb
        .split("const PRE_FLIGHT_JOBS: u64 = ")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .and_then(|n| n.parse().ok())
        .expect("check.rs states the pre-flight's width");
    says(&rule, &format!("{width} jobs wide"));
    // What the rule leaves to the gate, gate.sh leaves to it too.
    let gate = read("infra/gate.sh");
    assert!(
        gate.contains("the build and the test suites are still unproven — this is NOT a gate.")
    );
}
