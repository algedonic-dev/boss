//! THE FACTORY LOOP READS A LIMIT WITH THE COMPILED WORDS
//! (backlog dc14d9a8; CLAUDE.md §9a).
//!
//! `infra/dev/factory-loop.sh` asks `boss rule classify-seat-limit` whether
//! a failed turn ended on a provider limit and when it resets. When the
//! reader gives no decision — absent during a rollout, failed, or printing
//! something that is not a decision — the loop reads the turn with its own
//! words: `limit_re` for a limit, `err_re` for the CLI's own error line, and
//! the clauses of `reported_limit_reset` for a reset. Those are the facts
//! `boss_jobs::operating_rules` defines for the reader: the limit and reset
//! patterns of `compiled_seat_limit_wordings()` (the baseline the reader
//! itself falls back to) and the error prefixes `Provider::owns_error`
//! reads. Review 6c5d81d5 of car c6120f4d found them matching with nothing
//! holding them equal. The loop cannot read the Rust at run time — it must
//! still read a turn when the reader is not there — so the copies stay,
//! and this names the one that drifts.
//!
//! Three shapes, three comparisons:
//! - `limit_re` is the compiled `limit_pattern` byte for byte, per
//!   provider; a mismatch names the alternatives only one side has.
//! - `err_re` is a regex of literal prefixes; it is expanded to that set
//!   and compared with `CLI_ERROR_PREFIXES` (plus
//!   `CLAUDE_CLI_ERROR_PREFIXES` for Claude). A prefix that became a
//!   pattern is refused by name rather than compared loosely.
//! - the reset clauses cannot be equal as text: the shell captures the
//!   month, day and clock as fields for its own date arithmetic, while the
//!   rule captures the one clause it hands the loop. So they are held to
//!   agree, line by line, on a table: every reset example the compiled rule
//!   ships — the direction that failed in backlog 2d79f0f3, when Claude's
//!   CLI printed a dated clause the loop never read — plus variants of each
//!   clause and near misses both must refuse.
//!
//! The pool robots' reader (`boss_jobs::build_pool_limit::reset_at`, item
//! 79a3f319) also turns a clause into a time, as the loop's shell does, so
//! a fourth comparison holds the two to the same times.
//!
//! Each comparison is shown failing, by name, on a perturbed copy of the
//! loop in a scratch directory, never by drift committed to the tree.

use boss_jobs::build_pool_limit::reset_at;
use boss_jobs::operating_rules::{
    CLAUDE_CLI_ERROR_PREFIXES, CLI_ERROR_PREFIXES, compiled_seat_limit_wordings,
    resolve_seat_limit_wordings,
};
use boss_jobs::rule_lineage::RuntimeRuleReadError;
use boss_testing::{feed_stdin, repo_root, scratch_dir, write_file};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = "infra/dev/factory-loop.sh";

/// The CLI kinds the loop's `case $kind` names, as the rule keys them.
const PROVIDERS: [&str; 2] = ["codex", "claude"];

/// A provider limit line every pattern recognises, put before a bare reset
/// clause so both sides read the clause on a limit line, as the loop does.
const LIMIT_LINE: &str = "You've hit your weekly limit · ";

/// Reset clauses beyond the rule's own examples: variants of each clause
/// both must read, and near misses both must refuse.
const RESET_TABLE: &[&str] = &[
    "Try again at 2026-11-30T08:15:00Z.",
    "resets at 2026-11-30T08:15:00Z",
    "RESETS AT 2026-11-30T08:15:00Z and later words",
    "try again at 2026-11-30T08:15:00Zulu",
    "try again at 2026-11-30 08:15:00Z",
    "resets 6am (UTC)",
    "resets 6:20pm (UTC)  ",
    "Resets 11PM (utc)",
    "resets 6am (UTC) then",
    "resets 6am (PST)",
    "resets 6 am (UTC)",
    "resets Dec 7, 6am (UTC)",
    "resets December 7 6:05pm (UTC)",
    "resets Dec. 17, 11pm (UTC)",
    "resets Sept 7, 6am (UTC)",
    "resets 7 Dec, 6am (UTC)",
    "resets Dec 7, 6am (UTC).",
    "resets in 3 hours",
];

fn script() -> PathBuf {
    repo_root().join(SCRIPT)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// The loop's `limit_re` and `err_re` for `kind`, as bash computes them:
/// the top-level block from `limit_re=` through the `esac` that adds
/// Claude's words, sourced with the loop's own `kind`.
fn loop_patterns(script: &Path, kind: &str) -> (String, String) {
    let out = Command::new("bash")
        .args([
            "-c",
            r#"kind=$1; source <(sed -n '/^limit_re=/,/^esac$/p' "$2"); printf '%s\n%s\n' "$limit_re" "$err_re""#,
            "loop-patterns",
            kind,
        ])
        .arg(script)
        .output()
        .expect("run bash");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    match text.lines().collect::<Vec<_>>().as_slice() {
        [limit, err] if out.status.success() && !limit.is_empty() && !err.is_empty() => {
            (limit.to_string(), err.to_string())
        }
        _ => panic!(
            "{} no longer sets limit_re and err_re for {kind} in one top-level block from \
             `limit_re=` to `esac` (stdout {text:?}, stderr {:?}); this pin reads them there, \
             so move the pin with them",
            script.display(),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// A regex's top-level alternatives: `|` outside any group or bracket.
fn alternatives(re: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth, mut escaped) = (Vec::new(), String::new(), 0i32, false);
    for c in re.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '|' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

/// The literal prefixes an `err_re` of the loop's shape names: each
/// top-level alternative is `^` then literal text and groups of literal
/// alternatives, so `^(ERROR|Error): ` names `ERROR: ` and `Error: `.
/// Anything else is refused by name: a prefix that became a pattern is
/// no longer a copy of the prefix list, and needs a different pin.
fn literal_prefixes(err_re: &str) -> Result<BTreeSet<String>, String> {
    let mut all = BTreeSet::new();
    for alt in alternatives(err_re) {
        let mut rest = alt
            .strip_prefix('^')
            .ok_or_else(|| format!("`{alt}` is not anchored at the line's start"))?;
        let mut heads = vec![String::new()];
        while let Some(c) = rest.chars().next() {
            if c == '(' {
                let end = rest
                    .find(')')
                    .ok_or_else(|| format!("`{alt}` has an unclosed group"))?;
                let options: Vec<&str> = rest[1..end].split('|').collect();
                heads = heads
                    .iter()
                    .flat_map(|h| options.iter().map(move |o| format!("{h}{o}")))
                    .collect();
                rest = &rest[end + 1..];
            } else {
                heads = heads.into_iter().map(|h| format!("{h}{c}")).collect();
                rest = &rest[c.len_utf8()..];
            }
        }
        if let Some(h) = heads
            .iter()
            .find(|h| h.contains(|c| ".[]{}*+?\\$^()|".contains(c)))
        {
            return Err(format!(
                "`{alt}` is not a literal prefix (it expands to `{h}`)"
            ));
        }
        all.extend(heads);
    }
    Ok(all)
}

/// The regexes `reported_limit_reset` matches a line with, by name: every
/// `=~ $name` in the function's body, each with its `local name='…'`.
fn loop_reset_clauses(script: &Path) -> Vec<(String, String)> {
    let src = read(script);
    let body = src
        .split_once("\nreported_limit_reset() (\n")
        .and_then(|(_, after)| after.split_once("\n)\n"))
        .map(|(body, _)| body)
        .unwrap_or_else(|| {
            panic!(
                "{} no longer defines `reported_limit_reset() (` … `)`; this pin reads its \
                 reset clauses there, so move the pin with them",
                script.display()
            )
        });
    // The rule compiles its reset pattern case-insensitively, and the shell
    // matches the same lines only under nocasematch.
    assert!(
        body.contains("shopt -s nocasematch"),
        "{}: reported_limit_reset must match under `shopt -s nocasematch`, as the \
         compiled rule matches case-insensitively",
        script.display()
    );
    let used = regex::Regex::new(r"=~ \$([a-z_]+)").expect("compiles");
    let mut names: Vec<String> = used.captures_iter(body).map(|c| c[1].to_string()).collect();
    names.dedup();
    assert!(
        !names.is_empty(),
        "{}: reported_limit_reset matches no clause",
        script.display()
    );
    names
        .into_iter()
        .map(|name| {
            let prefix = format!("local {name}='");
            let value = body
                .lines()
                .find_map(|l| l.trim_start().strip_prefix(&prefix))
                .and_then(|v| v.strip_suffix('\''))
                .filter(|v| !v.contains('\''))
                .unwrap_or_else(|| {
                    panic!(
                        "{}: reported_limit_reset matches with ${name} but does not assign \
                         it as one line `local {name}='…'`",
                        script.display()
                    )
                });
            (name, value.to_string())
        })
        .collect()
}

/// Which of `lines` any of `clauses` matches, as bash matches them in the
/// loop: `[[ $line =~ $re ]]` under nocasematch.
fn shell_reads(clauses: &[(String, String)], lines: &[String]) -> Vec<bool> {
    let mut cmd = Command::new("bash");
    cmd.args([
        "-c",
        r#"shopt -s nocasematch
while IFS= read -r line; do
  hit=0
  for re in "$@"; do [[ $line =~ $re ]] && hit=1; done
  echo "$hit"
done"#,
        "shell-reads",
    ])
    .args(clauses.iter().map(|(_, re)| re))
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("run bash");
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    feed_stdin(&mut child, input.as_bytes());
    let out = child.wait_with_output().expect("bash ends");
    assert!(out.status.success(), "bash refused the clauses {clauses:?}");
    let hits: Vec<bool> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l == "1")
        .collect();
    assert_eq!(hits.len(), lines.len(), "one answer per line");
    hits
}

/// Every drift between `script`'s copies and the compiled definitions,
/// each naming its entry; empty when they agree.
fn drift(script: &Path) -> Vec<String> {
    let compiled = compiled_seat_limit_wordings();
    let rule = format!("{} v{}", compiled.name, compiled.version);
    let resolved =
        resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &compiled)
            .expect("the compiled default resolves");
    let clauses = loop_reset_clauses(script);
    let mut found = Vec::new();
    for provider in PROVIDERS {
        let (limit_re, err_re) = loop_patterns(script, provider);

        let want = compiled.value[provider]["limit_pattern"]
            .as_str()
            .unwrap_or_else(|| panic!("{rule} has no {provider}.limit_pattern"));
        if limit_re != want {
            let (shell, rust) = (alternatives(&limit_re), alternatives(want));
            let only_shell: Vec<_> = shell.iter().filter(|a| !rust.contains(a)).collect();
            let only_rust: Vec<_> = rust.iter().filter(|a| !shell.contains(a)).collect();
            found.push(format!(
                "limit_re ({provider}) differs from {rule} {provider}.limit_pattern: only the \
                 loop has {only_shell:?}, only the rule has {only_rust:?}{}",
                if only_shell.is_empty() && only_rust.is_empty() {
                    " (the same alternatives in another order)"
                } else {
                    ""
                }
            ));
        }

        let added: &[&str] = if provider == "claude" {
            CLAUDE_CLI_ERROR_PREFIXES
        } else {
            &[]
        };
        let want: BTreeSet<String> = CLI_ERROR_PREFIXES
            .iter()
            .chain(added)
            .map(|p| p.to_string())
            .collect();
        match literal_prefixes(&err_re) {
            Err(why) => found.push(format!("err_re ({provider}): {why}")),
            Ok(shell) if shell != want => found.push(format!(
                "err_re ({provider}) names other prefixes than boss_jobs::operating_rules: only \
                 the loop has {:?}, only the Rust has {:?}",
                shell.difference(&want).collect::<Vec<_>>(),
                want.difference(&shell).collect::<Vec<_>>()
            )),
            Ok(_) => {}
        }

        let pattern = match provider {
            "codex" => &resolved.value.codex,
            _ => &resolved.value.claude,
        };
        let examples = compiled.value[provider]["reset"]["examples"]
            .as_array()
            .unwrap_or_else(|| panic!("{rule} has no {provider}.reset.examples"));
        let lines: Vec<String> = examples
            .iter()
            .filter_map(|e| e["message"].as_str().map(str::to_string))
            .chain(RESET_TABLE.iter().map(|c| format!("{LIMIT_LINE}{c}")))
            .collect();
        for (line, shell) in lines.iter().zip(shell_reads(&clauses, &lines)) {
            let rust = pattern.reset_hint(line);
            if rust.is_some() != shell {
                found.push(format!(
                    "reset ({provider}) on `{line}`: {rule} captures {}, while the loop's \
                     reported_limit_reset clauses {} it",
                    rust.map_or("nothing".to_string(), |r| format!("`{r}`")),
                    if shell { "read" } else { "do not read" }
                ));
            }
        }
    }
    found
}

#[test]
fn the_loops_limit_error_and_reset_words_are_the_compiled_ones() {
    let found = drift(&script());
    assert!(
        found.is_empty(),
        "{SCRIPT} and boss_jobs::operating_rules state the seat-limit wordings twice, and \
         they differ — change both, or the loop reads a limit the reader would not \
         (backlog dc14d9a8):\n  {}",
        found.join("\n  ")
    );
}

/// The pin fails, by name, on a copy of the loop with one entry changed.
fn drift_after(name: &str, from: &str, to: &str) -> Vec<String> {
    let original = read(&script());
    assert_eq!(
        original.matches(from).count(),
        1,
        "the perturbation `{from}` names one place in {SCRIPT}"
    );
    let dir = scratch_dir(name);
    let copy = dir.join("factory-loop.sh");
    write_file(&copy, &original.replacen(from, to, 1));
    let found = drift(&copy);
    eprintln!("{name}: {found:#?}");
    found
}

#[test]
fn a_limit_wording_changed_in_the_loop_alone_is_named() {
    let found = drift_after("limit-wording", "quota exceeded", "quota exceded");
    assert_eq!(found.len(), 2, "one per provider: {found:#?}");
    assert!(
        found
            .iter()
            .all(|f| f.contains("\"quota exceded\"") && f.contains("\"quota exceeded\"")),
        "{found:#?}"
    );
}

#[test]
fn an_error_prefix_changed_in_the_loop_alone_is_named() {
    let found = drift_after("error-prefix", "|^Not logged in'", "|^Not signed in'");
    assert_eq!(found.len(), 1, "Claude's prefixes alone: {found:#?}");
    assert!(
        found[0].starts_with("err_re (claude)")
            && found[0].contains("\"Not signed in\"")
            && found[0].contains("\"Not logged in\""),
        "{found:#?}"
    );
    let found = drift_after(
        "error-pattern",
        "err_re='^(ERROR|Error): '",
        "err_re='^E.*: '",
    );
    assert!(
        found
            .iter()
            .any(|f| f.starts_with("err_re (codex)") && f.contains("not a literal prefix")),
        "{found:#?}"
    );
}

#[test]
fn a_reset_clause_the_loop_stops_reading_is_named_by_its_line() {
    // A dated clause narrowed to three-letter months: the rule still reads
    // the full month name, the loop does not.
    let found = drift_after("reset-month", "([a-z]{3,9})", "([a-z]{3})");
    assert!(
        found.iter().any(|f| f.starts_with("reset (claude)")
            && f.contains("resets December 7 6:05pm (UTC)")
            && f.contains("do not read")),
        "{found:#?}"
    );
    // The clock clause dropped from the loop: the rule's own shipped
    // example, `resets 6am (UTC)`, is named.
    let found = drift_after("reset-clock", "local clock='resets", "local clock='renews");
    assert!(
        found.iter().any(|f| f.starts_with("reset (claude)")
            && f.contains("on `You've hit your weekly limit · resets 6am (UTC)`")),
        "{found:#?}"
    );
}

/// What the loop's own `reported_limit_reset` answers each `(now, clauses)`.
fn loop_resets(script: &Path, cases: &[(&str, &[&str])]) -> Vec<Option<i64>> {
    cases
        .iter()
        .map(|(now, clauses)| {
            let mut child = Command::new("bash")
                .args([
                    "-c",
                    r#"source <(sed -n '/^backoff=/p; /^reported_limit_reset() ($/,/^)$/p' "$1")
declare -F reported_limit_reset >/dev/null && [ "${#backoff[@]}" -gt 0 ] || exit 70
reported_limit_reset "$(date -u -d "$2" +%s)" || echo none"#,
                    "loop-resets",
                ])
                .arg(script)
                .arg(now)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("run bash");
            let input: String = clauses.iter().map(|c| format!("{c}\n")).collect();
            feed_stdin(&mut child, input.as_bytes());
            let out = child.wait_with_output().expect("bash ends");
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "reported_limit_reset is not where this pin reads it, or failed: {text}"
            );
            match text.trim() {
                "none" => None,
                at => Some(at.parse().expect("an epoch")),
            }
        })
        .collect()
}

#[test]
fn a_pool_robots_limit_resets_when_the_loop_says_it_does() {
    let cases: &[(&str, &[&str])] = &[
        ("2026-12-04T09:00:00Z", &["resets Dec 7, 6am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets December 7 6:05pm (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets Dec. 7, 12am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets Decem 7, 6am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets Dec 7, 13pm (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets Dec 7, 6:60am (UTC)"]),
        // Seven days is read and a second more is not.
        ("2026-12-04T09:00:00Z", &["resets Dec 11, 9am (UTC)"]),
        ("2026-12-04T08:59:59Z", &["resets Dec 11, 9am (UTC)"]),
        // A date of next year, one just passed, one never on a calendar.
        ("2026-12-30T09:00:00Z", &["resets Jan 2, 6am (UTC)"]),
        ("2026-12-07T06:00:00Z", &["resets Dec 7, 6am (UTC)"]),
        ("2026-12-07T06:00:01Z", &["resets Dec 7, 6am (UTC)"]),
        ("2026-02-26T09:00:00Z", &["resets Feb 29, 6am (UTC)"]),
        ("2028-02-26T09:00:00Z", &["resets Feb 29, 6am (UTC)"]),
        // The clock form: later today, tomorrow, noon and midnight.
        ("2026-12-04T05:00:00Z", &["resets 6am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets 6am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["RESETS 12PM (utc)"]),
        ("2026-12-04T09:00:00Z", &["resets 12:30am (UTC)"]),
        ("2026-12-04T09:00:00Z", &["resets 0am (UTC)"]),
        // Just after it passed, up to the loop's longest wait, across
        // midnight too, it may be the old one.
        ("2026-12-04T06:00:00Z", &["resets 6am (UTC)"]),
        ("2026-12-04T06:30:00Z", &["resets 6am (UTC)"]),
        ("2026-12-04T06:30:01Z", &["resets 6am (UTC)"]),
        ("2026-12-04T00:10:00Z", &["resets 11:50pm (UTC)"]),
        (
            "2026-12-04T09:00:00Z",
            &["try again at 2026-12-04T12:15:00Z."],
        ),
        ("2026-12-04T09:00:00Z", &["resets at 2026-12-04T08:15:00Z"]),
        ("2026-12-04T09:00:00Z", &["resets at 2026-13-04T08:15:00Z"]),
        ("2026-12-04T09:00:00Z", &["resets in 3 hours"]),
        // Two clauses: the same time, two times, and one that is no time.
        (
            "2026-12-04T09:00:00Z",
            &["resets Dec 5, 6am (UTC)", "resets 6am (UTC)"],
        ),
        (
            "2026-12-04T09:00:00Z",
            &["resets Dec 7, 6am (UTC)", "resets 6am (UTC)"],
        ),
        (
            "2026-12-04T09:00:00Z",
            &["resets Dec 7, 6am (UTC)", "resets Dec 3, 6am (UTC)"],
        ),
        ("2026-12-04T09:00:00Z", &[]),
    ];
    let shell = loop_resets(&script(), cases);
    let read = shell.iter().flatten().count();
    assert!(
        read > 8 && shell.len() - read > 8,
        "both answers are exercised, not {read} of {} read",
        shell.len()
    );
    for ((now, clauses), shell) in cases.iter().zip(shell) {
        let seen = now.parse().expect("an instant");
        let clauses: Vec<String> = clauses.iter().map(|c| c.to_string()).collect();
        assert_eq!(
            reset_at(&clauses, seen).map(|at| at.timestamp()),
            shell,
            "{clauses:?} at {now}: boss_jobs::build_pool_limit::reset_at, then {SCRIPT}'s \
             reported_limit_reset (change both)"
        );
    }
}
