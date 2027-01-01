//! The pool runners are source only until David signs their activation
//! (item 1f4cccc9, decision_20261209T1646Z_david_runner_option_b: "Activation
//! (boot wiring on, robots starting) stays a separate act David signs").
//!
//! The switch is each row's `switch` column in infra/dev/build-runners.tsv:
//! a runner is made only by `Runner::from_checkout`, which reads that file
//! and refuses a row that is not `on` here and on origin/main, so no caller
//! can switch a row on in memory (review 650f860c F2) or by an edit that
//! has not landed (review c284f71d A2). This pin holds every row `off` and the
//! boot wiring clear of the file, so turning a pool on is a reviewed car
//! that changes this pin with the row.

use boss_jobs::build_pool_runner::{Cli, NotOn, RUNNERS_FILE, Runner, Switch, parse_rows};
use boss_testing::repo_root;

#[test]
fn the_pool_runners_ship_switched_off() {
    let text = std::fs::read_to_string(repo_root().join(RUNNERS_FILE)).unwrap();
    let rows = parse_rows(&text).unwrap();
    assert!(!rows.is_empty(), "{RUNNERS_FILE} declares no runner");
    for row in &rows {
        assert_eq!(row.switch, Switch::Off, "{} ships switched on", row.pool);
        assert_eq!(
            Runner::from_checkout(&repo_root(), &row.pool).err(),
            Some(NotOn::SwitchedOff {
                pool: row.pool.clone()
            }),
            "{}",
            row.pool
        );
    }

    // 59d3cd97 Q1: a Codex runner and a Claude runner. How many robots
    // each keeps is the build station's reservation in its pool, read
    // off the record (b261d5c1), so this file and this pin name no count.
    let runners = |cli| rows.iter().filter(|row| row.cli == cli).count();
    assert_eq!((runners(Cli::Codex), runners(Cli::Claude)), (1, 1));

    // Nothing that runs on boot names the runner or its rows.
    for boot in [
        "infra/dev/dev-session.sh",
        "infra/dev/factory-loop.sh",
        "infra/cluster/manifests/boss-dev.yaml",
    ] {
        let wiring = std::fs::read_to_string(repo_root().join(boot)).unwrap();
        for name in ["build-runners", "build_pool_runner"] {
            assert!(!wiring.contains(name), "{boot} names {name}");
        }
    }
}
