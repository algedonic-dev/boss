use super::*;

const NAME: &str = "codex-factory";

#[test]
fn only_the_seats_last_line_says_it_started() {
    let judged = |out: &str| judge(NAME, 0, out, "WARNING - a stale copy\n");
    let waited = "seat codex-factory: waiting - identity unconfirmed\n\
                  seat codex-factory: started codex-factory 42 (pass 2: the registry answered)\n";
    assert!(judged("seat codex-factory: started codex-factory 42\n").1);
    assert!(judged(waited).1);
    for no in [
        "",
        "codex-factory 42\n",
        // Another seat's line, and a name this one's begins.
        "seat claude-b-factory: started claude-b-factory 42\n",
        "seat codex-factory-2: started codex-factory-2 42\n",
        "seat codex-factory: not started - codex is not logged in for this seat\n",
        "seat codex-factory: already running - nothing started\n",
        "seat codex-factory: started codex-factory 42\nseat codex-factory: off - x exists\n",
        "seat codex-factory: started codex-factory 42\nseat conductor: waiting - identity unconfirmed\n",
    ] {
        let (said, started) = judged(no);
        assert!(!started && said.contains(NAME), "{no:?}: {said}");
    }
    let (said, _) = judge(NAME, 64, "", "no published seat is named codex-factory\n");
    assert!(said.contains("exited 64") && said.contains("no published seat"));
    assert!(
        !judge(
            NAME,
            64,
            "seat codex-factory: started codex-factory 42\n",
            "",
        )
        .1
    );
}

#[test]
fn only_an_agent_whose_row_is_seated_at_the_company_starts_without_an_order() {
    let agents = json!({"data": [
        {"id": "agent-a", "aliases": ["a@example.test"], "stations": ["engineering", "algedonic"]},
        {"id": "agent-b", "aliases": ["b@example.test"], "stations": ["engineering"]},
        {"id": "agent-c", "aliases": [], "stations": null},
    ]});
    for (who, want) in [
        ("agent-a", true),
        ("a@example.test", true),
        ("agent-b", false),
        ("b@example.test", false),
        ("agent-c", false),
        ("agent-unknown", false),
    ] {
        assert_eq!(seated(&agents, who).unwrap(), want, "{who}");
    }
    assert!(seated(&json!({}), "agent-a").is_err());
}

#[test]
fn a_switch_put_back_is_the_one_moved_and_never_overwrites_a_newer_one() {
    let path = boss_testing::scratch_dir("seat-start-aside").join(NAME);
    std::fs::write(&path, "first").unwrap();
    let aside = Aside::take(&path).unwrap();
    assert!(!path.exists());
    aside.put_back().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");

    let aside = Aside::take(&path).unwrap();
    std::fs::write(&path, "another hand").unwrap();
    aside.put_back().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "another hand");
    let left = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(left, 1, "nothing is left beside the switch");
}

/// A boot that never answers is ended with the shell that would start the
/// seat, before the switch comes back, and the start is not called either way
/// (backlog cfc3be96, review ba9a6eda F1). What had already left that shell, as
/// tmux's own server has, goes on. The control is the same boot, waited for.
#[tokio::test]
async fn a_boot_ended_at_its_limit_starts_nothing_later() {
    let root = boss_testing::scratch_dir("seat-start-limit");
    let dir = root.join("boss/infra/dev");
    boss_testing::create_dir(&dir);
    // The menu's own shape: the seat is started from a shell inside `$( )`.
    boss_testing::write_exec(
        &dir.join("dev-session.sh"),
        r#"#!/bin/bash
cd "$BOSS_DEV_ROOT" || exit 1
setsid bash -c 'sleep 3; touch server' >/dev/null 2>&1 </dev/null &
out=$( (echo $BASHPID >shell; sleep 3; touch started; echo codex-factory 42) </dev/null 2>&1)
echo "seat codex-factory: started $out"
"#,
    );
    let after = |seconds| async move {
        let limit = Duration::from_secs(seconds);
        tokio::time::sleep(limit).await;
        silent(limit)
    };
    let (said, outcome) = launched(&root, NAME, after(60)).await;
    assert_eq!(outcome, Outcome::Started, "{said}");
    for made in ["started", "server"] {
        for _ in 0..100 {
            if root.join(made).exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        std::fs::remove_file(root.join(made)).expect(made);
    }

    let (said, outcome) = launched(&root, NAME, after(1)).await;
    assert_eq!(outcome, Outcome::Unknown, "{said}");
    assert_eq!(outcome.word(), "unknown");
    assert!(said.contains("said nothing in 1 s"), "{said}");
    assert!(said.contains("boss seat list"), "{said}");
    // Already over when the answer comes: the switch goes back next.
    let shell = std::fs::read_to_string(root.join("shell")).unwrap();
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", shell.trim())) {
        assert!(stat.contains(") Z "), "the seat's shell still runs: {stat}");
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(
        !root.join("started").exists(),
        "a seat started after its end"
    );
    assert!(
        root.join("server").exists(),
        "what had left the boot was ended too"
    );
}

/// A Ctrl-C no longer reaches the boot, which runs in a group of its own, so
/// the verb hears it; one the caller told it to ignore is not heard.
#[tokio::test]
async fn a_stop_is_heard_unless_it_is_ignored() {
    let mut heard = ["SIGHUP", "SIGINT"].into_iter();
    let next = async || heard.next().expect("a stop is left");
    assert_eq!(stopped(next, &["SIGHUP"]).await, "SIGINT");
}

#[test]
fn the_refusal_of_an_older_launcher_is_one_plain_sentence() {
    assert!(OLD_LAUNCHER.contains("starting one seat. Wait for the dev checkout"));
    assert!(!OLD_LAUNCHER.contains("  ") && !OLD_LAUNCHER.contains('+'));
}
