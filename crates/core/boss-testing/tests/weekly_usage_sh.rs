//! `infra/dev/weekly-usage.sh`: how much of its week a seat's own account
//! has used (backlog fb2592ae).
//!
//! The two reports are the ones the live CLIs gave on 2026-12-28, cut to
//! what is read. What matters is what is NOT read as a number: a report of
//! another shape, a week that has ended, a line a conversation only quotes.

use boss_testing::{
    create_dir, repo_root, scratch_dir, with_default_signals, write_exec, write_file,
};
use std::path::{Path, PathBuf};

const SCRIPT: &str = "infra/dev/weekly-usage.sh";
const CONVERSATION: &str = "01a2aa1a-b0f7-76b1-a4e5-2e66272b15b8";

/// The clock both reports were read at; every other date is the real one.
const DATE_STUB: &str = r#"#!/usr/bin/env bash
[ "$*" != '-u +%s' ] || exec /usr/bin/date -u -d '2026-12-28T16:00:20Z' +%s
exec /usr/bin/date "$@"
"#;

fn fixture(name: &str) -> PathBuf {
    let root = scratch_dir(&format!("weekly-usage-{name}"));
    create_dir(&root.join("bin"));
    write_exec(&root.join("bin/date"), DATE_STUB);
    root
}

fn read(root: &Path, args: &[&str]) -> Result<serde_json::Value, String> {
    read_from(&repo_root().join(SCRIPT), root, args).map(|(reading, _)| reading)
}

/// What the copy at `script` read, and what it said beside it.
fn read_from(
    script: &Path,
    root: &Path,
    args: &[&str],
) -> Result<(serde_json::Value, String), String> {
    let out = with_default_signals(script)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root)
        .output()
        .expect("run weekly-usage.sh");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        let reading = serde_json::from_slice(&out.stdout).expect("one JSON reading");
        Ok((reading, said))
    } else {
        assert!(out.stdout.is_empty(), "a refusal prints no reading");
        assert!(said.starts_with("weekly-usage: "), "it says why: {said:?}");
        Err(said)
    }
}

/// A `claude` that answers `week` as its report, and keeps its arguments.
fn claude(root: &Path, week: &str, turns: u32) -> String {
    let report = serde_json::json!({
        "local_command": "usage", "num_turns": turns, "total_cost_usd": 0,
        "result": format!("You are currently using your subscription\n\n{week}\n\
                           Current week (Fable): 91% used · resets Jan 4, 2027, 3pm (UTC)"),
    });
    write_file(&root.join("report.json"), &report.to_string());
    let cli = root.join("bin/claude");
    write_exec(
        &cli,
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" >\"$HOME/args\"\ncat \"$HOME/report.json\"\n",
    );
    cli.display().to_string()
}

#[test]
fn claudes_own_report_is_read_without_a_turn_or_a_hook() {
    let root = fixture("claude");
    for (week, used, resets) in [
        (
            "37% used · resets Jan 4, 2027, 3pm (UTC)",
            37.0,
            "2027-01-04T15:00:00Z",
        ),
        // No year: the next such day, across the new year too.
        (
            "4.5% used · resets Jan 2, 6:59am (UTC)",
            4.5,
            "2027-01-02T06:59:00Z",
        ),
        (
            "100% used · resets Dec 30, 12am (UTC)",
            100.0,
            "2026-12-30T00:00:00Z",
        ),
    ] {
        let cli = claude(&root, &format!("Current week (all models): {week}"), 0);
        let reading = read(&root, &["claude", &cli]).unwrap_or_else(|why| panic!("{week}: {why}"));
        assert_eq!(reading["used_percent"].as_f64(), Some(used), "{week}");
        assert_eq!(reading["resets_at"], resets, "{week}");
        assert_eq!(reading["read_at"], "2026-12-28T16:00:20Z", "{week}");
        // The account pool's own spelling, so one shape is read everywhere.
        serde_json::from_value::<boss_jobs::pools::SubscriptionWeeklyUsage>(reading)
            .expect("an account pool's weekly reading");
    }
    let args = std::fs::read_to_string(root.join("args")).unwrap();
    assert!(args.starts_with("-p\n/usage\n"), "{args}");
    assert!(args.contains(r#"{"disableAllHooks":true}"#), "{args}");
    assert!(args.contains("--no-session-persistence"), "{args}");
}

#[test]
fn a_report_it_does_not_recognise_is_unread_and_never_zero() {
    let root = fixture("claude-unread");
    for (week, turns) in [
        (
            "Current week (Opus): 3% used · resets Jan 4, 2027, 3pm (UTC)",
            0,
        ),
        (
            "Current week (all models): 3% used · resets Jan 4, 2027, 3pm (PST)",
            0,
        ),
        ("Current week (all models): 3% used", 0),
        (
            "Current week (all models): 300% used · resets Jan 4, 2027, 3pm (UTC)",
            0,
        ),
        (
            "Current week (all models): 3% used · resets Dec 27, 2026, 3pm (UTC)",
            0,
        ),
        (
            "Current week (all models): 3% used · resets Jan 9, 2027, 3pm (UTC)",
            0,
        ),
        (
            "Current week (all models): 3% used · resets Feb 31, 2027, 3pm (UTC)",
            0,
        ),
        // A model's answer to the words is not the CLI's report.
        (
            "Current week (all models): 3% used · resets Jan 4, 2027, 3pm (UTC)",
            1,
        ),
    ] {
        let cli = claude(&root, week, turns);
        assert!(
            read(&root, &["claude", &cli]).is_err(),
            "{week} ({turns} turns)"
        );
    }
    let dead = root.join("bin/dead");
    write_exec(&dead, "#!/usr/bin/env bash\nexit 1\n");
    read(&root, &["claude", dead.to_str().unwrap()]).unwrap_err();
    read(&root, &["gemini", "x"]).unwrap_err();
}

fn limits(at: &str, id: &str, used: u32, minutes: u32, resets: i64) -> String {
    serde_json::json!({"timestamp": at, "type": "event_msg", "payload": {
        "type": "token_count", "info": null, "rate_limits": {"limit_id": id,
            "primary": {"used_percent": used, "window_minutes": minutes, "resets_at": resets},
            "secondary": null}}})
    .to_string()
}

#[test]
fn codexs_last_recorded_week_is_read_from_its_own_conversation() {
    let root = fixture("codex");
    let day = root.join(".codex/sessions/2026/12/24");
    create_dir(&day);
    let file = day.join(format!("rollout-2026-12-24T22-10-06-{CONVERSATION}.jsonl"));
    let ends = 1_799_021_161;
    let last = limits("2026-12-28T15:59:39.256Z", "codex", 7, 10080, ends);
    let quoted = serde_json::json!({"timestamp": "2026-12-28T16:00:00.000Z",
        "type": "response_item", "payload": {"type": "message", "text": format!("I read {last}")}});
    let body = [
        limits("2026-12-28T15:00:00.000Z", "codex", 5, 10080, ends),
        last.clone(),
        limits("2026-12-28T15:59:50.000Z", "codex", 88, 300, ends),
        limits("2026-12-28T15:59:51.000Z", "another-limit", 99, 10080, ends),
        quoted.to_string(),
        // The same shape in a record that is not codex's own count.
        limits("2026-12-28T16:00:01.000Z", "codex", 50, 10080, ends)
            .replace("event_msg", "response_item"),
        r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"#.into(),
    ]
    .join("\n");
    write_file(&file, &body);
    let reading = read(&root, &["codex", CONVERSATION]).expect("the last weekly record");
    assert_eq!(reading["used_percent"].as_f64(), Some(7.0));
    assert_eq!(reading["resets_at"], "2027-01-04T00:06:01Z");
    assert_eq!(
        reading["read_at"], "2026-12-28T15:59:39Z",
        "as old as codex's last answer, never as fresh as this read"
    );

    // The week it speaks of has ended: it says nothing about this one.
    write_file(
        &file,
        &limits(
            "2026-12-20T15:00:00.000Z",
            "codex",
            93,
            10080,
            1_798_300_000,
        ),
    );
    read(&root, &["codex", CONVERSATION]).unwrap_err();
    write_file(&file, "no limits here\n");
    read(&root, &["codex", CONVERSATION]).unwrap_err();
    read(&root, &["codex", "00000000-b0f7-76b1-a4e5-2e66272b15b8"]).unwrap_err();
    read(&root, &["codex", "*"]).unwrap_err();
}

/// It runs from the main checkout, as every door there does. A copy behind
/// origin/main says so on stderr (backlog 0b36dd65), and stdout stays the
/// reading alone, or empty when there is none.
#[test]
fn a_stale_copy_warns_beside_its_answer_and_never_in_it() {
    let root = fixture("stale");
    let checkout = root.join("boss");
    let script = checkout.join(SCRIPT);
    create_dir(script.parent().unwrap());
    let own = std::fs::read_to_string(repo_root().join(SCRIPT)).unwrap();
    write_exec(&script, &own);
    let helper = "infra/dev/door-freshness.sh";
    write_file(
        &checkout.join(helper),
        &std::fs::read_to_string(repo_root().join(helper)).unwrap(),
    );
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&checkout)
            .args(["-c", "user.email=t@test", "-c", "user.name=test"])
            .args(args)
            .output()
            .expect("run git");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {said}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "the copy that runs"]);
    write_file(&script, &format!("{own}# landed on main\n"));
    git(&["commit", "-qam", "main"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);

    let week = "Current week (all models): 37% used · resets Jan 4, 2027, 3pm (UTC)";
    let cli = claude(&root, week, 0);
    let (_, said) = read_from(&script, &root, &["claude", &cli]).expect("main's own copy");
    assert_eq!(said, "", "a copy that is main's says nothing");

    git(&["reset", "-q", "--hard", "HEAD~1"]);
    let (reading, said) = read_from(&script, &root, &["claude", &cli]).expect("a stale reading");
    assert_eq!(reading["used_percent"].as_f64(), Some(37.0));
    assert!(said.starts_with("weekly-usage: WARNING - "), "{said}");
    assert!(said.contains("1 commit behind origin/main"), "{said}");
    let refusal = read_from(&script, &root, &["gemini", "x"]).unwrap_err();
    assert!(refusal.contains("WARNING"), "{refusal}");
    assert!(refusal.contains("usage: weekly-usage.sh"), "{refusal}");
}
