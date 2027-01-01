//! WHICH PROBES ARE LEGAL — one definition, every door.
//!
//! A car records a probe (`boss_jobs::car::PROOF_PROBE`) and several
//! things later RUN it: `boss gate --park-probe` admits the text,
//! `boss prove --probe / --from-car / --recheck` runs it by hand, the
//! `jobs.run-car-probes` rule ships it to the forge on arrival, and
//! `boss prove --from-car --unattended` executes it there. The rules about
//! which text is worth running live HERE, in one place all of those can
//! reach, because the alternative is what backlog 23b2dffa found: the
//! gate refused two shapes of bad probe, the hand verb refused neither,
//! and the only trace of the rule at the second door was a comment
//! describing the first (CLAUDE.md §9a in its behavioural form — one
//! rule, two enforcement sites, one of which is prose about the other).
//!
//! THREE QUESTIONS, AND THEY ARE NOT THE SAME KIND OF QUESTION. The
//! first asks whether the text can RUN where it is going, which is
//! host-relative ([`needs_absent_tool`]). The second asks whether its
//! answer can be TRUSTED, which is true everywhere
//! ([`reads_the_sor_unidentified`]). The third asks whether the text
//! says what its author meant — a `jq -e` whose success branch is
//! `empty` ([`asserts_its_own_negation`]), a bare `|| exit n` that
//! throws away the status naming the cause
//! ([`rewrites_its_exit_status`]), a `-lt` on a variable nothing checked
//! was a number ([`compares_an_unguarded_number`]) — which is also true
//! everywhere.
//!
//! Each door applies the first only about the host it is actually
//! sending the probe to, and the other two always. The second REFUSES,
//! because it fails open: the probe passes, the absence assertion is
//! green against a world it was never allowed to see, and a car closes
//! on a proof of nothing. The third only WARNS, because it fails
//! closed — `boss prove` records nothing on a nonzero exit, so the worst
//! it does is strand a car and misdescribe why (18 hours of that,
//! 4fccc595) — and because its detectors are coarse text scans a
//! false refusal would be too expensive for. The one third-kind shape
//! that REFUSES is a git date read with its offset
//! ([`reads_git_time_with_an_offset`]): a string compare of
//! mixed-offset timestamps lies in both directions (c0ac92b8), so it
//! is judged the way the second question is.
//!
//! The predicates below are shared; the wording of a refusal or a
//! warning belongs to the door, because what to do instead differs by
//! door.
//!
//! WHICH SHAPE OF PROBE A GIVEN CLAIM ADMITS — a different question from
//! any of the three above, and the one that actually cost a session:
//! docs/design/a-probe-shape-follows-the-car.md, keyed to what the car
//! changed.

use serde_json::Value;

mod git_objects;
mod key_samples;
mod path_samples;
pub use git_objects::{Refused, git_objects_only, reads_only_git_objects};
pub use key_samples::{
    KEY_SAMPLE_ROWS, KeySampleFinding, key_sample_stamp, record_kinds_read, unproduced_keys,
};
pub use path_samples::{MAX_PATH_SAMPLES, PathSample, PathSampleKind, host_path_operands};

/// WHERE A RECORDED PROBE RUNS — the forge host's absence manifest.
///
/// A `--park-probe` is written on the dev pod (kubectl, a kubeconfig,
/// the cluster one hop away) and RUN on the forge
/// (`boss prove --from-car --unattended`, as the low-privilege account
/// boss-probe, in a read-only view of the converged checkout, when
/// the car's train arrives). Two machines. The forge is outside the
/// cluster and holds no kubeconfig, so a probe that reaches for
/// `kubectl` is correct and unrunnable — and its failure at arrival is
/// an exit code, hours later, on a car.
///
/// This file lists the tools MEASURED absent from that host, so the
/// refusal happens at gate time on the builder's terminal instead. It
/// is data, not code: an absence measured next month is a line, not a
/// release. Backlog f9304366.
const FORGE_ABSENT_TOOLS: &str = include_str!("../../../../infra/forge/host-absent-tools.txt");

/// The manifest's live lines: one tool name each, comments and blanks
/// dropped.
pub fn forge_absent_tools() -> Vec<&'static str> {
    FORGE_ABSENT_TOOLS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

/// The commands a shell line would RUN, in command position — the first
/// word of the probe and of every segment after a `|`, `&&`, `||`, `;`,
/// a newline, a subshell or a substitution. Leading environment
/// assignments and flags are stepped over, as are the words that stand
/// in front of a program rather than being one (`if`, `sudo`, `env`, …),
/// and a path is reduced to its basename so `/usr/bin/kubectl` reads as
/// `kubectl`.
///
/// Deliberately not a shell parser: it does not know quoting, so a tool
/// name inside a quoted string that follows a separator can be read as
/// a command. The cost of that is a refusal the builder can reword; the
/// cost of the alternative is a shell parser to maintain.
pub fn commands_invoked(probe: &str) -> Vec<&str> {
    invoked_commands(probe)
        .map(|(program, _)| program)
        .collect()
}

const COMMAND_DELIMITERS: [char; 9] = ['|', '&', ';', '\n', '(', ')', '`', '{', '}'];

#[cfg(test)]
#[test]
fn host_path_diagnostics_take_only_literal_supported_operands() {
    let probe = r#"
        if ! grep -Fq 'expected output' /usr/local/bin/boss; then
            test -f /var/lib/boss-proof/ready
            cat -- "/var/lib/boss-proof/result" | head -n 1
            sha256sum /var/lib/boss-proof/check
            head -c 2 /var/lib/boss-proof/recent
        fi
        grep /not-an-operand
        grep -f /ambiguous-pat /ambiguous-arg
        printf 'grep -Fq text /not-run\n'
        # cat /comment
        cat /computed/"$name"
        cat /parent/../outside
        cat /var/lib/boss-proof/ready
    "#;
    assert_eq!(
        host_path_operands(probe),
        [
            "/usr/local/bin/boss",
            "/var/lib/boss-proof/ready",
            "/var/lib/boss-proof/result",
            "/var/lib/boss-proof/check",
            "/var/lib/boss-proof/recent",
        ]
    );
}

fn invoked_commands(probe: &str) -> impl Iterator<Item = (&str, Vec<&str>)> {
    const NOT_THE_PROGRAM: [&str; 17] = [
        "if", "then", "elif", "else", "fi", "while", "until", "for", "do", "done", "case", "esac",
        "!", "time", "sudo", "env", "command",
    ];
    probe.split(COMMAND_DELIMITERS).filter_map(|segment| {
        let mut words = segment
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'', '$', '\\']));
        let program = words.find(|w| {
            !w.is_empty() && !w.contains('=') && !w.starts_with('-') && !NOT_THE_PROGRAM.contains(w)
        })?;
        let program = program.rsplit('/').next().unwrap_or(program);
        (!program.is_empty()).then(|| (program, words.collect()))
    })
}

fn record_command<'a>(program: &'a str, arguments: &'a [&'a str]) -> (&'a str, &'a [&'a str]) {
    if matches!(program, "bash" | "sh") {
        // A known door run through its interpreter is still that door. Only
        // the first script/command is inspected; an argument mentioning a
        // reader does not turn an unrelated script into a known client.
        match arguments
            .iter()
            .position(|w| !w.is_empty() && !w.starts_with('-'))
        {
            Some(index) => (
                arguments[index]
                    .rsplit('/')
                    .next()
                    .unwrap_or(arguments[index]),
                &arguments[index + 1..],
            ),
            None => (program, arguments),
        }
    } else {
        (program, arguments)
    }
}

/// The tool the forge does not have that this probe would need, if any.
pub fn needs_absent_tool(probe: &str) -> Option<&'static str> {
    let absent = forge_absent_tools();
    commands_invoked(probe)
        .into_iter()
        .find_map(|c| absent.iter().find(|a| **a == c).copied())
}

/// The builtins that move the shell somewhere else before the probe
/// reads anything.
const CHANGES_DIRECTORY: [&str; 2] = ["cd", "pushd"];

/// A RECORDED PROBE DOES NOT `cd` — the door places it — and the verb
/// that moves it anyway, if it spells one.
///
/// THE DEFECT (backlog 4bb6797c, measured 2026-09-22). Two cars in one
/// night recorded `cd /work/boss && git show HEAD:… | grep -q …`, and
/// both came back from the forge as exit 1 with `cd: /work/boss: No
/// such file or directory`, reading TROUBLED in the shed with both
/// claims true in the converged tree. `/work/boss` is the DEV POD's
/// checkout; the unattended door runs the probe on the forge, as the
/// account boss-probe, with cwd ALREADY a read-only view of the
/// converged checkout of main (`BOSS_PROBE_DIR`, which the forge's
/// drop-in sets to `/var/lib/boss/probe-view`). It is the same class as
/// [`needs_absent_tool`] — a fact of the pod the forge does not have —
/// and it is refused at the same door for the same reason: at gate
/// time, on the builder's terminal, instead of hours later as an exit
/// code on a car.
///
/// WHY ANY `cd` AND NOT A PATH LIST. A `cd` to the forge's own checkout
/// would run; a list of right and wrong paths would then be a second
/// copy of `BOSS_PROBE_DIR` held by nobody (CLAUDE.md §9a), and the
/// rule it would buy refuses nothing a correct probe needs —
/// `git show HEAD:<path>` reads the converged tree from where the door
/// put it, and a relative path already resolves there. Measured the
/// same night, the population is exactly the two defects: of 19 open
/// cars carrying a recorded probe, 2 contained a `cd` to an absolute
/// path, both failing, and every probe a briefed builder wrote was
/// clean — so one rule stated plainly costs no correct probe.
///
/// Read in command position through [`commands_invoked`], so a `cd`
/// that is only mentioned — a grep pattern, `--format=%cd`, `echo cd` —
/// is not a move.
pub fn changes_directory(probe: &str) -> Option<&'static str> {
    commands_invoked(probe)
        .into_iter()
        .find_map(|c| CHANGES_DIRECTORY.iter().find(|v| **v == c).copied())
}

/// The commands a probe may run and still mean the same thing on every
/// host: the sanctioned reader, the filters that shape its answer, and
/// the shell's own words. `in` is here because [`commands_invoked`]
/// reads a `case … in` pattern list as a command position.
const HOST_FREE_COMMANDS: [&str; 9] = [
    SOR_READER, "jq", "printf", "echo", "exit", "set", "true", "false", "in",
];

/// DOES THIS PROBE READ NOTHING BUT THE SYSTEM OF RECORD — and so mean
/// the same thing on any host that has the reader and its env?
///
/// THE DEFECT (backlog c89a661e, measured 2026-09-23). `boss prove
/// <car> --recheck` refuses a proof recorded on another host, because a
/// probe that reads that host's paths or services tests something else
/// elsewhere (66fd64c6). Right for `git show HEAD:` or `ssh`; wrong for
/// car 2f5b6df0's probe, which reads only `boss-sor-read` — and the
/// refusal pointed at `--from-car`, which refuses a closed car. So a
/// host-independent claim on a merged car had no door from the pod.
///
/// FAIL CLOSED. True only when the reader is invoked and every command
/// [`commands_invoked`] finds, with quoted text blanked (a jq program's
/// `|` is not a pipe), is in [`HOST_FREE_COMMANDS`]. Anything the scan
/// cannot see is refused: a `$(…)` or backtick inside quotes, and any
/// bare `<` (a redirect from a file). Tokens that cannot name a program
/// — a `case` pattern like `ssh-*` or `0`, a `${x:-y}` default — are
/// stepped over. What this does not see is a FILE ARGUMENT to jq; the
/// cost of that miss is one misleading recheck printed to an operator,
/// never a record, because `--recheck` writes nothing.
pub fn reads_only_the_sor(probe: &str) -> bool {
    let bare = unquoted_bytes(probe);
    let hides_a_command = probe
        .char_indices()
        .any(|(i, c)| !bare[i] && (c == '`' || (c == '$' && probe[i + 1..].starts_with('('))));
    let shown: String = probe
        .char_indices()
        .map(|(i, c)| if bare[i] { c } else { ' ' })
        .collect();
    if hides_a_command || shown.contains('<') {
        return false;
    }
    let commands = commands_invoked(&shown);
    commands.contains(&SOR_READER)
        && commands
            .iter()
            .filter(|c| !c.contains([':', '*', '?']) && !c.chars().all(|d| d.is_ascii_digit()))
            .all(|c| HOST_FREE_COMMANDS.contains(c))
}

/// The two variables the CLI reads to learn WHO is running it
/// (boss-cli `identity.rs`: the env var, then the file the second
/// names). Spelled here rather than imported because that crate is an
/// orchestrator this one cannot depend on; the CLI's own test on the
/// pair is the pin.
const ACTOR_VARS: [&str; 2] = ["BOSS_ACTOR", "BOSS_ACTOR_FILE"];

/// A PROBE PROVES, IT DOES NOT ACT — and the variable a probe would
/// have to set to act, if it spells one.
///
/// `boss` left the forge's absence list on 2026-09-18 (H8 car 1,
/// 9f00a805, installed the CLI there; backlog 8a1fcd22 retired the
/// line), so a recorded probe may shell to a verb. What keeps that a
/// READ is not a list of read-safe verbs — the CLI holds no such
/// classification of its subcommands, and the split runs by flag as
/// often as by verb — but an actor: the probe's env names none
/// (the unattended door hands it exactly `BOSS_JOBS_URL`,
/// `BOSS_PROBE_NOTFOUND`, [`SOR_USER_VAR`], `BOSS_SOR_PORTS`,
/// [`CAR_MERGE_REF_VAR`], [`CAR_CONVERGED_AT_VAR`] and
/// `PATH`), and the CLI refuses an unnamed WRITE by its own rule while
/// an unnamed READ goes out signed `operator:unidentified` under the
/// platform's own read role — `audit-readonly`, the one [`SOR_USER_VAR`]
/// carries, full-width on every list and 403 on every write (backlog
/// d843abf2; until 2026-09-19 it was the operator's platform-admin
/// header) — not the header-less narrowed one 61085a9e measured. So
/// the probe's TEXT is
/// the only place an actor could come from, and a text that assigns
/// one is refused naming the variable. A mention is not an assignment:
/// the CLI's own refusal names `BOSS_ACTOR`, and a probe may grep for
/// it.
///
/// Nor is a grep PATTERN (backlog 1389eb0b): a probe reading the tree
/// for `grep -F 'export BOSS_ACTOR=$actor'` assigns nothing. The
/// exemption stands on ONE grammar, the tree read's
/// (`probe/git_objects.rs`, the one [`git_objects_only`] judges a
/// re-runnable probe by): only when the WHOLE probe fits it — git reads
/// at literal revisions piped into grep, jq, wc, head or tail, with no
/// expansion of any kind, no file read or written but `/dev/null`, and
/// every operand of every program checked — are the words it names as a
/// grep or `git grep` PATTERN left out of the scan. Every other
/// character is scanned exactly as before, and a probe outside the
/// grammar is scanned whole, so this is never refused less than main
/// but for a grep's pattern. Three earlier forms of this exemption judged
/// a quote by its distance from the word `grep`, a redirect by a prefix,
/// and a program by its name; four reviews (6596ce46, be962cc5,
/// 8549b2a0, a2a34d05) found a way through each.
///
/// It runs at admission, on a probe no one has bounded yet, so its cost
/// is bounded here (review dcfb7437): the grammar refuses a group nested
/// past [`git_objects::MAX_GROUP_DEPTH`] rather than recurse into it,
/// and the exempt spans are marked once into a per-character mask, so
/// the scan stays linear in the probe however many patterns it names.
pub fn names_an_actor(probe: &str) -> Option<&'static str> {
    let len = probe.chars().count();
    let mut exempt = vec![false; len];
    for (start, end) in git_objects::grep_patterns(probe).unwrap_or_default() {
        if let Some(span) = exempt.get_mut(start..end.min(len)) {
            span.fill(true);
        }
    }
    let scanned: String = probe
        .chars()
        .zip(exempt)
        .map(|(c, exempt)| if exempt { ' ' } else { c })
        .collect();
    scanned
        .split_whitespace()
        .map(|w| w.trim_start_matches(['"', '\'', '(', '{', ';', '&', '|']))
        .find_map(|w| {
            ACTOR_VARS
                .iter()
                .find(|v| w.strip_prefix(*v).is_some_and(|rest| rest.starts_with('=')))
                .copied()
        })
}

/// The words that put a probe's answer in the CALLER'S OWN QUEUE: the
/// two `boss orient` sections drawn from `assignments?for=me` (MY WORK,
/// and NEEDS YOU on the top board), the verb that picks the caller's
/// next step (`boss dispatch --next`), and that inbox read through any
/// record client (`for=me`).
pub const CALLERS_OWN_QUEUE: [&str; 4] = ["MY WORK", "NEEDS YOU", "--next", "for=me"];

/// A PROBE'S ANSWER MUST NOT DEPEND ON WHO RUNS IT — and the word that
/// makes this one's do, if it reads the record and spells one.
///
/// THE DEFECT (backlog 371b0443, measured 2026-10-19 00:51Z). Car
/// f4cdf451 parked `boss orient | grep -A3 MY WORK | grep -c "urgent
/// first, then oldest"`, expect 1. The builder rehearsed it as
/// agent-claude, who had steps, and saw 1. The forge runs a recorded
/// probe with NO actor ([`names_an_actor`] says why), and an actor with
/// no steps gets the one-line empty MY WORK — so the hourly recheck saw
/// 0, the proof read FAILING on correct code for a day, and the urgent
/// item it would have closed stayed open. Nothing about the change was
/// wrong; the probe measured the person running it.
///
/// TWO CONDITIONS, BOTH REQUIRED. The text reads the system of record
/// ([`record_read_client`]: a `boss` verb, the reader, an HTTP client)
/// AND names a section of [`CALLERS_OWN_QUEUE`]. A tree read that greps
/// the same words out of `orient.rs` answers the same for every reader,
/// and it is the shape this rule points at, so it must stay clean.
///
/// BOTH IN ONE FLOW (backlog 5c7ff14f, found reviewing car 7ff9e23e).
/// The two conditions used to be asked of the whole text, so a tree
/// grep for MY WORK on one line and a read of one packet by its id on
/// the next — the pair a car editing MY WORK wants — was refused with
/// no override. Now a marker counts only in a [`pipelines`] segment the
/// record read FEEDS: one that runs the read itself, or one that expands
/// a variable an earlier fed segment assigned (`out=$(boss orient);
/// printf '%s' "$out" | grep 'MY WORK'`). A line ending in `|` or `\`
/// continues onto the next, as the shell reads it. Balanced command
/// captures are followed across lines, including a later capture that
/// replaces the variable. Once fed output is saved to a file or handed to
/// `tee`, `read` or `mapfile`, later segments are conservatively fed too:
/// the scan cannot prove which file or loop variable carries the answer.
/// This remains a bounded scan, not a shell interpreter; it does not follow
/// a function-wrapped read through a later call of that function.
/// A marker must also END where it ends: `--next-check-at` is a flag of
/// its own, not the dispatch verb's `--next`.
pub fn reads_the_callers_own_queue(probe: &str) -> Option<&'static str> {
    record_read_client(probe)?;
    let joined = probe.replace("|\n", "| ").replace("\\\n", " ");
    let mut fed: Vec<&str> = Vec::new();
    let mut later_fed = false;
    let captures = queue_captures(&joined);
    let mut completed = captures.iter().peekable();
    pipelines(&joined).into_iter().find_map(|segment| {
        let offset = segment.as_ptr() as usize - joined.as_ptr() as usize;
        while let Some(&&(name, end, reads, saves)) = completed.peek() {
            if end > offset {
                break;
            }
            fed.retain(|old| *old != name);
            if reads {
                fed.push(name);
                later_fed |= saves;
            }
            completed.next();
        }
        let reads = later_fed
            || record_read_client(segment).is_some()
            || fed.iter().any(|name| expands(segment, name));
        if !reads {
            return None;
        }
        later_fed |= saves_queue_output(segment);
        fed.extend(assigned_names(segment));
        CALLERS_OWN_QUEUE
            .iter()
            .find(|marker| names_marker(segment, marker))
            .copied()
    })
}

/// A fed answer can outlive this pipeline without an `x=$(...)`
/// assignment. Keep the later text fed rather than lose that provenance
/// at a file or loop boundary (review 5b2c5207). Stderr alone is not the
/// answer, and quoted operators or command names are not output sinks.
fn saves_queue_output(segment: &str) -> bool {
    if commands_invoked(segment)
        .iter()
        .any(|command| matches!(*command, "tee" | "read" | "mapfile" | "readarray"))
    {
        return true;
    }
    let bare = unquoted_bytes(segment);
    segment.char_indices().any(|(at, c)| {
        if c != '>' || !bare[at] || segment[..at].ends_with('>') {
            return false;
        }
        let fd = segment[..at]
            .rsplit(|c: char| c.is_whitespace() || "|;&()".contains(c))
            .next()
            .unwrap_or("");
        fd == "1" || fd.is_empty() || !fd.chars().all(|c| c.is_ascii_digit())
    })
}

/// Simple command-position assignments whose balanced capture has finished.
/// The closing offset keeps a marker inside an unrelated capture separate
/// from a record read that happens later in the text.
fn queue_captures(text: &str) -> Vec<(&str, usize, bool, bool)> {
    let bare = unquoted_bytes(text);
    let mut captures = Vec::new();
    for opener in ["=$(", "=\"$("] {
        for (at, _) in text.match_indices(opener) {
            let start = text[..at]
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || *c == '_')
                .last()
                .map_or(at, |(i, _)| i);
            let name = &text[start..at];
            if !is_a_name(name) || !bare[start] || !at_command_position(text, &bare, start) {
                continue;
            }
            let after = at + opener.len();
            if let Some(body) = substitution_body(&text[after..]) {
                captures.push((
                    name,
                    after + body.len() + 1,
                    record_read_client(body).is_some(),
                    saves_queue_output(body),
                ));
            }
        }
    }
    captures.sort_by_key(|(_, end, _, _)| *end);
    captures
}

/// Does `marker` appear in `segment` as itself — not as the front of a
/// longer word (`--next` inside `--next-check-at`, `for=me` inside
/// `for=member`)?
fn names_marker(segment: &str, marker: &str) -> bool {
    segment.match_indices(marker).any(|(at, _)| {
        !segment[at + marker.len()..]
            .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// The shell variables a segment assigns (`name=...`), wherever the
/// assignment sits in it — after `if`, `local` or `export` alike.
fn assigned_names(segment: &str) -> Vec<&str> {
    segment
        .split_whitespace()
        .map(|w| w.trim_start_matches(['(', '{', '!']))
        .filter_map(|w| w.split_once('=').map(|(name, _)| name))
        .filter(|name| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .collect()
}

/// Does `segment` expand `$name` or `${name…}`?
fn expands(segment: &str, name: &str) -> bool {
    [format!("${name}"), format!("${{{name}")]
        .iter()
        .any(|form| {
            segment.match_indices(form.as_str()).any(|(at, _)| {
                !segment[at + form.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        })
}

/// The rule id a door records when it refuses
/// [`reads_the_callers_own_queue`], and an override names.
pub const CALLERS_OWN_QUEUE_RULE: &str = "reads-the-callers-own-queue";

/// What happened, in one copy, quoted by every door that names the rule
/// (CLAUDE.md §9a), with the two shapes that answer the same for every
/// reader.
pub const CALLERS_OWN_QUEUE_EVIDENCE: &str = "\
Measured 2026-10-19 (backlog 371b0443): car f4cdf451 parked `boss orient | grep -A3 MY WORK | \
grep -c \"urgent first, then oldest\"`, expect 1. The builder saw 1 because its own actor had \
steps; the forge runs a recorded probe with NO actor, saw the empty MY WORK line and 0, and the \
proof read FAILING on correct code for a day. A probe that reads the caller's own queue measures \
whoever runs it, not the change. Prove it with a shape every reader answers the same: a section \
every actor sees (TRAINS, the dock, a packet read by its id), or a tree read (`git show \
HEAD:<path> | grep -c '<the line>'`) beside the gate's named test, which ran the behaviour.";

/// The commands a probe may run and still read nothing but the
/// converged TREE: git, the filters that shape its output, and the
/// shell's own words. `in` is here for the reason written at
/// [`HOST_FREE_COMMANDS`]. Anything else — the reader, the CLI, an HTTP
/// client, an interpreter, a script, a tool this list does not know —
/// makes the probe something this scan cannot call a tree read.
const TREE_COMMANDS: [&str; 30] = [
    "git", "grep", "egrep", "fgrep", "sed", "awk", "cat", "printf", "echo", "exit", "set", "true",
    "false", "in", "test", "[", "[[", "wc", "tr", "head", "tail", "sort", "uniq", "cut", "jq",
    "diff", "cmp", "mktemp", "rm", "trap",
];

/// Does this probe read the converged tree and NOTHING live?
///
/// FAIL OPEN, the other way from [`reads_only_the_sor`]: true only when
/// `git` is invoked and every command [`commands_invoked`] finds is in
/// [`TREE_COMMANDS`], so a probe this scan cannot read whole is never
/// called a tree read, and the rule built on it never refuses a probe
/// that might observe something. Single-quoted text is blanked first,
/// because the shell runs nothing inside single quotes and a grep
/// pattern's `(` or `|` is not a command; double-quoted text is kept,
/// because a `$(…)` inside it runs.
///
/// Private on purpose: it is a PART of
/// [`a_tree_read_under_a_production_claim`], not a detector of its own.
/// A tree read is the honest shape for a source claim, so said alone at
/// a door it would warn on every such probe (163 of 343 parks, measured
/// 2026-10-21); it reaches the park and prove doors through that one
/// function, and `every_probe_detector_reaches_a_door` has nothing to
/// chain (train 20:05, 2026-10-21, went red when it was public).
fn reads_only_the_tree(probe: &str) -> bool {
    let shown = single_quotes_blanked(probe);
    let commands = commands_invoked(&shown);
    commands.contains(&"git")
        && record_read_client(probe).is_none()
        && commands
            .iter()
            .filter(|c| !c.contains([':', '*', '?']) && !c.chars().all(|d| d.is_ascii_digit()))
            .all(|c| TREE_COMMANDS.contains(c))
}

/// `text` with every byte inside single quotes (outside double quotes)
/// replaced by a space, quotes included, one space per character.
fn single_quotes_blanked(text: &str) -> String {
    let (mut single, mut double, mut escaped) = (false, false, false);
    text.chars()
        .map(|c| {
            let inside = single || (c == '\'' && !double && !escaped);
            if escaped {
                escaped = false;
            } else if single {
                single = c != '\'';
            } else if c == '\\' {
                escaped = true;
            } else if c == '\'' && !double {
                single = true;
            } else if c == '"' {
                double = !double;
            }
            if inside { ' ' } else { c }
        })
        .collect()
}

/// The units a latency is written in, after a number (`20 s`, `790ms`).
const LATENCY_UNITS: [&str; 8] = [
    "ms",
    "s",
    "sec",
    "secs",
    "second",
    "seconds",
    "millisecond",
    "milliseconds",
];

/// The latency words that claim a speed on their own (`answers in
/// seconds`). `second` is not one: "a second gate" is a count.
const LATENCY_WORDS: [&str; 2] = ["seconds", "milliseconds"];

/// The words in a car's `verified` that claim a PRODUCTION behaviour,
/// if any: an endpoint's answer (an `/api/…` path) or a latency (a
/// number in ms or seconds, or "in seconds"). Returns the words found,
/// so a refusal can quote them.
///
/// A rendered line ("the page shows …", "orient prints …") is a
/// production behaviour too, and is NOT detected: the phrasing is the
/// same as a CLI string a tree read honestly checks, and a refusal
/// that cannot tell them apart would be wrong as often as right.
pub fn claims_production_behaviour(verified: &str) -> Option<String> {
    if let Some(at) = verified.find("/api/")
        && verified[at + 5..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
    {
        let path: String = verified[at..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !",;)'\"`".contains(*c))
            .collect();
        return Some(path.trim_end_matches('.').to_string());
    }
    let words: Vec<&str> = verified
        .split(|c: char| c.is_whitespace() || "-–/(),;:".contains(c))
        .map(|w| w.trim_end_matches(['.', '!', '?']))
        .filter(|w| !w.is_empty())
        .collect();
    let is_number = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_digit())
            && w.chars().all(|c| c.is_ascii_digit() || c == '.')
    };
    words.iter().enumerate().find_map(|(i, w)| {
        let glued = LATENCY_UNITS
            .iter()
            .any(|u| w.strip_suffix(u).is_some_and(is_number));
        let spaced = is_number(w)
            && words
                .get(i + 1)
                .is_some_and(|next| LATENCY_UNITS.contains(next));
        if glued {
            Some((*w).to_string())
        } else if spaced {
            Some(format!("{w} {}", words[i + 1]))
        } else {
            LATENCY_WORDS.contains(w).then(|| (*w).to_string())
        }
    })
}

/// A PROOF IS THE ARTIFACT THAT OBSERVES THE CLAIM — and the words of a
/// production claim a tree-only probe is about to be recorded as proof
/// of, if there are any.
///
/// THE DEFECT (backlog 490acf06, raised by three landed reviews on
/// 2026-10-19). Car c6e89c77's `verified` said the flow endpoint
/// answers in seconds; its probe read the order of two lines in
/// history_snapshot.rs. Car 24998929 claimed station-flow reads under
/// 20 s and f4cdf451 MY WORK ordering, each over a `git show HEAD:`
/// grep. Each reviewer then measured production by hand (726–1028 ms;
/// 790 ms), and that measurement sits on a run report, not on the
/// proof — so the car read PROVEN for a sentence nothing observed.
///
/// TWO CONDITIONS, BOTH REQUIRED: the probe reads only the tree
/// (`reads_only_the_tree`) AND `verified` names a production
/// behaviour ([`claims_production_behaviour`]). A source claim — a lint
/// in the roster, a pinned test present — keeps the tree read, because
/// there the probe reads what the sentence says.
///
/// WHAT IT REFUSES, MEASURED 2026-10-21 over the 500 newest gate-runs:
/// 343 parked a probe and a verified line, 163 of those probes read only
/// the tree, and 23 of the 163 sat under an endpoint answer or a
/// latency — c6e89c77's own among them, and 74d80663's "GET
/// /api/yard/status lists every open pr-train", proven by a grep of
/// yard.rs. A handful of the 23 mix a source fact into the same
/// sentence ("keeps the timeout at 10 s"); the refusal names the words
/// it found, and rewording the line as the source claim it is, is one
/// of the two answers it gives.
pub fn a_tree_read_under_a_production_claim(probe: &str, verified: &str) -> Option<String> {
    if !reads_only_the_tree(probe) {
        return None;
    }
    claims_production_behaviour(verified)
}

/// The rule id a door records when it refuses
/// [`a_tree_read_under_a_production_claim`], and an override names.
pub const PRODUCTION_CLAIM_RULE: &str = "a-tree-read-under-a-production-claim";

/// What happened, in one copy, quoted by every door that names the rule
/// (CLAUDE.md §9a), with the two honest shapes.
pub const PRODUCTION_CLAIM_EVIDENCE: &str = "\
Measured 2026-10-19 (backlog 490acf06), raised by three landed reviews: car c6e89c77's verified \
said the flow endpoint answers in seconds, and its probe read the order of two lines in \
history_snapshot.rs; cars 24998929 (station-flow under 20 s) and f4cdf451 (MY WORK ordering) \
did the same over a `git show HEAD:` grep. Each reviewer then measured production by hand \
(726-1028 ms; 790 ms), and that number sits on a run report, not on the proof. A tree read \
proves the tree; a sentence about production needs a probe that observes production. Two \
honest shapes: (1) OBSERVE IT — read the answer through the forge's reader door, assert the \
bound INSIDE the probe and print a token only that pass can print, e.g. `t0=$(date +%s%N); \
b=$(boss-sor-read /api/stations/flow) || exit 75; t1=$(date +%s%N); ms=$(( (t1 - t0) / \
1000000 )); case ${b:-empty} in empty) echo 'not yet: no answer'; exit 75;; esac; [ $ms -lt \
20000 ] && echo flow-answered-under-20s` (design 00227628: the forge runs record-reading \
probes); or, if no probe can see it, record the car as --park-proof-event. (2) SAY WHAT THE \
PROBE READS — if the claim is about the source (a line present, a test pinned, a lint in the \
roster), write the verified line as that source claim, without the latency or the endpoint \
answer the tree read never saw.";

/// HOW A PROBE READS THE SYSTEM OF RECORD — `infra/forge/probe-bin`,
/// first on the probe's PATH, holding exactly this one reader.
///
/// THE DEFECT IT REPLACES (backlog 61085a9e, measured 2026-09-10). The
/// probe's env carried only `BOSS_JOBS_URL` — never an identity header —
/// so `curl $BOSS_JOBS_URL/api/...` read as `operator:unidentified` and
/// policy answered a NARROWER WORLD in silence. Same backend, same
/// commit: `?kind=ship-a-change&status=open` was 21 rows for the
/// operator and 0 unidentified; `/api/yard/status` came back with
/// trains, dock, held, recent and `dock_depth` ALL ZERO — a confident,
/// well-formed, completely idle yard. `/api/workflows` was identical
/// between the two readers, so the narrowing is per-surface and nothing
/// in an answer says which kind you hit.
pub const SOR_READER: &str = "boss-sor-read";

/// The env var the forge runner exports the probe's READ-SCOPED actor
/// under. A probe that sends it is identified (and, being
/// `audit-readonly`, can change nothing), so it is allowed.
pub const SOR_USER_VAR: &str = "BOSS_SOR_USER";

/// The spellings that reach the system of record DIRECTLY — past the
/// gateway, on the jobs API's own port, which is where policy answers a
/// nameless reader with a narrower world IN SILENCE. All three were used
/// by real probes: the env var the runner exports, the in-cluster
/// service DNS (the second measured instance) and the LAN address and
/// port (the first).
const DIRECT_SOR_SPELLINGS: [&str; 3] = ["BOSS_JOBS_URL", "boss-jobs-internal", ":7900"];

/// The fourth spelling, and the loose one: a bare `/api/` path, reaching
/// the system of record through whatever host the probe computed —
/// usually the gateway. It stays, because a URL assembled in a variable
/// (`G=http://…; curl "$G/api/jobs"`) names nothing else a text scan can
/// see. It is SEPARATE from the three above because the two hosts fail
/// differently, and the session carve-out below turns on which one a
/// probe is talking to.
const SOR_PATH_SPELLING: &str = "/api/";

/// THE GATEWAY IS A THIRD IDENTITY, and the one the rule could not see
/// until 2026-09-11 (backlog 5dc5159d, nine overrides on correct probes,
/// four of them in one afternoon).
///
/// MEASURED, one moment, three readers. A session obtained from this
/// endpoint read `total` 22 / 56 / 703 on open ship-a-change, open
/// backlog-item and gate-run — IDENTICAL to the operator's own door —
/// while the same queries unidentified against the jobs API's own port
/// answered 0 / 0 / 0. The session's own `/api/auth/me` reads
/// `role: audit-readonly`, the same read-scoped role [`SOR_USER_VAR`]
/// carries. So a session is a full-width READ identity, not a narrowed
/// one.
///
/// AND IT IS NOT THE FORGEABLE-HEADER HOLE. This rule deliberately keys
/// on [`SOR_USER_VAR`] rather than a header NAME, so a probe cannot
/// satisfy it by writing its own privileged literal. A cookie is a
/// different object: measured the same day, `-b
/// 'boss_session=iamtheoperator'` answered **401**, byte-identical to
/// sending no cookie at all. A forged header is accepted by a trusting
/// upstream; a forged session is refused at the door — so admitting a
/// session cannot produce a false PASS, only a loud failure. That
/// asymmetry is the whole argument, and it is why the carve-out needs
/// the text to OBTAIN a session here as well as send one.
const GATEWAY_AUTH_PATH: &str = "/api/auth/";

/// The flags that SEND a cookie on the read. Receiving one into a jar
/// (`-c`) is not enough — the read has to carry it.
const COOKIE_SEND_FLAGS: [&str; 2] = ["-b", "--cookie"];

/// Does this probe hold a session the gateway ISSUED it, and send it?
/// Both halves are required: the POST is what makes the value
/// server-issued, the flag is what puts it on the read.
fn holds_a_gateway_session(probe: &str) -> bool {
    probe.contains(GATEWAY_AUTH_PATH)
        && probe
            .split_whitespace()
            .any(|w| COOKIE_SEND_FLAGS.contains(&w))
}

/// Commands that can perform the read. `python`/`python3` are here
/// because the first measured instance was `urllib.request.urlopen`,
/// not a curl.
const HTTP_CLIENTS: [&str; 6] = [
    "curl",
    "wget",
    "python",
    "python3",
    "boss-api-curl",
    "boss-api-curl.sh",
];

/// The facilities a `python` would have to name to reach the network at
/// all. A `python3` on the right of a pipe reads STDIN; it cannot open a
/// socket without one of these appearing in the text, so their ABSENCE
/// is what tells a parser from a client.
///
/// This is the gap that bit hardest: `boss-api GET … | python3` is the
/// shape CLAUDE.md §Doors steers an operator toward, it is the MOST
/// correct way to read the system of record, and it read as unidentified
/// — measured 28 times across the 449 cars that have ever recorded a
/// probe. Deliberately coarse (whole-text, not per-invocation) and
/// deliberately erring toward refusal: a python that names one of these
/// is a client again whether or not a door is also present, so a door
/// cannot launder a python that reads.
const PYTHON_CAN_READ: [&str; 14] = [
    "urllib",
    "import requests",
    "requests.get",
    "requests.post",
    "requests.request",
    "http.client",
    "httplib",
    "httpx",
    "aiohttp",
    "pycurl",
    "socket",
    "subprocess",
    "os.system",
    "os.popen",
];

/// Could the `python` in this text perform the read itself?
fn python_performs_the_read(probe: &str) -> bool {
    PYTHON_CAN_READ.iter().any(|f| probe.contains(f))
}

fn http_record_client(probe: &str) -> Option<&'static str> {
    if !DIRECT_SOR_SPELLINGS.iter().any(|s| probe.contains(s)) && !probe.contains(SOR_PATH_SPELLING)
    {
        return None;
    }
    invoked_commands(probe).find_map(|(program, arguments)| {
        let (c, _) = record_command(program, &arguments);
        let client = HTTP_CLIENTS.iter().find(|h| **h == c).copied()?;
        if matches!(client, "python" | "python3") && !python_performs_the_read(probe) {
            return None;
        }
        Some(client)
    })
}

/// Which known client consumes record data, regardless of its stated identity.
/// The manual proof door asks this before execution when no reader credential
/// exists (00227628, omitted-client defect 0b4705f8). Identity alone cannot
/// supply that credential. Reuse the HTTP target/parser distinction below;
/// a door-fed parser is not itself another client. `boss-gateway-read` is
/// deliberately different: its published door discards the body and prints
/// only the status for a public denial check. Mixing it with a record client
/// still returns that client. This remains a bounded command scan, not a
/// classifier for arbitrary programs hidden behind shell text.
pub fn record_read_client(probe: &str) -> Option<&'static str> {
    const RECORD_DOORS: [&str; 2] = [SOR_READER, "boss-api"];
    invoked_commands(probe)
        .find_map(|(program, arguments)| {
            let (program, arguments) = record_command(program, &arguments);
            if program == "boss" {
                // The CLI can read the record without spelling a URL. Its
                // published help and these read-free commands cannot:
                // main dispatches them before any API adapter is called.
                // Other CLI commands conservatively require the reader.
                let help = arguments
                    .iter()
                    .any(|a| matches!(*a, "--help" | "-h" | "--version" | "-V"));
                let read_free = arguments.first().is_none_or(|a| {
                    matches!(
                        *a,
                        "help" | "reach" | "probe-door-check" | "dev-control-contract"
                    )
                });
                return (!help && !read_free).then_some("boss");
            }
            RECORD_DOORS.iter().find(|door| **door == program).copied()
        })
        .or_else(|| http_record_client(probe))
}

/// Does this probe read the system of record WITHOUT saying who it is?
/// Returns the client it would read with.
///
/// Two conditions, both required, because either alone is a false
/// refusal: an HTTP client in COMMAND POSITION (the same scan
/// [`needs_absent_tool`] uses, so `grep -c BOSS_JOBS_URL <file>` and
/// `test -n "$BOSS_JOBS_URL"` are mentions, not reads), and the text
/// naming the system of record at all.
///
/// THREE IDENTITIES COUNT, and they are recognised in three different
/// ways. The runner's read-scoped actor ([`SOR_USER_VAR`]) — keyed on
/// the env var, not the header name, for the reason written at
/// [`GATEWAY_AUTH_PATH`]. A gateway session the server ISSUED
/// ([`holds_a_gateway_session`]) — admitted only for a gateway-shaped
/// read, because a cookie identifies a reader at the gateway and says
/// nothing about a read on the jobs API's own port. And a sanctioned
/// door (`boss-api`, [`SOR_READER`]) doing the read while something else
/// parses its stdout — recognised not by naming the door but by
/// [`python_performs_the_read`] finding nothing in the text that could
/// open a socket.
///
/// A reader identified in a FOURTH way still reads as a refusal here,
/// which is why every door that refuses on this rule carries a stated
/// override. What the rule no longer does is refuse the three above —
/// nine such overrides were recorded before 2026-09-11, and an override
/// that routine is read by nobody (CLAUDE.md §Diagnosis).
pub fn reads_the_sor_unidentified(probe: &str) -> Option<&'static str> {
    let direct = DIRECT_SOR_SPELLINGS.iter().any(|s| probe.contains(s));
    if probe.contains(SOR_USER_VAR) {
        return None;
    }
    if !direct && holds_a_gateway_session(probe) {
        return None;
    }
    http_record_client(probe)
}

/// WHY AN UNIDENTIFIED READ IS REFUSED RATHER THAN DOCUMENTED — the
/// measured evidence, in one copy, quoted by every door that refuses on
/// it. The doors differ in what to do instead; they must not differ on
/// what happened (CLAUDE.md §9a).
pub const UNIDENTIFIED_READ_EVIDENCE: &str = "\
Measured 2026-09-10 (61085a9e), one backend, one commit: \
?kind=ship-a-change&status=open was 21 rows for the operator and 0 unidentified; \
/api/yard/status came back trains, dock, held, recent and dock_depth ALL ZERO — a \
confident, well-formed, completely idle yard. /api/workflows was identical for both, \
so nothing in an answer tells you which kind you hit.\n\n\
Why that is refused rather than documented: a PRESENCE assertion fails for the wrong \
reason and someone investigates, but an ABSENCE assertion PASSES FALSELY — 'no open job \
of kind X remains' is green against an empty page the probe was never allowed to see — \
and a recorded proof of nothing closes a car. Prefer asserting the PRESENCE of a named \
thing over the absence of any thing: a count-is-zero or flag-is-false claim against a \
policy-scoped surface is what a narrowed read produces anyway.\n\n\
Measured 2026-09-11 (5dc5159d), the same three queries, three readers: a gateway session \
read 22 / 56 / 703 rows — IDENTICAL to the operator's own door — while unidentified \
against the jobs API's own port they were 0 / 0 / 0. So the silent narrowing is a \
property of the DIRECT port; the gateway answers an unidentified reader 401, loudly. \
Three identities this check can see: the runner's BOSS_SOR_USER, a gateway session the \
server issued (POST /api/auth/guest, sent with curl -b), and a door doing the read while \
something else parses its stdout.";

/// WHEN A PROBE REPORTS FAILURE PRECISELY BECAUSE THE CLAIM HOLDS —
/// the third shape, and the only one whose lie points the other way.
///
/// THE DEFECT (backlog 4fccc595, measured 2026-09-11). Car a0ab90a5 sat
/// unproven for 18 hours on a probe that COULD NOT PASS. Its success
/// path was `jq -e '… | if (<claim holds>) then empty else error(…) end'`
/// — and `jq -e` exits **4** when the filter produces no output, while
/// `empty` is not output at all. So the claim holding made jq exit 4,
/// the trailing `|| exit 1` turned that into 1, and the recorded verdict
/// read "the claim it makes is not holding, or the probe is wrong". The
/// filter was re-run against correct live data the next day and exited 4
/// on all three rows it checks: the probe asserted the negation of what
/// its author meant.
///
/// It is a WARNING wherever it is checked, not a refusal — the doors
/// argue that themselves (`boss prove`'s `admit`), but the fact behind
/// the argument is here: this shape cannot record a false proof. It
/// fails CLOSED, and `boss prove` records nothing on a nonzero exit, so
/// the damage is a stranded car and a misread verdict, never a car
/// closed on evidence of nothing. That is the opposite direction from
/// [`reads_the_sor_unidentified`], which is why the two doors treat them
/// differently.
pub const SELF_CONTRADICTORY_RULE: &str = "jq-e-whose-success-is-empty";

/// The measured evidence for [`asserts_its_own_negation`], in one copy,
/// quoted by every door that says anything about it. The doors differ in
/// what to do instead; they must not differ on what happened
/// (CLAUDE.md §9a).
pub const SELF_CONTRADICTORY_EVIDENCE: &str = "\
Measured 2026-09-11 (4fccc595): `jq -e` exits 4 when its filter produces NO output, and \
`empty` produces none — so `if <claim> then empty else error(…) end` under `-e` exits \
nonzero exactly when the claim HOLDS. Car a0ab90a5 sat unproven for 18 hours on that \
shape; the filter was re-run against correct live data and exited 4 on every row.\n\
The shape that cannot invert asserts positively and prints a token: \
`jq -e '<claim> or error(\"…\")' >/dev/null && echo claim:ok`.";

/// Does this `jq -e` assert the negation of what its author meant?
///
/// Two conditions: a `jq` invocation carrying an exit-status flag
/// (`-e`, a bundled `-re`, or `--exit-status`), and the word `empty`
/// somewhere after it. `-e` means "exit nonzero when the output is
/// false or absent", so a branch that emits `empty` makes success the
/// failing case.
///
/// DELIBERATELY COARSE, and a warning because of it: this does not
/// parse jq, so `jq -e '.name == "empty"'` reads as the shape and gets
/// warned about. The cost when it is wrong is one line a builder reads
/// and ignores; the cost of the alternative is a jq parser to maintain,
/// or 18 hours (4fccc595). A refusal could not be spent this cheaply,
/// which is a second reason this one only warns.
pub fn asserts_its_own_negation(probe: &str) -> bool {
    jq_tails(probe)
        .into_iter()
        .any(|tail| jq_has_exit_status_flag(tail) && has_word(tail, "empty"))
}

/// The text after each `jq` token, where `jq` stands in command
/// position. Not `commands_invoked`'s split: a jq filter is full of
/// `|`, `(` and `)`, so splitting on those takes the flags and the
/// filter into different pieces.
fn jq_tails(probe: &str) -> Vec<&str> {
    let bytes = probe.as_bytes();
    let boundary = |i: usize| -> bool {
        i == 0 || (!(bytes[i - 1] as char).is_alphanumeric() && bytes[i - 1] != b'_')
    };
    probe
        .match_indices("jq")
        .filter(|(i, _)| boundary(*i))
        .filter(|(i, _)| {
            // `jq` itself, not the tail of `jqlang` — and not a path
            // component, which `rsplit('/')` already reduces elsewhere.
            probe[i + 2..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
        })
        .map(|(i, _)| &probe[i + 2..])
        .collect()
}

/// Is there an exit-status flag among this invocation's flags?
///
/// Walks the words in front of the filter, stepping over the values of
/// the flags that take them — `--arg k v` is two words that are not
/// flags, and stopping at the first of them would miss a `-e` written
/// after it.
fn jq_has_exit_status_flag(tail: &str) -> bool {
    const TWO_VALUES: [&str; 2] = ["--arg", "--argjson"];
    const ONE_VALUE: [&str; 6] = [
        "--slurpfile",
        "--rawfile",
        "--indent",
        "-f",
        "--from-file",
        "--jsonarg",
    ];
    let mut words = tail.split_whitespace();
    while let Some(w) = words.next() {
        if !w.starts_with('-') {
            // The filter. Flags are over.
            return false;
        }
        if w == "--exit-status" || (!w.starts_with("--") && w.contains('e')) {
            return true;
        }
        if TWO_VALUES.contains(&w) {
            words.next();
            words.next();
        } else if ONE_VALUE.contains(&w) {
            words.next();
        }
    }
    false
}

/// Does `word` appear in `text` as a whole word?
pub(crate) fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let after = text[i + word.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        before && after
    })
}

/// Does this probe throw away the exit status that would explain its own
/// failure? Returns the status it substitutes.
///
/// The shape is a BARE `|| exit <n>`: the left-hand command's status is
/// replaced by `n` and nothing is printed, so jq's 4-versus-5 (filter
/// produced nothing / filter called `error`) and curl's 7-versus-22
/// (could not connect / the server said no) all arrive as the same
/// number. That is the reduction CLAUDE.md §Diagnosis names: it
/// suppresses OUTPUT, not work, and the cost is paid by whoever is next
/// in front of the failure.
///
/// `|| { echo "…$?"; exit 1; }` is NOT this shape and is not reported:
/// it keeps the evidence before collapsing the status, which is the
/// form the replacement probe on a0ab90a5 used.
pub fn rewrites_its_exit_status(probe: &str) -> Option<i32> {
    probe.split("||").skip(1).find_map(|tail| {
        let mut words = tail.split_whitespace();
        if words.next()? != "exit" {
            return None;
        }
        words
            .next()?
            .trim_end_matches([';', '}', ')'])
            .parse::<i32>()
            .ok()
            .filter(|n| *n != 0)
    })
}

/// WHEN A PROBE COMPARES A NUMBER IT NEVER CHECKED WAS ONE — the fourth
/// shape, and like the two before it one that fails closed.
///
/// THE DEFECT (backlog 0df3af1c, measured 2026-09-14T00:00:25Z on
/// david-asus-minipc). Two landed cars (dd1d872d, 2e4d3bce) and the
/// daily recheck ran probes of the form
/// `b=$(… | jq -r '… | first | .build_s'); if [ "${b:-9999}" -lt 200 ]`.
/// The query matched nothing, so `first` was `null` and `jq -r` printed
/// the four-character string `null` — which is not empty, so the `:-`
/// default did nothing — and `[` wrote `[: null: integer expression
/// expected` to stderr, exited 2, and fell into the else branch. The
/// cars sat UNPROVEN behind a stderr nobody reads until an operator
/// rewrote both probes by hand at 16:36Z.
///
/// Returns the NAME of the variable under the first unguarded numeric
/// test, so the warning can say which one to guard, or `None` when
/// there is no such test or the text guards against a non-number
/// somewhere. A guard is one of the two things that actually stop the
/// string reaching `[`:
///
/// - a jq-side `// empty` or `select(. != null)` on the VALUE, so that
///   a missing number prints nothing at all; or
/// - a shell-side non-digit check — `case "$b" in ''|*[!0-9]*) …` or
///   `[[ "$b" =~ ^[0-9]+$ ]]` — before the test.
///
/// THREE THINGS DELIBERATELY NOT COUNTED, because both measured probes
/// carried all three and failed anyway: a `${b:-9999}` default (guards
/// EMPTY, not `null`); a `select(.field != null)` inside the array (the
/// array is then empty and `first` of it is still `null`); and an
/// `exit 75` in the else branch (reached only after the test has
/// already errored). Any one of them counting would have exempted the
/// probes this exists to catch.
///
/// A VARIABLE THE SHELL COUNTED NEEDS NO GUARD, and is not reported:
/// one whose every assignment is `n=$(… | grep -c …)` or
/// `n=$(… | wc -l)` (`counted_by_the_shell`). This used to be
/// reported "though it cannot be `null`", at a cost this comment called
/// one line a builder reads and ignores — and that was the cost: car
/// 59c8ea8a's four `grep -c` counts drew it, the fixtures of 8ac42ee5
/// drew it, and a warning that is usually wrong teaches every builder
/// to read past the one that is right (backlog 0e4e8c73). The `${n:-0}`
/// those probes also carry is still NOT a guard on its own; the count
/// is what makes them safe, and a jq-read number behind the same
/// default is still reported.
///
/// DELIBERATELY COARSE, like its two siblings, and a warning because of
/// it: a `case` anywhere in the text counts for every test in it, and a
/// count read any way but the last stage of a pipeline (`wc -l < f`,
/// `grep -c x file`) is still reported. The cost when it is wrong is one
/// line a builder reads and ignores; the cost of the alternative is a
/// shell parser, or a car unproven for a day.
pub fn compares_an_unguarded_number(probe: &str) -> Option<&str> {
    if guards_against_a_non_number(probe) {
        return None;
    }
    NUMERIC_TEST_OPERATORS.iter().find_map(|op| {
        probe
            .match_indices(op)
            .filter(|(i, _)| {
                // The operator as a whole word: `-lt` and not `-lte`,
                // and not the tail of `--lt`.
                let before = probe[..*i].chars().next_back();
                let after = probe[i + op.len()..].chars().next();
                before.is_some_and(char::is_whitespace) && after.is_none_or(char::is_whitespace)
            })
            .find_map(|(i, _)| {
                tested_variable(&probe[..i]).filter(|name| !counted_by_the_shell(probe, name))
            })
    })
}

/// Is every assignment of `name` in the text a count the shell prints —
/// `name=$(… | grep -c …)` or `name=$(… | wc -l)`, optionally followed
/// by `|| true` or `|| :` — and is there at least one? Such a variable
/// holds digits whatever happened upstream: the count reads stdin, so a
/// failed `git show` in front of it yields `0`, never `null` or nothing
/// (backlog 0e4e8c73). The count must be the LAST stage of a pipeline
/// of two or more: a `grep -c pat file` prints nothing at all when the
/// file is missing, and anything after the count (a `jq`, an `echo`)
/// prints what it likes. Quotes are respected, so an `echo "n=$n"` is
/// not an assignment and a `(` in a grep pattern does not end the
/// substitution early; a `$(` opens a fresh quoting context, as it does
/// in the shell, so `n="$(… | wc -l)"` reads the same as the bare form.
fn counted_by_the_shell(probe: &str, name: &str) -> bool {
    let bare = unquoted_bytes(probe);
    let assignments: Vec<usize> = probe
        .match_indices(&format!("{name}="))
        .map(|(i, _)| i)
        .filter(|&i| bare[i] && at_command_position(probe, &bare, i))
        .collect();
    !assignments.is_empty()
        && assignments.iter().all(|&i| {
            let value = &probe[i + name.len() + 1..];
            value
                .strip_prefix("$(")
                .or_else(|| value.strip_prefix("\"$("))
                .and_then(substitution_body)
                .is_some_and(is_a_piped_count)
        })
}

/// One flag per byte: is it outside every quote and not escaped? A
/// quote character itself is not bare. Coarse, like the scans around
/// it: a `"` nested inside a `$(…)` inside double quotes closes the
/// outer quote here, which leaves the variable reported, not excused.
fn unquoted_bytes(text: &str) -> Vec<bool> {
    let mut bare = vec![false; text.len()];
    let (mut single, mut double, mut escaped) = (false, false, false);
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if single {
            single = c != '\'';
        } else if c == '\\' {
            escaped = true;
        } else if c == '\'' && !double {
            single = true;
        } else if c == '"' {
            double = !double;
        } else if !double {
            bare[i] = true;
        }
    }
    bare
}

/// Does an assignment at `i` start a command — at the start of the
/// text, after an unquoted separator, or after a keyword that takes one?
fn at_command_position(text: &str, bare: &[bool], i: usize) -> bool {
    let head = text[..i].trim_end_matches([' ', '\t']);
    match head.char_indices().next_back() {
        None => true,
        Some((j, c)) if ";\n&|({".contains(c) => bare[j],
        Some(_) => ["then", "do", "else", "local", "export", "readonly"]
            .iter()
            .any(|kw| {
                head.strip_suffix(kw).is_some_and(|rest| {
                    rest.chars()
                        .next_back()
                        .is_none_or(|c| c.is_whitespace() || c == ';')
                })
            }),
    }
}

/// The text of a `$(…)` up to its closing `)`, given everything after
/// the `$(`. The inside is its own quoting context, as in the shell.
fn substitution_body(after_open: &str) -> Option<&str> {
    let bare = unquoted_bytes(after_open);
    let mut depth = 0usize;
    after_open
        .char_indices()
        .filter(|(i, _)| bare[*i])
        .find_map(|(i, c)| match c {
            '(' => {
                depth += 1;
                None
            }
            ')' if depth == 0 => Some(&after_open[..i]),
            ')' => {
                depth -= 1;
                None
            }
            _ => None,
        })
}

/// Is `body` a pipeline of two or more stages ending in `grep -c` /
/// `grep --count` or exactly `wc -l`, with nothing after it but an
/// optional `|| true` or `|| :`?
fn is_a_piped_count(body: &str) -> bool {
    let bare = unquoted_bytes(body);
    let bytes = body.as_bytes();
    // Where the pipeline ends: the first unquoted `||`, `&&`, `&`, `;`
    // or newline outside a nested `(…)`, or the end of the body.
    let mut depth = 0usize;
    let mut pipes = Vec::new();
    let mut stop = None;
    for (i, &b) in bytes.iter().enumerate() {
        if !bare[i] {
            continue;
        }
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'|' if depth == 0 && bytes.get(i + 1) != Some(&b'|') => pipes.push(i),
            b'|' | b'&' | b';' | b'\n' if depth == 0 => {
                stop = Some(i);
                break;
            }
            _ => {}
        }
    }
    let pipeline_end = stop.unwrap_or(body.len());
    let tail_is_harmless = stop.is_none_or(|s| {
        body[s..]
            .strip_prefix("||")
            .is_some_and(|rest| matches!(rest.trim(), "true" | ":"))
    });
    let Some(&last_pipe) = pipes.last() else {
        return false;
    };
    if !tail_is_harmless {
        return false;
    }
    let last_stage = &body[last_pipe + 1..pipeline_end];
    // A word counts as a flag only if it begins outside quotes: a `-c`
    // inside a quoted pattern is text, not an option.
    let start = last_pipe + 1;
    let words: Vec<(&str, bool)> = last_stage
        .split_whitespace()
        .map(|w| {
            let at = start + (w.as_ptr() as usize - last_stage.as_ptr() as usize);
            (w, bare[at])
        })
        .collect();
    match words.first() {
        Some(&("grep" | "egrep" | "fgrep", true)) => words[1..].iter().any(|&(w, unquoted)| {
            unquoted
                && (w == "--count"
                    || (w.starts_with('-') && !w.starts_with("--") && w.contains('c')))
        }),
        Some(&("wc", true)) => words[1..].iter().map(|&(w, _)| w).eq(["-l"]),
        _ => false,
    }
}

/// The shell's six integer comparisons — the operators `[` and `[[`
/// refuse a non-integer operand for.
const NUMERIC_TEST_OPERATORS: [&str; 6] = ["-lt", "-gt", "-le", "-ge", "-eq", "-ne"];

/// The variable a test's left operand expands, if the operand IS a
/// variable and the word in front of it is a test command. `head` is
/// the text up to the operator.
///
/// `"${b:-9999}"`, `"$b"`, `${s}` and `$s` all name their variable; a
/// literal (`[ 1 -lt 2 ]`) or a substitution (`$(wc -l)`) names none. A
/// `!` in front of the operand is stepped over, and `test` counts
/// alongside the two brackets because it is the same builtin.
fn tested_variable(head: &str) -> Option<&str> {
    let mut words = head.split_whitespace().rev();
    let operand = words.next()?;
    let command = words.find(|w| *w != "!")?;
    if !matches!(command, "[" | "[[" | "test") {
        return None;
    }
    let name = operand
        .trim_matches('"')
        .strip_prefix('$')?
        .trim_start_matches('{');
    let end = name
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(name.len());
    (end > 0).then(|| &name[..end])
}

/// Does the text, anywhere, stop a non-number before it reaches a
/// test? Whitespace is dropped first so `select(. != null)` and
/// `select(.!=null)` read the same; `select(.field != null)` does not,
/// and must not (see [`compares_an_unguarded_number`]). This judges the
/// TEXT; a variable that needs no guard because of what produced it is
/// judged per variable, by [`counted_by_the_shell`].
fn guards_against_a_non_number(probe: &str) -> bool {
    let packed: String = probe.split_whitespace().collect();
    packed.contains("//empty")
        || packed.contains("select(.!=null)")
        || packed.contains("[!0-9]")
        || packed.contains("[^0-9]")
        || (packed.contains("=~") && packed.contains("[0-9]"))
}

/// WHEN A PROBE READS GIT TIME AS A STRING WITH AN OFFSET — the fifth
/// shape, and unlike the three before it one that fails OPEN, so it is
/// REFUSED where they are warned about.
///
/// THE DEFECT (backlog c0ac92b8, measured 2026-09-18 on car 746a1fac).
/// The arrival probe asked whether the newest `retire` in the audit
/// tail came AFTER the train's commit, and asked it as a string
/// compare: `git log --format=%cI` on one side, the audit row's
/// timestamp on the other. The conductor writes the train commit with
/// a -07:00 offset (`2026-09-18T07:43:00-07:00`) and the audit log
/// writes UTC (`2026-09-18T12:18:29+00:00`), so `12:18` read as later
/// than `07:43` — though 07:43-07:00 is 14:43Z, two hours LATER. The
/// probe ran 17 s before the operator's retire, saw only a retire that
/// predated the fix, and should have said not-yet; it said FAILED, and
/// the car stood red in the shed until an operator re-ran it by hand.
/// With the offsets the other way round the same compare answers PASS
/// for an event that never happened — a string compare of mixed-offset
/// timestamps lies in BOTH directions, which is why this is a refusal
/// and not a warning: it can record a proof of nothing.
///
/// Returns the first offset-bearing git date spelling in the text.
/// DELIBERATELY THE TOKEN, NOT THE COMPARE: whether the string reaches
/// a `[ … \> … ]` would take a shell parser to know honestly, and the
/// fix is the same either way — `git log --format=%ct` is already an
/// epoch, `date -u -d "$ts" +%s` makes the other side one, and two
/// integers compare with `-gt`. Guard the empty case FIRST: `date -d ''`
/// answers today's midnight, not an error (the reclaim-refs builder hit
/// that sibling on the same day).
pub fn reads_git_time_with_an_offset(probe: &str) -> Option<&'static str> {
    GIT_TIME_WITH_AN_OFFSET
        .iter()
        .copied()
        .find(|t| probe.contains(t))
}

/// The `git log` spellings that print a timestamp carrying the
/// committer's or author's UTC offset — ISO strict (`%cI`), ISO-like
/// (`%ci`), their author twins, and the `--date=` forms that make `%cd`
/// / `%ad` print the same (`iso`, `iso-strict`, `iso8601`, `rfc2822`).
/// `%ct` / `%at` and `--date=unix` print epoch seconds and are not here.
pub const GIT_TIME_WITH_AN_OFFSET: [&str; 6] =
    ["%cI", "%ci", "%aI", "%ai", "--date=iso", "--date=rfc"];

/// THE REWRITE A DATED CLAIM TAKES, as a literal so the ONE copy can be
/// `concat!`ed into [`GIT_TIME_STRING_EVIDENCE`] as well as stand on
/// its own as [`CAR_INSTANT_RECIPE`] (CLAUDE.md §9a: a recipe that
/// lived in two texts would drift, and this one is what a builder
/// copies).
macro_rules! car_instant_recipe {
    () => {
        "  since=${BOSS_CAR_CONVERGED_AT}\n  \
case ${since:-empty} in empty|*[!0-9]*) echo 'not yet: this car has not converged here'; exit 75;; esac\n  \
seen=$(date -u -d \"$ts\" +%s)\n  \
[ \"$seen\" -gt \"$since\" ] && echo claim:ok"
    };
}

/// The measured evidence for [`reads_git_time_with_an_offset`], in one
/// copy, quoted by every door that refuses on it. The doors differ in
/// what to do instead; they must not differ on what happened
/// (CLAUDE.md §9a).
pub const GIT_TIME_STRING_EVIDENCE: &str = concat!(
    "\
Measured 2026-09-18 (c0ac92b8, car 746a1fac): the arrival probe compared `git log \
--format=%cI` — the train commit's committer date, which the conductor writes with a \
-07:00 offset (2026-09-18T07:43:00-07:00) — against the audit tail's UTC timestamps as \
STRINGS, so 12:18Z read as later than 07:43(-07:00), which is 14:43Z. The probe ran 17 s \
before the operator's act, saw a retire that predated the fix, and answered FAILED where \
not-yet was true; the car stood red in the shed until an operator re-ran it. With the \
offsets the other way round the same compare answers PASS for an event that never \
happened.\n\
Compare epochs, never ISO strings with mixed offsets — and date the cutoff from the car's \
own converged instant, never from a HEAD that moves with every train (a92571a6):\n  \
ts=$(boss-sor-read '/api/...' | jq -r '... // empty')\n  \
[ -n \"$ts\" ] || { echo 'not yet: no <event> recorded'; exit 75; }\n",
    car_instant_recipe!(),
    "\nThe empty guard comes FIRST: `date -d ''` answers today's midnight, not an error."
);

/// The rule id a door records when an operator overrides a refusal on
/// it. Short, stable, and greppable across recorded proofs — an
/// override nobody can find later is the defect it was meant to avoid.
pub const UNIDENTIFIED_RULE: &str = "reads-the-sor-unidentified";

/// The rule id for [`reads_git_time_with_an_offset`], recorded the same
/// way when overridden.
pub const GIT_TIME_RULE: &str = "reads-git-time-with-an-offset";

/// THE CAR'S OWN CONVERGENCE INSTANT, in epoch seconds — promised to
/// every recorded probe by the doors that run one (`boss prove`, both
/// unattended and by hand), resolved from the car's `merge_ref` in the
/// checkout the probe runs in. FIXED: a car converges once, and the
/// commit time of its own merge does not move afterwards.
///
/// A probe that needs "did the qualifying event happen after my change
/// landed?" compares against this and nothing else. The variable is
/// ABSENT when the car's merge is not in this checkout — which is the
/// honest not-yet, and the reason the recipe guards it first.
pub const CAR_CONVERGED_AT_VAR: &str = "BOSS_CAR_CONVERGED_AT";

/// The merge commit [`CAR_CONVERGED_AT_VAR`] was read from, handed over
/// beside it so a probe can name it in its own not-yet line.
pub const CAR_MERGE_REF_VAR: &str = "BOSS_CAR_MERGE_REF";

/// WHEN A PROBE DATES ITS CUTOFF FROM A TARGET THAT MOVES — the sixth
/// shape, and a warning rather than a refusal because it fails CLOSED:
/// the probe answers 75 (not yet) forever, never a false green.
///
/// THE DEFECT (backlog a92571a6, measured 2026-09-19). A probe of the
/// common shape asks whether its qualifying event happened after the
/// converged checkout's HEAD — `since=$(git log -1 --format=%ct HEAD)`
/// — and the forge's checkout converges on main after EVERY train,
/// about 28 a day. So the goalpost advances every ~50 minutes while
/// the car sits, and the claim silently becomes "this change worked
/// more recently than any other change landed", which is not what
/// proven means. Car 372ac8fd answered not-yet twice with its event
/// having fired both times, its message moving from a 2026-09-18T18:23
/// packet to a 2026-09-19T08:52 one because HEAD had moved further
/// each time. Worse for anything rarer than a train: car 1e7c5a98
/// waits on a DAILY sweep and compared against a HEAD forty minutes
/// old, so it is not slow to prove but effectively unprovable — any
/// car whose qualifying event is less frequent than convergence is
/// starved by construction.
///
/// Returns the offending command, as written. DELIBERATELY COARSE like
/// its siblings: a segment that runs `git`, prints an epoch (`%ct`,
/// `%at`, `--date=unix`) and names `HEAD` as a REVISION is reported.
/// `git show HEAD:<path>` reads a file and is left alone — the "has my
/// change converged?" leg of the same probe, which is correct.
pub fn compares_against_a_moving_head(probe: &str) -> Option<&str> {
    const EPOCH_FORMATS: [&str; 3] = ["%ct", "%at", "--date=unix"];
    probe
        .split(['|', '&', ';', '\n', '(', ')', '`', '{', '}'])
        .map(str::trim)
        .find(|segment| {
            segment.contains("git")
                && EPOCH_FORMATS.iter().any(|f| segment.contains(f))
                && names_head_as_a_revision(segment)
        })
}

/// Does this segment name `HEAD` as a revision rather than as the left
/// half of a `HEAD:<path>` file read? The word must stand alone: not
/// followed by `:`, and not part of a longer word (`AHEAD`, `HEADER`).
fn names_head_as_a_revision(segment: &str) -> bool {
    segment.match_indices("HEAD").any(|(i, _)| {
        let before = segment[..i].chars().next_back();
        let after = segment[i + 4..].chars().next();
        before.is_none_or(|c| !c.is_alphanumeric() && c != '_')
            && after.is_none_or(|c| c != ':' && !c.is_alphanumeric() && c != '_')
    })
}

/// The measured evidence for [`compares_against_a_moving_head`], in one
/// copy, quoted by every door that says it (CLAUDE.md §9a).
pub const MOVING_HEAD_EVIDENCE: &str = "\
Measured 2026-09-19 (a92571a6), running six shed cars by hand on the forge: 3 of 3 \
residual failures shared this root cause, and the frequency of the waited-on event \
predicted it exactly — hourly races the goalpost, daily loses it, twice-daily loses it. \
Two different cars reported the SAME cutoff instant, 2026-09-19T16:00:56, the converged \
HEAD of a train that had landed minutes earlier and had nothing to do with either car.";

/// The promised instant, guarded the way a missing number is guarded
/// everywhere else — because a car whose merge is not in this checkout
/// has not converged, and NOT YET is the true answer there.
pub const CAR_INSTANT_RECIPE: &str = car_instant_recipe!();

/// The measured evidence for [`counts_a_page_it_may_not_have_read`],
/// in one copy, quoted by every door that says it (CLAUDE.md §9a).
pub const TRUNCATED_PAGE_EVIDENCE: &str = "\
Measured 2026-09-20 (e7cf78c6) across every recorded probe: 49 read a list with a page \
size, and 33 of them never ask whether they saw all of it. Car ead4a6ed asked for 300 \
rows against a live total of 345 and the one qualifying row sat in the unread tail, so \
the probe could have answered not-yet forever while the event it waited on had already \
happened; the ops-runner's queue gauge (2cfb4562) reads 100 the same way, and a depth of \
exactly 100 cannot be told from at-least-100. Neither was found by a check. Both were \
found because somebody happened to read the two numbers next to each other.\n\
Take ONE body and judge the page against the list before counting anything in it:\n  \
body=$(boss-sor-read '/api/jobs?kind=gate-run&limit=300')\n  \
rows=$(printf '%s' \"$body\" | jq '.data | length'); seen=$(printf '%s' \"$body\" | jq '.total')\n  \
case ${rows:-empty}/${seen:-empty} in *empty*) echo 'not yet: the read answered nothing'; exit 75;; esac\n  \
[ \"$rows\" -eq \"$seen\" ] || { echo \"not yet: read $rows of $seen — widen the page\"; exit 75; }";

/// The measured evidence for
/// [`greps_a_name_where_a_definition_is_meant`], in one copy, quoted by
/// every door that says it (CLAUDE.md §9a).
pub const MENTION_NOT_DEFINITION_EVIDENCE: &str = "\
Measured 2026-09-20 (e7cf78c6): a probe counted a bare identifier in a source file to \
prove the function it names had landed, and matched the DOC COMMENT above the call site \
instead of the definition — a nonzero count, a green proof, and nothing defined. grep is \
line-based and a name appears on every line that mentions it: the import, the call, the \
comment, the test, the changelog.\n\
Quote what makes it a definition, keyword and all — 'pub fn <name>', 'pub const <NAME>', \
'^<name>()' for a shell function — so the one line that defines it is the only line that \
can match.";

/// WHEN A PROBE COUNTS A PAGE IT MAY NOT HAVE READ — the seventh
/// shape, and the first that can fail OPEN as well as closed.
///
/// THE DEFECT (backlog e7cf78c6, measured 2026-09-20 across all 49
/// recorded probes that read a list: 33 never ask whether they saw all
/// of it). `{"data":[…300 rows…],"total":345}` is a CORRECT response to
/// a page request, and it is byte-identical in shape to the whole list,
/// so a probe that counts the rows has silently answered a smaller
/// question. Car ead4a6ed asked for 300 against a live total of 345
/// with its one qualifying row in the unread tail: it could have said
/// not-yet forever about an event that had already happened. The same
/// read in the ops-runner's queue gauge (2cfb4562) reports 100 as the
/// depth, where a depth of exactly 100 and a depth of "at least 100"
/// are the same sentence.
///
/// Returns the page-size token as written, so the warning can name it.
/// Three conditions, all required, and each one is there to keep a
/// correct probe quiet:
///
/// - a `limit=` in QUERY POSITION (after `?` or `&`), because that is
///   the read that can be truncated;
/// - a COUNT taken client-side (`length`, `wc -l`, `grep -c`), because
///   counting a set is the claim a partial set breaks — a probe that
///   reads `limit=1 … .data[0].at` takes the newest row the server
///   ordered for it and is correct;
/// - and no mention of `total` anywhere, because the one body that
///   carries both numbers is the fix, and a probe that names it has
///   either done the comparison or is about to.
///
/// WARNING, NOT REFUSAL — and the argument is NOT its siblings'. This
/// shape does not always fail closed: a probe asserting an ABSENCE over
/// a truncated page ("no row since the cutoff matches the bad shape")
/// records a false GREEN, which is the direction that made
/// [`reads_git_time_with_an_offset`] a refusal. What keeps it a warning
/// is decidability: `limit=` is right far more often than it is wrong
/// (16 of the 49 measured probes pair it with `.total` already, and a
/// page read with no count at all is correct), the scan is a coarse
/// text match that cannot tell an API read from a `grep` for the
/// literal string `limit=`, and a refusal that fires on a correct probe
/// costs a builder a re-park and teaches them to route around the door.
/// So it is said LOUDLY, at the two doors with a human in front of them
/// — `boss gate --park-probe` and `boss prove` — where the cost of
/// being wrong is one line read and ignored.
pub fn counts_a_page_it_may_not_have_read(probe: &str) -> Option<&str> {
    if has_word(probe, "total") || !counts_the_rows(probe) {
        return None;
    }
    page_size_token(probe)
}

/// Does this text reduce rows to a NUMBER? The three spellings a probe
/// uses: jq's `length`, `wc -l` over the lines, and `grep -c` over
/// them.
fn counts_the_rows(probe: &str) -> bool {
    has_word(probe, "length") || probe.contains("wc -l") || probe.contains("grep -c")
}

/// The `limit=<n>` token in query position, as written. `?`/`&` in
/// front is what separates a page request from the word appearing in
/// prose or in a pattern.
fn page_size_token(probe: &str) -> Option<&str> {
    probe.match_indices("limit=").find_map(|(i, _)| {
        let before = probe[..i].chars().next_back()?;
        if before != '?' && before != '&' {
            return None;
        }
        let rest = &probe[i + "limit=".len()..];
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        (digits > 0).then(|| &probe[i..i + "limit=".len() + digits])
    })
}

/// The measured evidence for [`clears_a_caller_from_the_gate_log_alone`],
/// in one copy, quoted by every door that says it (CLAUDE.md §9a).
pub const GATE_LOG_ALONE_EVIDENCE: &str = "\
Measured 2026-10-08 (ce72aea9, finding F1 of review d434e1b0): the machine gate states a \
caller's FIRST request on the log and only counts the rest. Its tally is keyed by (peer, \
user, method, route, presented); a request whose key already has a row adds one to that \
row's count, moves its last_seen, and writes no fact. So the log holds one would-refuse \
fact per caller key per PROCESS, not one per request: the ML batch sends seven tokenless \
POSTs a night and the log holds one fact a night. A caller already tallied before the cut \
writes no new fact after it unless the service restarted, and 'no fact after the cut' is \
then true of a caller that presented nothing. Eight recorded car probes held that shape \
on the day it was measured, five of them on cars already recorded PROVEN.\n\
Read the same window's LIVE tally as well, for the service the caller calls, and answer \
not-yet when it cannot be read whole — an overflowed tally names no caller.\n\
And the live rows clear a caller only for the stretch the tally RECORDED (backlog a3b383c5, \
review aa1a9c75 of car 59e0d3dd): the tally lives in memory, so every jobs restart — every \
train — empties it, and a gate in `off` records nothing. An empty tally that began after \
the cut is silence about a stretch it never watched, and on an hourly recheck it usually \
did. So the reading is a not-yet, never a pass, unless its recording_since is at or before \
the cut, its mode is report or enforce, and both overflows are empty:\n  \
live=$(boss-sor-read \"/api/events/gate-window?gate=machine-gate&hours=$hours\" | jq -r --argjson cut \"$cut\" '\n    \
def epoch: sub(\"\\\\.[0-9]+\"; \"\") | fromdateiso8601;\n    \
([ .live[]? | select(.service == \"jobs\") ] | first) as $j\n    \
| if $j == null or $j.error != null or (($j.snapshot.rows | type) != \"array\") then \"unreadable\"\n    \
elif ($j.snapshot.mode != \"report\" and $j.snapshot.mode != \"enforce\") or $j.snapshot.overflow != 0\n      \
or (($j.snapshot.source_overflow // []) | length) != 0 or ($j.snapshot.recording_since | type) != \"string\"\n      \
or ($j.snapshot.recording_since | epoch) > $cut then \"uncovered\"\n    \
else ([ $j.snapshot.rows[] | select(.user == \"<the caller>\" and .presented == \"none\") | select((.last_seen | epoch) > $cut) ] | length | tostring) end')\n  \
case ${live:-empty} in uncovered) echo 'not yet: the live tally did not record the whole window'; exit 75;; unreadable|empty|*[!0-9]*) echo 'not yet: the live tally could not be read whole'; exit 75;; esac\n  \
if [ \"$live\" -gt 0 ]; then echo \"FAILED: $live tokenless row(s) seen since the cut\"; exit 1; fi";

/// What a probe's text must read of the live tally before its rows may
/// clear a caller (backlog a3b383c5): WHEN the tally began, WHETHER it
/// was recording, and WHETHER it held every key — the three ways an
/// empty tally is silence rather than evidence. One list, read by
/// `reads_the_live_tally_with_its_coverage` and named in the evidence
/// above (§9a).
pub const LIVE_TALLY_COVERAGE: [&str; 3] = ["recording_since", ".mode", ".overflow"];

/// The rule id for [`clears_a_caller_from_the_gate_log_alone`], recorded
/// on a car's `proof_attempt` by the one door that REFUSES the shape —
/// the unattended run-car-probe rule, which has no person to warn.
pub const GATE_LOG_ALONE_RULE: &str = "clears-a-caller-from-the-gate-log-alone";

/// The two kinds a tokenless request is stated under on the gate's log:
/// `would_refuse` while the gate reports, `refused` once it enforces.
/// Both are written by `MachineGate::record` on a key's first sighting
/// and by nothing afterwards.
const GATE_MISS_KINDS: [&str; 2] = ["machine_gate.would_refuse", "machine_gate.refused"];

/// What [`clears_a_caller_from_the_gate_log_alone`] names when the
/// probe counts `log.dirty` and names NO fact kind at all — car
/// 59e0d3dd's spelling (`[.log.dirty[] | select(.payload.key.user ==
/// …)] | length`). `log.dirty` holds only would-refuse, refusal and
/// overflow facts (`Window::dirty`, boss-core `gate_evidence.rs`), so a
/// caller filter over it IS a count of the two once-per-key kinds,
/// whether or not it says so (review 4ce5ca85 B2, e8f13664 FN5).
const NO_KIND_NAMED: &str = "machine_gate.would_refuse or .refused (no kind named)";

/// What [`clears_a_caller_from_the_gate_log_alone`] names when the
/// probe reads NO log and clears a caller from the live tally's rows
/// without what says the tally watched the whole window (backlog
/// 002f5f31). The predicate kept its name and its rule id, because the
/// refusals already recorded on cars carry that id; the doors say which
/// reading it was through [`gate_log_alone_heading`] and
/// [`gate_log_alone_reading`].
pub const LIVE_ROWS_ALONE: &str = "the live tally's rows";

/// The heading every door gives what
/// [`clears_a_caller_from_the_gate_log_alone`] found — one copy, so the
/// three doors cannot say three different things (§9a).
pub fn gate_log_alone_heading(found: &str) -> &'static str {
    if found == LIVE_ROWS_ALONE {
        "CLEARS A CALLER FROM A LIVE TALLY IT DOES NOT SHOW WATCHED THE WINDOW"
    } else {
        "CLEARS A CALLER FROM THE GATE LOG ALONE"
    }
}

/// What the probe read and what it left out, as every door says it
/// (backlog 002f5f31 item 2). The three doors used to say the probe
/// "never reads the live tally's `snapshot.rows`", which is false of a
/// probe that read the rows without their coverage — car 217c2d66's
/// shape — and says nothing true of one that read only the rows.
pub fn gate_log_alone_reading(found: &str) -> String {
    let coverage = "its `recording_since` compared with the cut, its `.mode` and its `.overflow`";
    if found == LIVE_ROWS_ALONE {
        format!(
            "it counts {found} (`.live[].snapshot.rows`, or `/api/machine-gate/misses`) and \
             never reads what says that tally watched the whole window — {coverage} — so a \
             tally the service started after the cut, as every train restarts it, is silence \
             about a stretch it never watched, and a caller that sent nothing but tokenless \
             requests before that restart passes"
        )
    } else {
        format!(
            "it counts `{found}` facts in the gate window's `.log.dirty` and never reads the \
             live tally's `.live[].snapshot.rows` together with what says that tally watched \
             the whole window — {coverage} — so a caller the running service had already \
             tallied before the cut passes whatever it sends"
        )
    }
}

/// WHEN A PROBE CLEARS A CALLER FROM THE GATE LOG ALONE — the tenth
/// shape, and one that fails OPEN.
///
/// THE DEFECT (backlog ce72aea9, measured 2026-10-08). `boss-core`'s
/// `MachineGate::record` looks the request's key up in the tally, and
/// when a row is already there it increments the row and RETURNS — the
/// emit is below that return. The gate-window's `.log.dirty` therefore
/// holds one `machine_gate.would_refuse` per caller key per process. A
/// probe that reads "no would-refuse fact from caller X after the cut,
/// so X presents the token" is true of every caller the running process
/// had already tallied before the cut, whatever it sent afterwards. Car
/// f636c71b's first probe was this shape and was replaced by a
/// same-head re-gate; of the eight other cars measured carrying it,
/// five had landed and been recorded PROVEN on it.
///
/// Returns the fact kind as written (or [`NO_KIND_NAMED`]), so the
/// warning can name it. Four conditions, all required, each there to
/// keep a correct probe quiet:
///
/// - it reads the `gate-window`;
/// - it reads that window's `log.dirty` — the list a clean claim is
///   counted over;
/// - it names a kind the gate writes once per key (`would_refuse`,
///   `refused`), OR names no `machine_gate.` kind at all. A window read
///   for its roster or its coverage never touches `log.dirty`; one that
///   names ANOTHER kind there (`machine_gate.asked`, counted to show the
///   reader files no ask as dirty) is asking how the reader classifies,
///   which this gap cannot break. But a `log.dirty` count that names no
///   kind is counting the once-per-key kinds under another spelling:
///   car 59e0d3dd carried exactly that, and cars f6e406bf and cee7d4bb
///   were recorded PROVEN on it by the unattended door (measured
///   2026-10-10, review 4ce5ca85 B2) — the condition that used to
///   require a named kind let every one of them through;
/// - and it never takes the second reading WHOLE: the live tally's rows
///   (`snapshot.rows`, or `/api/machine-gate/misses`), where every
///   request moves a `last_seen` whether or not a fact was written,
///   together with the tally's coverage — [`LIVE_TALLY_COVERAGE`], see
///   `reads_the_live_tally_with_its_coverage`. Rows read without it
///   used to pass here (review aa1a9c75 of car 59e0d3dd), and an
///   hourly recheck usually reads a tally a train restarted after the
///   cut, so its silence covers none of the window and the log alone
///   judged after all (backlog a3b383c5).
///
/// WARNING, NOT REFUSAL, on its siblings' argument and no stronger one:
/// the text cannot tell an ABSENCE assertion ("no fact since the cut"),
/// which this gap turns into a false green, from a PRESENCE assertion
/// ("the gate did record this caller"), which the log answers correctly
/// and which fails closed. So it is said at the two doors with a reader
/// — `boss gate --park-probe` and `boss prove` — and its text says which
/// way it fails. The door with NO reader, the unattended run-car-probe
/// rule, refuses it instead under [`GATE_LOG_ALONE_RULE`]: there a warning
/// is read by nobody, and recording was measured to file false proofs.
/// And since 5605c2b5 `boss gate --park-probe` refuses it too: all ten
/// false proofs were parked past its warning, and once the unattended
/// door refuses the shape a car parked with it can never be machine-
/// proven — so the warning there only deferred a refusal to the moment
/// the car could no longer be re-parked. `boss prove` alone still warns.
///
/// THE LIVE ROWS ALONE ARE THE SAME SHAPE (backlog 002f5f31, from
/// builder run 4a89c5cb). A probe that reads no log and clears a caller
/// from the live tally's rows — without the coverage above — is the
/// repair with the half that made it a repair left out, and until this
/// it met no detector at any door, because `log.dirty` was the first
/// condition here. It is named as [`LIVE_ROWS_ALONE`] when it reads the
/// tally from the system of record (the gate window, or the gate's own
/// misses door), takes its rows, and filters them by a caller or by a
/// tokenless presentation; a tally read for its bounds or its mode,
/// and a source grep for the words, clear no caller and are left alone.
pub fn clears_a_caller_from_the_gate_log_alone(probe: &str) -> Option<&'static str> {
    if reads_the_live_tally_with_its_coverage(probe) {
        return None;
    }
    let from_the_log = (probe.contains("gate-window") && probe.contains("log.dirty"))
        .then(|| {
            GATE_MISS_KINDS
                .iter()
                .find(|kind| probe.contains(*kind))
                .copied()
                .or_else(|| (!probe.contains("machine_gate.")).then_some(NO_KIND_NAMED))
        })
        .flatten();
    from_the_log.or_else(|| clears_a_caller_from_the_live_rows(probe).then_some(LIVE_ROWS_ALONE))
}

/// Does this probe read the live tally's ROWS from the system of record
/// — the gate window's `snapshot.rows`, or the misses door's `.rows`?
fn reads_the_live_rows(probe: &str) -> bool {
    (probe.contains("gate-window") && probe.contains("snapshot.rows"))
        || (probe.contains("machine-gate/misses") && probe.contains(".rows"))
}

/// Does it read those rows to CLEAR a caller — filtered by who sent
/// them, or by a tokenless presentation (`"none"`, `"mismatch"`)? A
/// tally read for the room each kind has (car 1dff2293) filters by
/// `"asked"` and names no caller.
fn clears_a_caller_from_the_live_rows(probe: &str) -> bool {
    reads_the_live_rows(probe)
        && (probe.contains(".user") || probe.contains("\"none") || probe.contains("\"mismatch"))
}

/// Does this probe read the machine gate's LIVE tally together with
/// what says the tally covered the window — when it began recording,
/// its mode, its overflow ([`LIVE_TALLY_COVERAGE`])? (backlog a3b383c5)
///
/// THE DEFECT. The tally (`Misses` in boss-core's `machine_gate.rs`)
/// lives in memory: a restart empties it and resets `recording_since`,
/// a gate in `off` records nothing, and a key past the tally's bound is
/// counted only in `overflow`. Every train restarts the jobs service,
/// so a probe rechecked hourly usually reads a tally that began AFTER
/// its cut — and "no tokenless row since the cut" is then true of a
/// caller that sent nothing but tokenless requests before the restart,
/// whose one log fact predates the cut too. Reading the rows without
/// the coverage is reading the log alone with extra steps.
///
/// A text check, like every rule in this file. It used to see only that
/// `recording_since` was READ, and a probe that type-checks it or checks
/// it non-empty — car 217c2d66's `(… // "") == ""` — reads it without
/// ever asking whether the tally began before the cut (backlog 002f5f31
/// item 4). So the start must also be ORDERED against something:
/// [`compares_the_recording_start`]. Which side is the cut it still
/// cannot see; [`GATE_LOG_ALONE_EVIDENCE`] carries the comparison that
/// answers not-yet, never a pass.
///
/// Private on purpose: it is a PART of the gate-log-alone detector, not
/// a detector of its own, so it reaches every door through that one
/// function and `every_probe_detector_reaches_a_door` has nothing to
/// chain.
fn reads_the_live_tally_with_its_coverage(probe: &str) -> bool {
    reads_the_live_rows(probe)
        && LIVE_TALLY_COVERAGE
            .iter()
            .all(|field| probe.contains(field))
        && compares_the_recording_start(probe)
}

/// Is some `recording_since` the probe reads ORDERED against another
/// value — itself an operand of `<`, `>`, `<=` or `>=` in jq
/// (`($j.snapshot.recording_since | epoch) > $cut`, or `$cut < (…)`), or
/// read into a shell variable that is itself an operand of an ordering
/// later (car 59e0d3dd's `rec`, handed to jq and ordered as `$r`)? A type
/// check, a non-empty check or a bare print orders nothing (backlog
/// 002f5f31 item 4).
///
/// THE OPERAND, NOT THE CLAUSE (backlog c2e6f82e, review e63c8384 of car
/// 0857dd38). This used to look for an ordering anywhere in a "clause"
/// cut only at line ends, quotes, commas and six jq words — never at a
/// pipe, a paren or a `\(…)` interpolation — and said the only error it
/// could make was the closed one. That was false: car 217c2d66's own jq
/// with a `.mode` check added, which checks the start only non-empty and
/// filters its rows by `.last_seen > $cut`, read as ordered and cleared
/// its caller. Now the ordering must touch the start itself: the
/// `recording_since` path (indexed, `?`-suffixed or sliced), grown over
/// the conversions a probe spells a time with ([`START_CONVERSIONS`],
/// each after a `|`, or a `// <value>` default) and over a paren that
/// holds nothing else, must stand directly beside the operator. An
/// ordering of anything else is not this one.
///
/// THE VARIABLE, NOT THE LINE (backlog 845463ea, from run 4055c38a). The
/// shell-variable half kept the coarseness the jq half lost: any later
/// line that named the variable and held ` -gt ` or `--arg ` anywhere
/// counted, so `jq --arg r "$rec" '… .last_seen > $cut'` ordered the
/// start without `$r` ever being compared — the same open direction. Now
/// the variable must hold the start itself (its jq ends at the operand),
/// and then the variable — bare, quoted, or inside the `$(date …)` that
/// makes it an epoch — must stand beside `-gt`/`-ge`/`-lt`/`-le`, or
/// beside `<`/`>` inside `(( ))` or `[[ ]]`; or be handed to jq as
/// `--arg`/`--argjson <name>` whose `$name` is an ordered operand of that
/// command's program; or be copied into another variable that is (three
/// hops at most).
///
/// NOT A REDIRECT, A BOTTOM OR A COMMENT (review 0cc4c0fa of car
/// 1e80ac97). An ordering operator outside every quote is the shell's —
/// `jq -r .x.recording_since >&2` redirects — so a jq ordering must be
/// quoted text and a shell one bare. An ordering against the bottom of
/// its type (`""`, `0`, `null`, `false`) is a non-empty check spelled
/// with `>`. A comment orders nothing. Quoted prose that reads like jq
/// still counts: telling it apart would take knowing which program a
/// quoted string is handed to.
///
/// What it still cannot follow — a conversion not on that list, a jq
/// `as $x` binding ordered later, arithmetic around the operand
/// (`(( now - se > 3600 ))`), a variable set by `local` or `read` —
/// reads as NOT ordered, which names a probe that did order the start:
/// the closed direction, said at a door that can be answered.
fn compares_the_recording_start(probe: &str) -> bool {
    let field = "recording_since";
    let lexed = lexed_bytes(probe);
    let bare: Vec<bool> = lexed.iter().map(|b| *b == Lexed::Bare).collect();
    let comment: Vec<bool> = lexed.iter().map(|b| *b == Lexed::Comment).collect();
    let text = Shell {
        probe,
        bare: &bare,
        comment: &comment,
    };
    probe.match_indices(field).any(|(at, _)| {
        if comment[at] {
            return false;
        }
        let (start, end) = line_around(probe, at);
        let line = &probe[start..end];
        jq_orders(line, &bare[start..end], at - start, field.len())
            || held_by(line, at - start, field.len())
                .is_some_and(|name| shell_orders(&text, end, name, 0))
    })
}

/// A probe with what each of its bytes is, as [`lexed_bytes`] reads it.
struct Shell<'a> {
    probe: &'a str,
    bare: &'a [bool],
    comment: &'a [bool],
}

/// What a byte of shell text is to the shell.
#[derive(Clone, Copy, PartialEq)]
enum Lexed {
    Quoted,
    Bare,
    Comment,
}

/// [`unquoted_bytes`], and a `#` that begins a word outside every quote
/// starts a comment to the end of its line, whose quotes quote nothing:
/// a probe's `# the tally's start` must not flip every quote after it.
fn lexed_bytes(text: &str) -> Vec<Lexed> {
    let mut out = vec![Lexed::Quoted; text.len()];
    for (i, _, lexed) in lexed_chars(text) {
        out[i] = lexed;
    }
    out
}

fn lexed_chars(text: &str) -> impl Iterator<Item = (usize, char, Lexed)> {
    let (mut single, mut double, mut escaped, mut comment) = (false, false, false, false);
    let mut prev = '\n';
    text.char_indices().map(move |(i, c)| {
        let lexed = if comment {
            comment = c != '\n';
            if comment { Lexed::Comment } else { Lexed::Bare }
        } else if escaped {
            escaped = false;
            Lexed::Quoted
        } else if single {
            single = c != '\'';
            Lexed::Quoted
        } else if c == '\\' {
            escaped = true;
            Lexed::Quoted
        } else if c == '\'' && !double {
            single = true;
            Lexed::Quoted
        } else if c == '"' {
            double = !double;
            Lexed::Quoted
        } else if c == '#' && !double && prev.is_whitespace() {
            comment = true;
            Lexed::Comment
        } else if double {
            Lexed::Quoted
        } else {
            Lexed::Bare
        };
        prev = c;
        (i, c, lexed)
    })
}

/// The jq filters a probe turns `recording_since` into a comparable time
/// with — `epoch` is the one [`GATE_LOG_ALONE_EVIDENCE`] defines. A
/// filter not on this list (`length`, `type`, `test(…)`) ends the
/// operand, so ordering what it returns is not ordering the start
/// (backlog c2e6f82e). `rtrimstr` since review 0cc4c0fa N3.
const START_CONVERSIONS: [&str; 12] = [
    "epoch",
    "sub",
    "gsub",
    "fromdate",
    "fromdateiso8601",
    "strptime",
    "mktime",
    "todate",
    "tonumber",
    "tostring",
    "ltrimstr",
    "rtrimstr",
];

/// The four orderings, longest first so `>=` is never read as `>`.
const ORDERINGS: [&str; 4] = [">=", "<=", ">", "<"];

/// The shell's orderings in a test (`[`, `[[`, `test`).
const SHELL_TESTS: [&str; 4] = ["-gt", "-ge", "-lt", "-le"];

/// Values an ordering against is a non-empty check: the bottom of each
/// type a probe compares (review 0cc4c0fa N2).
const BOTTOMS: [&str; 7] = ["\"\"", "''", "\"0\"", "'0'", "null", "false", "0"];

/// The byte range of the line holding byte `at`, without its newline.
fn line_around(text: &str, at: usize) -> (usize, usize) {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    (start, end)
}

/// The variable a `name=$(…)` line assigns, when the field at `at..at +
/// len` is the WHOLE of what its jq hands back — the operand runs to the
/// program's closing quote, so a `| length` or a `, .mode` after it
/// leaves the variable holding something else.
fn held_by(line: &str, at: usize, len: usize) -> Option<&str> {
    let (name, _) = line.trim_start().split_once("=$(")?;
    let (_, end) = jq_operand(line, at, len);
    (is_a_name(name) && line[end..].trim_start().starts_with(['\'', '"'])).then_some(name)
}

/// A shell (and jq) variable name.
fn is_a_name(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Is the shell variable `name`, assigned on the line ending at byte
/// `from`, the operand of an ordering on some later line — directly,
/// through jq's `--arg`, or through a variable it is copied into?
fn shell_orders(text: &Shell, from: usize, name: &str, hops: usize) -> bool {
    let Shell { probe, bare, .. } = *text;
    if hops > 3 || from >= probe.len() {
        return false;
    }
    let mut line_start = from + 1;
    for line in probe[line_start..].split('\n') {
        let lb = &bare[line_start..line_start + line.len()];
        for (s, e, sigil) in occurrences(line, name) {
            if text.comment[line_start + s] {
                continue;
            }
            let (s, e) = shell_operand(line, s, e);
            let arithmetic = enclosed(line, lb, s, "((", "))");
            if !sigil && !arithmetic {
                continue;
            }
            let double_test = enclosed(line, lb, s, "[[", "]]");
            // In [[ $rs<NBSP>> $cut ]], NBSP is a literal suffix of
            // the left operand, not a separator. Bash still compares
            // that word; arithmetic identifiers cannot carry it.
            let e = if double_test {
                let end = e + line[e..]
                    .chars()
                    .take_while(|c| !c.is_ascii() && c.is_whitespace())
                    .map(char::len_utf8)
                    .sum::<usize>();
                if ORDERINGS.iter().any(|op| line[end..].starts_with(op))
                    && lb.get(end) == Some(&true)
                {
                    end
                } else {
                    e
                }
            } else {
                e
            };
            let symbols = arithmetic || double_test;
            if shell_ordering(line, lb, s, e, symbols)
                || jq_arg_name(line, lb, s)
                    .is_some_and(|jq| jq_orders_name(probe, bare, line_start + e, jq))
                || copied_into(line, s, e)
                    .is_some_and(|next| shell_orders(text, line_start + line.len(), next, hops + 1))
            {
                return true;
            }
        }
        line_start += line.len() + 1;
    }
    false
}

/// Where `line` names the variable: `$name` and `${name…}` (sigil), or
/// a bare `name` word, which only an arithmetic `(( ))` reads as it.
fn occurrences(line: &str, name: &str) -> Vec<(usize, usize, bool)> {
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = line.as_bytes();
    line.match_indices(name)
        .filter_map(|(i, _)| {
            let end = i + name.len();
            if bytes.get(end).copied().is_some_and(ident) {
                None
            } else if line[..i].ends_with("${") {
                let close = line[end..].find('}')? + end + 1;
                Some((i - 2, close, true))
            } else if line[..i].ends_with('$') {
                Some((i - 1, end, true))
            } else if i == 0 || !(ident(bytes[i - 1]) || b"{#.$".contains(&bytes[i - 1])) {
                Some((i, end, false))
            } else {
                None
            }
        })
        .collect()
}

/// The shell word the variable at `s..e` is the whole of: grown over a
/// pair of double quotes around it and over a `$(date …)` it is the
/// input of, as many times as they nest. Any other substitution ends it.
fn shell_operand(line: &str, s: usize, e: usize) -> (usize, usize) {
    let bytes = line.as_bytes();
    let (mut s, mut e) = (s, e);
    loop {
        if s > 0 && bytes[s - 1] == b'"' && bytes.get(e) == Some(&b'"') {
            (s, e) = (s - 1, e + 1);
            continue;
        }
        let around = line[..s].rmatch_indices("$(").find_map(|(p, _)| {
            let body = substitution_body(&line[p + 2..])?;
            let close = p + 2 + body.len();
            (close >= e).then_some((p, close, body))
        });
        match around {
            Some((p, close, body)) if body.trim_start().starts_with("date ") => {
                (s, e) = (p, close + 1);
            }
            _ => return (s, e),
        }
    }
}

/// Is byte `at` between an unquoted `open` before it and a `close`
/// after it on the line, with no `close` between?
fn enclosed(line: &str, bare: &[bool], at: usize, open: &str, close: &str) -> bool {
    line[..at]
        .rfind(open)
        .is_some_and(|o| bare[o] && !line[o..at].contains(close))
        && line[at..].contains(close)
}

/// Does an unquoted shell ordering stand directly beside `s..e`, with a
/// real value on its other side? `<`/`>` only where `symbols` says they
/// compare (`(( ))`, `[[ ]]`) rather than redirect.
fn shell_ordering(line: &str, bare: &[bool], s: usize, e: usize, symbols: bool) -> bool {
    let words = SHELL_TESTS.iter().map(|op| (*op, true));
    let marks = ORDERINGS.iter().filter(|_| symbols).map(|op| (*op, false));
    let after = line[e..].trim_start_matches([' ', '\t']);
    let after_at = line.len() - after.len();
    let before = line[..s].trim_end_matches([' ', '\t']);
    words.chain(marks).any(|(op, word)| {
        let ends = |rest: &str| match word {
            true => rest.is_empty() || rest.starts_with([' ', '\t']),
            false => !rest.starts_with(['=', '<', '>', '&']),
        };
        let begins = |head: &str| match word {
            true => head.is_empty() || head.ends_with([' ', '\t']),
            false => !head.ends_with(['=', '!', '<', '>']),
        };
        after
            .strip_prefix(op)
            .is_some_and(|rest| ends(rest) && bare[after_at] && a_real_operand_after(rest))
            || before
                .strip_suffix(op)
                .is_some_and(|head| begins(head) && bare[head.len()] && a_real_operand_before(head))
    })
}

/// The name `--arg <name>` / `--argjson <name>` binds the shell word
/// starting at `at` to, when it is one.
fn jq_arg_name<'a>(line: &'a str, bare: &[bool], at: usize) -> Option<&'a str> {
    let head = line[..at].trim_end_matches([' ', '\t']);
    // A multibyte space inside a word is not a shell argument boundary.
    // Every separator advanced over here must occupy exactly one byte.
    let name_at = head.rfind([' ', '\t'])? + 1;
    let flag = head[..name_at].trim_end_matches([' ', '\t']);
    let flag_at = flag.rfind([' ', '\t']).map_or(0, |i| i + 1);
    let name = &head[name_at..];
    (is_a_name(name) && matches!(&flag[flag_at..], "--arg" | "--argjson") && bare[flag_at])
        .then_some(name)
}

/// Is jq's `$name` an ordered operand anywhere in the rest of the
/// command from byte `from` — up to the first newline outside every
/// quote, so a program spread over lines is read whole?
fn jq_orders_name(probe: &str, bare: &[bool], from: usize, name: &str) -> bool {
    let bytes = probe.as_bytes();
    let end = (from..probe.len())
        .find(|&i| bytes[i] == b'\n' && bare[i])
        .unwrap_or(probe.len());
    let var = format!("${name}");
    probe[from..end].match_indices(&var).any(|(i, _)| {
        let at = from + i;
        if bytes
            .get(at + var.len())
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return false;
        }
        let (start, stop) = line_around(probe, at);
        jq_orders(
            &probe[start..stop],
            &bare[start..stop],
            at - start,
            var.len(),
        )
    })
}

/// The variable a `next=<the shell word at s..e>` line copies it into.
fn copied_into(line: &str, s: usize, e: usize) -> Option<&str> {
    let name = line[..s]
        .trim_start_matches([' ', '\t'])
        .strip_suffix('=')?;
    let rest = line[e..].trim_start_matches([' ', '\t']);
    (is_a_name(name) && (rest.is_empty() || rest.starts_with([';', '|', '&', '#']))).then_some(name)
}

/// Is what follows an ordering a value — not nothing, not a closing
/// bracket, not a bottom ([`BOTTOMS`])?
fn a_real_operand_after(rest: &str) -> bool {
    let other = rest.trim_start_matches([' ', '\t']);
    let boundary = |r: &str| {
        r.is_empty() || r.starts_with(|c: char| matches!(c, ' ' | '\t') || ")]},;|'\"".contains(c))
    };
    !other.is_empty()
        // A Unicode space here belongs to the word, not a valid separator.
        && !other.starts_with(char::is_whitespace)
        && !other.starts_with([']', ')', ';'])
        && !BOTTOMS
            .iter()
            .any(|b| other.strip_prefix(b).is_some_and(boundary))
}

/// [`a_real_operand_after`], for what precedes an ordering.
fn a_real_operand_before(head: &str) -> bool {
    let other = head.trim_end_matches([' ', '\t']);
    let boundary = |h: &str| {
        h.is_empty() || h.ends_with(|c: char| matches!(c, ' ' | '\t') || "([{,;|'\"".contains(c))
    };
    !other.is_empty()
        && !other.ends_with(char::is_whitespace)
        && !other.ends_with(['[', '('])
        && !BOTTOMS
            .iter()
            .any(|b| other.strip_suffix(b).is_some_and(boundary))
}

/// Is the jq operand at `at..at + len` of `line` ordered — a quoted
/// `<`, `>`, `<=` or `>=` directly beside it, with a real value on the
/// other side? See [`compares_the_recording_start`] for what the
/// operand grows over; `bare` is the line's [`unquoted_bytes`].
fn jq_orders(line: &str, bare: &[bool], at: usize, len: usize) -> bool {
    let (start, end) = jq_operand(line, at, len);
    let after = line[end..].trim_start();
    let after_at = line.len() - after.len();
    let before = line[..start].trim_end();
    ORDERINGS.iter().any(|op| {
        after.strip_prefix(op).is_some_and(|rest| {
            !rest.starts_with(['=', '>', '<', '&']) && !bare[after_at] && a_real_operand_after(rest)
        }) || before.strip_suffix(op).is_some_and(|head| {
            !head.ends_with(['=', '!', '<', '>'])
                && !bare[head.len()]
                && a_real_operand_before(head)
        })
    })
}

/// The jq operand around the field at `at..at + len` of `line`. Byte
/// offsets throughout: every byte it stops on is ASCII, so every slice
/// falls on a char boundary.
fn jq_operand(line: &str, at: usize, len: usize) -> (usize, usize) {
    let bytes = line.as_bytes();
    let path = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'$';
    let skip = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    // A path, with `?`, `[i]` and `[a:b]` along it (review 0cc4c0fa N3).
    let forward = |mut i: usize| loop {
        while bytes.get(i).copied().is_some_and(path) {
            i += 1;
        }
        match bytes.get(i) {
            Some(b'?') => i += 1,
            Some(b'[') => match line[i..].find(']') {
                Some(j) => i += j + 1,
                None => break i,
            },
            _ => break i,
        }
    };
    let backward = |mut i: usize| loop {
        while i > 0 && path(bytes[i - 1]) {
            i -= 1;
        }
        match i.checked_sub(1).map(|j| bytes[j]) {
            Some(b'?') => i -= 1,
            Some(b']') => match line[..i - 1].rfind('[') {
                Some(j) => i = j,
                None => break i,
            },
            _ => break i,
        }
    };
    let (mut start, mut end) = (backward(at), forward(at + len));
    loop {
        // `| <conversion>` and `// <default>`, as many as follow.
        loop {
            let next = skip(end);
            let grown = if line[next..].starts_with("//") {
                default_end(bytes, skip(next + 2))
            } else if line[next..].starts_with('|') && !line[next..].starts_with("|=") {
                conversion_end(bytes, skip(next + 1))
            } else {
                None
            };
            match grown {
                Some(to) => end = to,
                None => break,
            }
        }
        // A paren that holds the operand and nothing else — not a call's
        // (`select(…)`) and not a string interpolation's (`\(…)`).
        let open = line[..start].trim_end().len();
        let close = skip(end);
        let grouped = open > 0
            && bytes[open - 1] == b'('
            && bytes.get(close) == Some(&b')')
            && !(open > 1 && (path(bytes[open - 2]) || bytes[open - 2] == b'\\'));
        if !grouped {
            return (start, end);
        }
        (start, end) = (open - 1, close + 1);
    }
}

/// The end of a `// <default>` — a string literal, or a run of path
/// characters (`empty`, `0`, `$fallback`).
fn default_end(bytes: &[u8], from: usize) -> Option<usize> {
    if bytes.get(from) == Some(&b'"') {
        return string_end(bytes, from);
    }
    let end = (from..bytes.len())
        .find(|&i| !(bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'$')))
        .unwrap_or(bytes.len());
    (end > from).then_some(end)
}

/// The end of a `<conversion>` or `<conversion>(<args>)` named in
/// [`START_CONVERSIONS`]; `None` for any other filter.
fn conversion_end(bytes: &[u8], from: usize) -> Option<usize> {
    let name_end = (from..bytes.len())
        .find(|&i| !(bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_'))
        .unwrap_or(bytes.len());
    let name = std::str::from_utf8(&bytes[from..name_end]).ok()?;
    if !START_CONVERSIONS.contains(&name) {
        return None;
    }
    if bytes.get(name_end) != Some(&b'(') {
        return Some(name_end);
    }
    let mut depth = 0usize;
    let mut i = name_end;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = string_end(bytes, i)?;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The end of the jq string literal opening at `from`, past its closing
/// quote; a backslash escapes the byte after it.
fn string_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// THE HAND PROOF, AS EVERY DOOR THAT NAMES IT SPELLS IT (review
/// 446039a0 F1). A refusal on a landed car sends its reader to `boss
/// prove` with a replacement probe, and three doors said so in three
/// copies — the unattended executor, the dispatcher's pre-filing
/// refusal, and the EVENT-BOUND note — of which two left out
/// `--verified`, which the hand door requires whenever `--probe` is
/// given. The command they printed was itself refused. One spelling,
/// held to the CLI's own parse by `boss-cli`'s test (§9a).
pub fn hand_proof_command(car_id: &str) -> String {
    format!(
        "boss prove {car_id} --probe '<that probe>' --expect '<the line it prints>' \
         --verified '<what it shows, in prose>'"
    )
}

/// The hand door's run of the car's OWN recorded probe — the way round
/// for a shape the unattended door refuses and the hand door only warns
/// of, when a person can say the warning does not apply (review
/// 446039a0 F3: a PRESENCE claim over the gate log).
pub fn from_car_command(car_id: &str) -> String {
    format!("boss prove {car_id} --from-car")
}

/// The rule id for [`pins_file_bytes`], said by the door that refuses it.
pub const PINNED_BYTES_RULE: &str = "pins-file-bytes";

/// The measured evidence for [`pins_file_bytes`], in one copy.
pub const PINNED_BYTES_EVIDENCE: &str = "\
Measured 2026-10-10 (backlog 2770eba8, review 2640f08a of car 1ef711ce): that car's probe \
pinned the exact blob id of 55 paths, Cargo.lock among them, as they stood at the commit it \
was written on. At the car's own rerailed head 9 of the 55 already differed and it answered \
not-yet; after a squash onto a main that any other car has touched since, it answers FAILING \
on correct code — the class car bfb219b4 was recorded under. A blob id proves which bytes \
were checked out, not that the change does what it says, and every train that edits one of \
those files moves it. Of the 1613 recorded car probes read that day, 28 carried the shape, \
one of them on a car still open.\n\
Assert the behaviour instead: the definition that must exist (`grep -c '^pub fn <name>('`), \
the line that must be gone, the verb's output on a fixture, or the record the change \
writes.";

/// WHEN A PROBE PINS A FILE'S BYTES — a blob id or a digest compared to
/// a literal (backlog 2770eba8).
///
/// Returns the reading tool, so the refusal can name it. Two conditions,
/// both required:
///
/// - the probe reads a content id: `git rev-parse <ref>:<path>` (a
///   blob or tree id — a colon the shell owns, as in `${1:-HEAD}`, is
///   not one), `git hash-object`, `git ls-tree`, `git cat-file` in a
///   batch mode that prints object names, or `sha256sum` / `sha1sum` /
///   `md5sum`;
/// - and it carries a LITERAL 40- or 64-hex id to compare that against.
///
/// The literal is what makes it a pin. A probe that hashes its own
/// fixture and checks the verb printed the same digest (car c6e882c7)
/// computes both sides, holds no literal, and is a behavioural test.
pub fn pins_file_bytes(probe: &str) -> Option<&'static str> {
    if !carries_a_hex_id(probe) {
        return None;
    }
    if pipelines(probe).into_iter().any(rev_parses_a_path) {
        return Some("git rev-parse <ref>:<path>");
    }
    ["git hash-object", "sha256sum", "sha1sum", "md5sum"]
        .into_iter()
        .find(|tool| probe.contains(tool))
        .or_else(|| git_content_id_reader(probe))
}

/// The train 898 probes read the blob ID from `ls-tree` (a970a710).
/// Find the first Git subcommand that reads an ID in command position.
fn git_content_id_reader(probe: &str) -> Option<&'static str> {
    let mut rest = probe;
    for part in probe.split_inclusive(COMMAND_DELIMITERS) {
        let command = rest;
        rest = &rest[part.len()..];
        if let Some(("git", args)) = invoked_commands(part).next() {
            match args.first().copied() {
                Some("ls-tree") => return Some("git ls-tree"),
                Some("cat-file") if git_cat_file_reads_object_id(command) => {
                    return Some("git cat-file");
                }
                _ => {}
            }
        }
    }
    None
}

/// `cat-file` can report existence, type, size, or contents without
/// reading an object ID for comparison. The batch modes print IDs by
/// default. A custom format must ask for `%(objectname)` explicitly.
fn git_cat_file_reads_object_id(command: &str) -> bool {
    // The command-position scan splits even on quoted parentheses.
    // Read the arguments to the next shell boundary to retain format atoms.
    let end = lexed_chars(command)
        .find(|&(_, ch, lexed)| {
            lexed == Lexed::Comment || (lexed == Lexed::Bare && COMMAND_DELIMITERS.contains(&ch))
        })
        .map_or(command.len(), |(at, _, _)| at);
    shell_words(&command[..end])
        .iter()
        .map(String::as_str)
        .skip_while(|&word| word != "cat-file")
        .skip(1)
        .take_while(|&arg| arg.starts_with('-') && arg != "--")
        .filter_map(|arg| {
            let (option, format) = arg
                .split_once('=')
                .map_or((arg, None), |(option, format)| (option, Some(format)));
            matches!(option, "--batch" | "--batch-check" | "--batch-command").then_some(format)
        })
        .last()
        .is_some_and(|format| format.is_none_or(|format| format.contains("%(objectname)")))
}

/// A maximal run of lowercase hex exactly 40 (sha-1) or 64 (sha-256)
/// long, not part of a longer word.
fn carries_a_hex_id(probe: &str) -> bool {
    probe.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
        (w.len() == 40 || w.len() == 64)
            && w.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

/// `rev-parse` handed a `<ref>:<path>` argument in this segment, read up
/// to the command substitution or pipe that ends it.
fn rev_parses_a_path(segment: &str) -> bool {
    segment.match_indices("rev-parse").any(|(i, _)| {
        let rest = &segment[i + "rev-parse".len()..];
        let args = &rest[..rest.find([')', '|']).unwrap_or(rest.len())];
        args.split_whitespace()
            .filter(|w| !w.starts_with('-'))
            .any(|w| {
                w.match_indices(':')
                    .any(|(j, _)| !matches!(w[j + 1..].chars().next(), Some('-' | '=' | '+' | '?')))
            })
    })
}

/// WHEN A PROBE GREPS A NAME WHERE A DEFINITION IS MEANT — the eighth
/// shape, and the one that fails OPEN in one direction only.
///
/// THE DEFECT (backlog e7cf78c6, measured 2026-09-20). A probe proved a
/// function had landed with `grep -c <name>` over the source file, and
/// matched the DOC COMMENT that names it rather than the definition —
/// a nonzero count, a green proof, and nothing defined. grep is
/// line-based and a name appears on every line that mentions it: the
/// import, the call site, the comment above it, the test, the packet id
/// in a changelog. The count cannot tell them apart; `pub fn <name>`
/// can.
///
/// Returns the bare pattern, so the warning can say which grep to
/// quote. Conditions, each one keeping a correct probe quiet:
///
/// - the pipeline reads a FILE (`git show`), because a definition is a
///   thing a file has — a `grep -c` over an API body is a different
///   claim and is left alone;
/// - the grep JUDGES (`-c`, `-q`, `--count`, `--quiet`), because a grep
///   whose output a human reads is not asserting anything;
/// - and the pattern is a bare identifier with a lowercase letter in it
///   and either an underscore or a capital — `in_flight_claims`,
///   `navCatalog`. A phrase is already specific (`'integer
///   expression'`), a SCREAMING_SNAKE name is nearly always a mention
///   check (`BOSS_JOBS_URL`), and a pattern with punctuation in it
///   (`ls-remote`, `^fn `) is not the shape at all.
///
/// WARNING, NOT REFUSAL, though this one lies in the false-GREEN
/// direction only: a mention can make an absent definition read as
/// present, never the reverse. The reason is that the text does not say
/// which was meant. Counting a MENTION is a legitimate probe — that a
/// call site exists, that a literal still appears in a config, that a
/// name was NOT removed — and no scan can tell it from the defect, so a
/// refusal here would fire on correct probes and would have to carry an
/// override that becomes routine, which CLAUDE.md §Diagnosis says is
/// read by nobody. The cheap true thing is to say it where the author
/// is standing.
pub fn greps_a_name_where_a_definition_is_meant(probe: &str) -> Option<&str> {
    pipelines(probe).into_iter().find_map(|segment| {
        segment
            .contains("git show")
            .then(|| judging_grep_patterns(segment))?
            .into_iter()
            .find_map(bare_identifier)
    })
}

/// The pipelines in a probe: the text split where one command's output
/// STOPS feeding the next — newline, `;`, `&&`, `||` — and deliberately
/// not at `|`, which is the thing that joins `git show` to the `grep`
/// reading it.
fn pipelines(probe: &str) -> Vec<&str> {
    probe
        .split(['\n', ';'])
        .flat_map(|s| s.split("&&"))
        .flat_map(|s| s.split("||"))
        .map(str::trim)
        .collect()
}

/// The pattern of each grep in this segment that judges rather than
/// prints: one per invocation, the first word that is not a flag.
/// `grep -e <pattern>` lands on the same word, since the value of `-e`
/// is exactly the pattern.
fn judging_grep_patterns(segment: &str) -> Vec<&str> {
    let mut patterns = Vec::new();
    let mut words = segment.split_whitespace();
    while let Some(w) = words.next() {
        if w.rsplit('/').next() != Some("grep") {
            continue;
        }
        let mut judges = false;
        for word in words.by_ref() {
            match word.strip_prefix('-') {
                Some(flags) if !word.is_empty() && word != "-" => {
                    judges = judges
                        || match flags.strip_prefix('-') {
                            Some(long) => long == "count" || long == "quiet",
                            None => flags.contains('c') || flags.contains('q'),
                        };
                }
                _ => {
                    if judges {
                        patterns.push(word);
                    }
                    break;
                }
            }
        }
    }
    patterns
}

/// Is this grep pattern a bare NAME — the thing that matches its own
/// mentions? Quotes come off first, and a pattern whose opening quote
/// does not close in the same word is a phrase, not a name.
fn bare_identifier(pattern: &str) -> Option<&str> {
    // The substitution that wraps the pipeline leaves its bracket on
    // the last word: `c=$(git show … | grep -c in_flight_claims)`. None
    // of the three can be part of a name, so taking them off costs
    // nothing and reading the word without them is the whole point.
    let pattern = pattern.trim_matches(['(', ')', '`']);
    let name = match pattern.chars().next()? {
        q @ ('\'' | '"') => pattern
            .strip_prefix(q)
            .and_then(|rest| rest.strip_suffix(q))?,
        _ => pattern,
    };
    let bare = name.len() >= 3 && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    let has_lower = name.chars().any(|c| c.is_lowercase());
    let code_shaped = name.contains('_') || name.chars().any(|c| c.is_uppercase());
    (bare && has_lower && code_shaped).then_some(name)
}

/// The measured evidence for [`a_grep_only_prose_answers`], in one
/// copy, quoted by every door that says it (CLAUDE.md §9a).
pub const PROSE_ONLY_EVIDENCE: &str = "\
Measured 2026-09-20 (8ac42ee5): two cars written the same day each proved a removal by \
counting a forbidden token in the file it was removed from and requiring 0. Both removals \
landed, correct — and both cars read NOT YET every hour afterwards, because each car ALSO \
added the comment recording the removal, and the comment is the one line left that names \
the token. region-contents.ts kept zoomBoxOf and lerpBox in a two-line note saying the \
camera was deleted; claims.ts kept api/tenant in a note saying the claim deliberately does \
not point there. The comment did not exist when either probe was first written.\n\
Count what only CODE can say: drop comment lines before the count \
(grep -v -e '^ *//' -e '^ *#' | grep -c ...), or assert on the import, export or \
definition keyword rather than on the bare word.";

/// A grep in a probe whose every match, in the file it reads, is a
/// COMMENT — the answer [`a_grep_only_prose_answers`] gives, with what
/// a warning needs to be checkable from the warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProseOnly {
    /// The path the probe reads, with the probe's own plain variable
    /// assignments (`d=apps/web/src`) substituted.
    pub path: String,
    /// The grep pattern as grep receives it.
    pub pattern: String,
    /// Every matching line, 1-based, trimmed — all of them comments.
    pub lines: Vec<(usize, String)>,
}

/// WHEN A PROBE'S GREP IS ANSWERED ONLY BY PROSE — the ninth shape,
/// and the first a probe's TEXT cannot show: it needs the tree the
/// probe will read, which is why `read` is handed in (path → the file's
/// text at the revision the door is judging, `None` when unreadable).
///
/// THE DEFECT (backlog 8ac42ee5, measured 2026-09-20). Two cars proved
/// a removal with `git show HEAD:<file> | grep -c <token>` and required
/// 0. Each removal landed and was correct, and each car read NOT YET
/// every hour afterwards: the car that deletes a thing tends to add the
/// comment that says it was deleted, and that comment is the last line
/// in the file naming the token. The same match defeats a PRESENCE
/// assertion the other way — a mention in a comment reads as the thing
/// existing — which is the e7cf78c6 shape seen from the tree rather
/// than the text. So the question asked here is direction-free: does
/// this grep's answer come ONLY from comments? If it does, whatever the
/// probe concludes is a conclusion about a sentence.
///
/// Conditions, each one keeping a correct probe quiet:
///
/// - the pipeline reads a FILE with `git show <rev>:<path>`, and the
///   path resolves — a `$var` the probe assigned plainly is substituted,
///   anything else (`$(…)`, an env var) leaves the grep unjudged;
/// - the grep is not `-v`, and its pattern is a literal (or a `\|` /
///   `-E |` alternation of literals): a regex could match a code line a
///   literal search misses, which would turn a mixed file into a false
///   "only prose";
/// - the file has at least one match and EVERY match is on a comment
///   line (`//`, `/*`, `*`, `<!--`, `#` but not `#[`/`#!`; in a `.md`
///   file `<!--` alone) or after a trailing ` //` / ` # ` on its line —
///   except a `///` inside the
///   body of a clap-derived item, which is the `--help` text the binary
///   renders, so a grep of it checks behaviour (`clap_help_lines`,
///   backlog ab918f00).
///
/// Returns the first such grep. WARNING, NOT REFUSAL, for the reason
/// its siblings give: a probe that counts a mention on purpose is
/// legal, and the classification of a comment is a line-prefix scan
/// that a block comment's unmarked middle lines slip past (those read
/// as code, which only ever keeps the door quiet).
pub fn a_grep_only_prose_answers(
    probe: &str,
    read: impl Fn(&str) -> Option<String>,
) -> Option<ProseOnly> {
    let vars = plain_assignments(probe);
    pipelines(probe).into_iter().find_map(|segment| {
        let words = shell_words(segment);
        let path = shown_path(&words, &vars)?;
        let (pattern, alternatives, fold) = literal_grep(&words)?;
        let markdown = path.to_ascii_lowercase().ends_with(".md");
        let lines = prose_only_matches(&read(&path)?, &alternatives, fold, markdown)?;
        Some(ProseOnly {
            path,
            pattern,
            lines,
        })
    })
}

/// `name=value` assignments a probe makes on a line of their own, with
/// a value the shell does not compute (no `$`, backtick, space or
/// operator): the `d=apps/web/src` a long probe keeps its paths short
/// with.
fn plain_assignments(probe: &str) -> Vec<(String, String)> {
    probe
        .lines()
        .filter_map(|l| {
            let (name, value) = l.trim().split_once('=')?;
            let is_name = !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            let value = value.trim_matches(['\'', '"']);
            let plain =
                !value.is_empty() && !value.contains(['$', '`', ' ', ';', '(', ')', '|', '&']);
            (is_name && plain).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

/// A segment's words as the shell hands them to a command: quotes
/// removed, and a backslash inside double quotes kept unless it escapes
/// one of the four characters bash lets it escape there — so the `\|`
/// of a basic-regex alternation reaches grep as `\|`. An unquoted `|`
/// or `)` ends a word, since it ends the command the word belongs to.
fn shell_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                started = true;
                cur.extend(chars.by_ref().take_while(|&q| q != '\''));
            }
            '"' => {
                started = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&n @ ('"' | '\\' | '$' | '`')) => {
                                cur.push(n);
                                chars.next();
                            }
                            _ => cur.push('\\'),
                        },
                        _ => cur.push(q),
                    }
                }
            }
            '\\' => {
                started = true;
                cur.extend(chars.next());
            }
            c if c.is_whitespace() || c == '|' || c == ')' => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            _ => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        words.push(cur);
    }
    words
}

/// The `<path>` of a `git show <rev>:<path>` in these words, with the
/// probe's plain assignments substituted; `None` when there is no such
/// read, or a `$` survives substitution (a path this door cannot know).
fn shown_path(words: &[String], vars: &[(String, String)]) -> Option<String> {
    let show = words.iter().position(|w| w == "show")?;
    let spec = words[show + 1..].iter().find(|w| !w.starts_with('-'))?;
    let (_, path) = spec.split_once(':')?;
    let path = vars.iter().fold(path.to_string(), |p, (name, value)| {
        p.replace(&format!("${{{name}}}"), value)
            .replace(&format!("${name}"), value)
    });
    (!path.is_empty() && !path.contains('$')).then_some(path)
}

/// The grep in these words, when it searches for LITERALS: its pattern
/// as written, the literal alternatives that pattern means, and whether
/// `-i` folds case. `None` for no grep, an inverted one, or a pattern
/// with a regex character a literal search would misread.
fn literal_grep(words: &[String]) -> Option<(String, Vec<String>, bool)> {
    let at = words
        .iter()
        .position(|w| w.rsplit('/').next() == Some("grep"))?;
    let (mut extended, mut fixed, mut fold) = (false, false, false);
    let mut rest = words[at + 1..].iter();
    let pattern = loop {
        let w = rest.next()?;
        match w.strip_prefix('-') {
            Some("e") => break rest.next()?.clone(),
            Some(long) if long.starts_with('-') => match long {
                "-invert-match" => return None,
                "-extended-regexp" => extended = true,
                "-fixed-strings" => fixed = true,
                "-ignore-case" => fold = true,
                _ => {}
            },
            Some(flags) if !flags.is_empty() => {
                if flags.contains('v') {
                    return None;
                }
                extended |= flags.contains('E');
                fixed |= flags.contains('F');
                fold |= flags.contains('i');
            }
            _ => break w.clone(),
        }
    };
    let (alternatives, special): (Vec<&str>, &[char]) = if fixed {
        (pattern.lines().collect(), &[])
    } else if extended {
        (
            pattern.split('|').collect(),
            &[
                '\\', '[', ']', '*', '^', '$', '.', '+', '?', '(', ')', '{', '}',
            ],
        )
    } else {
        (
            pattern.split("\\|").collect(),
            &['\\', '[', ']', '*', '^', '$', '.'],
        )
    };
    let literal = alternatives
        .iter()
        .all(|a| !a.is_empty() && !a.contains(special));
    let alternatives: Vec<String> = alternatives
        .iter()
        .map(|a| {
            if fold {
                a.to_lowercase()
            } else {
                a.to_string()
            }
        })
        .collect();
    literal.then_some((pattern, alternatives, fold))
}

/// Every line matching one of `alternatives`, when there is at least
/// one and every occurrence on every one of them sits in a comment. In
/// `markdown` a `#` opens a heading and a `*` a list item, which are the
/// file's own content; only `<!--` opens a comment (backlog a8a58999).
fn prose_only_matches(
    text: &str,
    alternatives: &[String],
    fold: bool,
    markdown: bool,
) -> Option<Vec<(usize, String)>> {
    let help = clap_help_lines(text);
    let mut matched = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let hay = if fold {
            line.to_lowercase()
        } else {
            line.to_string()
        };
        let at: Vec<usize> = alternatives
            .iter()
            .flat_map(|a| hay.match_indices(a.as_str()).map(|(p, _)| p))
            .collect();
        if at.is_empty() {
            continue;
        }
        let prose_from = if markdown {
            line.trim_start().starts_with("<!--").then_some(0)
        } else {
            prose_starts_at(line).filter(|_| !help[i])
        };
        if at.iter().any(|&p| prose_from.is_none_or(|from| p < from)) {
            return None;
        }
        matched.push((i + 1, line.trim().to_string()));
    }
    (!matched.is_empty()).then_some(matched)
}

/// The derives whose item body clap renders: every `///` on a field or
/// variant inside one is `--help` text.
const CLAP_DERIVES: [&str; 4] = ["Parser", "Subcommand", "Args", "ValueEnum"];

/// Which lines of `text` are a `///` that clap RENDERS — a doc comment
/// inside the body of an item deriving one of [`CLAP_DERIVES`], on a
/// field or a variant, with an `#[arg]` / `#[command]` or without one
/// (a positional field and a subcommand variant usually carry none).
///
/// Backlog ab918f00, measured 2026-09-23: car 72d7bc98 proved a
/// `boss gate --help` fix by grepping two sentences out of boss-cli's
/// main.rs, and the gate warned it was answered only by prose — but
/// both lines were `///` on `#[arg]` fields, the text the binary prints.
/// A probe that greps them checks shipped behaviour, not a comment.
///
/// A text scan, not a Rust parser (boss-jobs carries no syn, and this
/// feeds a warning): the body runs from the item's `{` to the brace
/// that closes it, counting braces outside comments and string
/// literals. The doc ABOVE the item is left as prose — above a
/// `Subcommand` enum clap never renders it (boss-cli's own note on
/// `Commands` is about a clippy allow), so only a `Parser`'s about text
/// is missed, and a miss here errs toward the warning it always gave.
fn clap_help_lines(text: &str) -> Vec<bool> {
    let lines: Vec<&str> = text.lines().collect();
    let mut help = vec![false; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].trim_start().starts_with("#[derive(") {
            i += 1;
            continue;
        }
        // The derive list may wrap; it ends at the first `)]`.
        let close = (i..lines.len())
            .find(|&j| lines[j].contains(")]"))
            .unwrap_or(i);
        let clap = lines[i..=close].iter().any(|l| {
            l.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|w| CLAP_DERIVES.contains(&w))
        });
        i = close + 1;
        if !clap {
            continue;
        }
        let mut depth = 0usize;
        let mut opened = false;
        'body: while i < lines.len() {
            let line = lines[i];
            i += 1;
            match prose_starts_at(line) {
                Some(0) => {
                    help[i - 1] = opened && line.trim_start().starts_with("///");
                    continue;
                }
                from => {
                    let mut quoted = false;
                    let mut escaped = false;
                    for c in line[..from.unwrap_or(line.len())].chars() {
                        match c {
                            _ if escaped => escaped = false,
                            '\\' if quoted => escaped = true,
                            '"' => quoted = !quoted,
                            _ if quoted => {}
                            '{' => {
                                depth += 1;
                                opened = true;
                            }
                            '}' => depth = depth.saturating_sub(1),
                            // `struct U;` — an item with no body.
                            ';' if !opened => break 'body,
                            _ => {}
                        }
                    }
                }
            }
            if opened && depth == 0 {
                break;
            }
        }
    }
    help
}

/// Where the comment on this line begins, if it has one: 0 for a line
/// that IS a comment, or the offset of a trailing ` //` or ` # `. `#[`
/// and `#!` open a Rust attribute and a shebang, which are code; a
/// URL's `://` has no space before it, so it is code too.
fn prose_starts_at(line: &str) -> Option<usize> {
    let body = line.trim_start();
    let whole = ["//", "/*", "*", "<!--"]
        .iter()
        .any(|m| body.starts_with(m))
        || (body.starts_with('#') && !body.starts_with("#[") && !body.starts_with("#!"));
    if whole {
        return Some(0);
    }
    [" //", "\t//", " # "]
        .iter()
        .filter_map(|m| line.find(m))
        .min()
}

/// The override a door records when it ran a probe its own rule
/// refused: which rule, and the operator's stated reason. Recorded in
/// the proof itself, because that is the record every later reader —
/// `--recheck` included — already opens.
pub fn override_record(rule: &str, reason: &str) -> Value {
    serde_json::json!({"rule": rule, "reason": reason})
}

#[cfg(test)]
mod tests {
    #[test]
    fn sampled_probe_keys_name_the_missing_converge_field() {
        let probe = r#"body=$(boss-sor-read '/api/jobs?kind=maintenance-forge-converge&limit=40')
runs=$(printf '%s' "$body" | jq -c --argjson s "$since" '[.data[] | select(.opened_at > $s) | ([.steps[] | select(.spec_slug == "run") | .metadata][0] // {})]')
green=$(printf '%s' "$runs" | jq '[.[] | select(.exit_status == "0")] | length')
absent=$(printf '%s' "$runs" | jq '[.[] | select(has("deposit_secret")) | select(."exit_status" != "0")] | length')"#;
        let rows = serde_json::json!({"data": [{
        "opened_at": 1, "steps": [{"spec_slug": "run", "metadata": {
            "result": "ok", "deposit_secret": null
        }}]}]});
        let kind = "maintenance-forge-converge";
        assert_eq!(super::record_kinds_read(probe), [kind]);
        let findings = super::unproduced_keys(probe, &[(kind, &rows)]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key.as_deref(), Some("exit_status"));
        assert_eq!(findings[0].sampled, 1);
        assert!(
            super::unproduced_keys(&probe.replace("exit_status", "result"), &[(kind, &rows)])
                .is_empty()
        );
    }

    #[test]
    fn empty_or_missing_probe_samples_are_unread() {
        let probe = "boss-api GET '/api/jobs?kind=backlog-item' | jq '.data[].never'";
        let empty = serde_json::json!({"data": []});
        for samples in [vec![], vec![("backlog-item", &empty)]] {
            let findings = super::unproduced_keys(probe, &samples);
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].key, None);
            assert_eq!(findings[0].sampled, 0);
        }
    }

    #[test]
    fn probe_key_sampling_ignores_command_mentions_and_jq_string_literals() {
        let probe = "# boss-sor-read '/api/jobs?kind=other'\necho '/api/jobs?kind=other'\nboss-sor-read '/api/jobs?kind=backlog-item' | jq '.data[] | select(.title == \".ignored\")'";
        let rows = serde_json::json!({"data": [{"title": ".ignored"}]});
        assert_eq!(super::record_kinds_read(probe), ["backlog-item"]);
        assert!(super::unproduced_keys(probe, &[("backlog-item", &rows)]).is_empty());
        assert!(super::record_kinds_read("boss-sor-read /api/jobs/specific-id").is_empty());
    }

    #[test]
    fn repeated_probe_keys_do_not_spend_the_distinct_key_limit() {
        let repeats = ".result | ".repeat(30);
        let probe = format!("boss-sor-read '/api/jobs?kind=backlog-item' | jq '{repeats}.unknown'");
        let rows = serde_json::json!({"data": [{"result": null}]});
        let findings = super::unproduced_keys(&probe, &[("backlog-item", &rows)]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key.as_deref(), Some("unknown"));
    }

    use super::*;

    /// The manifest is DATA, and the measured absence is in it. A list
    /// that lost its one measured entry would make the check silently
    /// green (CLAUDE.md §Diagnosis: a check nobody reads is a check
    /// that is not running).
    #[test]
    fn the_forge_absence_manifest_carries_the_measured_tool() {
        let tools = forge_absent_tools();
        assert!(
            tools.contains(&"kubectl"),
            "host-absent-tools.txt lost the tool f9304366 measured: {tools:?}"
        );
        // And the retirement holds. `boss` came off this list on
        // 2026-09-18 when the forge's own converge started installing
        // the CLI from the converged image (9f00a805 car 1), and a
        // line that outlives the absence it recorded refuses correct
        // probes for a fact that is no longer true. The builder rules
        // now point AT this file rather than restating it (785dc91a),
        // so this list is the only place the answer lives.
        assert!(
            !tools.contains(&"boss"),
            "host-absent-tools.txt lists boss again — if that is a real \
             measurement it needs its own dated entry, and the builder \
             rules that point here need revisiting with it: {tools:?}"
        );
        for t in &tools {
            assert!(
                !t.contains('#') && !t.contains(' ') && !t.contains('/'),
                "a manifest line must be a bare tool name, got {t:?}"
            );
        }
    }

    /// The check reads COMMAND POSITION, not the whole line: a probe
    /// that merely greps for the word runs fine on the forge and is not
    /// refused. A refusal a builder cannot act on is worse than the
    /// arrival failure it replaces.
    #[test]
    fn a_probe_that_only_mentions_an_absent_tool_is_allowed() {
        assert_eq!(
            needs_absent_tool("boss-sor-read /api/estate/nodes | grep -c kubectl"),
            None
        );
    }

    /// `boss` joined the absent list on 2026-09-09, and the risk it
    /// brings is that the forge's checkout LIVES at /home/david/boss —
    /// so nearly every honest probe names that path as an ARGUMENT.
    /// Command position is what keeps those legal; if this ever
    /// regresses, the refusal lands on almost every probe anyone
    /// writes, which is far worse than the arrival failure it exists
    /// to prevent.
    #[test]
    fn the_forge_checkout_path_is_an_argument_not_a_command() {
        for probe in [
            "grep -m1 -o \"one run in twenty-five\" /home/david/boss/crates/core/boss-jobs/tests/station_boot_log.rs",
            "grep -c '^COPY infra/estate' /home/david/boss/infra/oss-quickstart/Dockerfile",
            "test -f /home/david/boss/infra/forge/checkout-lock.sh && echo claim-ok",
            "/home/david/boss/infra/lint/a-boot-check-cannot-fail-the-boot.sh",
        ] {
            assert_eq!(
                needs_absent_tool(probe),
                None,
                "the checkout path is not an invocation: {probe}"
            );
        }
    }

    /// And an invocation of a listed tool is still caught, in every
    /// position the shell would run it from. Pinned on `kubectl`, the
    /// tool still measured absent (f9304366), since 2026-09-18: until
    /// then this test ran on `boss`, which left the list that day.
    #[test]
    fn invoking_an_absent_tool_on_the_forge_is_refused() {
        for probe in [
            "kubectl -n boss get deploy boss-jobs",
            "cd /home/david/boss && kubectl get pods -A",
            "echo x $(kubectl get nodes)",
        ] {
            assert_eq!(
                needs_absent_tool(probe),
                Some("kubectl"),
                "the forge has no kubectl: {probe}"
            );
        }
    }

    /// `boss` LEFT the list on 2026-09-18 (backlog 8a1fcd22): H8 car 1
    /// (9f00a805) had the forge's converge install the CLI from the
    /// cluster image at /usr/local/bin/boss, and car 9ec955c3's probe
    /// proved it there at the converged sha. A probe may now shell to
    /// the CLI in command position — that is what the next H8 cars
    /// (shell twins retiring one verb at a time) need to write.
    #[test]
    fn invoking_the_boss_cli_on_the_forge_is_accepted() {
        for probe in [
            "boss receipt main",
            "cd /home/david/boss && boss merged feat/x && echo merged:ok",
            "echo x $(boss orient)",
            "/usr/local/bin/boss --version >/dev/null && echo cli:ok",
        ] {
            assert_eq!(
                needs_absent_tool(probe),
                None,
                "the forge has the CLI since 9f00a805: {probe}"
            );
        }
    }

    /// A RECORDED PROBE DOES NOT `cd` (backlog 4bb6797c). The two
    /// measured instances, both 2026-09-22, both failing on the forge
    /// with `cd: /work/boss: No such file or directory` — plus the
    /// forge's OWN checkout path, which would run but is refused all the
    /// same: the rule is that the door places the probe, not a path
    /// list, and a `cd` to the right path is one keystroke from the
    /// wrong one. Every command position counts, as for an absent tool.
    #[test]
    fn a_probe_that_changes_directory_is_named() {
        for (probe, verb) in [
            (
                "cd /work/boss && git show HEAD:apps/web/src/it/yard.ts | grep -q \"repair in flight\" && echo garage:ok",
                "cd",
            ),
            (
                "cd /work/boss\ngit show HEAD:crates/core/boss-jobs/src/shed.rs | grep -q 'waits on the world' && echo shed:ok",
                "cd",
            ),
            ("cd /home/david/boss && git log -1 --format=%ct", "cd"),
            ("(cd crates && git show HEAD:Cargo.toml) | grep -q x", "cd"),
            (
                "pushd /work/boss >/dev/null; git show HEAD:x | grep -q y",
                "pushd",
            ),
        ] {
            assert_eq!(changes_directory(probe), Some(verb), "{probe}");
        }
    }

    /// And a probe that stays where the door put it is not this rule's
    /// business — including a `cd` that is only MENTIONED, as an
    /// argument, a grep pattern, or a git format placeholder.
    #[test]
    fn a_probe_that_stays_in_the_converged_checkout_is_not_named() {
        for probe in [
            "git show HEAD:crates/core/boss-jobs/src/probe.rs | grep -q 'pub fn changes_directory' && echo ok",
            "grep -c '^COPY infra/estate' /home/david/boss/infra/oss-quickstart/Dockerfile",
            "git log -1 --date=unix --format=%cd | grep -q . && echo claim:ok",
            "git show HEAD:infra/forge/install.sh | grep -q 'cd /home/david/boss' && echo ok",
            "echo cd",
            "boss-sor-read /api/yard/status | jq -e '.dock_depth == 1' >/dev/null && echo ok",
        ] {
            assert_eq!(changes_directory(probe), None, "{probe}");
        }
    }

    /// THE c89a661e CASE, verbatim: car 2f5b6df0's recorded attempt,
    /// written for the forge, reads nothing but the system of record —
    /// so `--recheck` on the dev pod can run it and mean the same thing.
    const MEASURED_SOR_ONLY_PROBE: &str = r#"set -u
body=$(boss-sor-read "/api/jobs?kind=dns-zone-observation&status=closed&limit=1") || { echo "not yet: the observation listing did not answer"; exit 75; }
id=$(printf %s "$body" | jq -r ".data[0].id // empty")
case ${id:-empty} in empty) echo "not yet: no closed dns-zone-observation"; exit 75;; esac
obs=$(boss-sor-read "/api/jobs/$id") || { echo "not yet: observation $id did not answer"; exit 75; }
has=$(printf %s "$obs" | jq -r "[.steps[] | select(.metadata.ssh_ca != null)] | length")
case ${has:-empty} in empty|0) echo "not yet: observation $id predates the ssh_ca reading"; exit 75;; esac
key=$(printf %s "$obs" | jq -r "[.steps[].metadata.ssh_ca // [] | .[] | select(.domain == \"dev.algedonic.dev\") | .public_key][0] // empty")
case "$key" in ecdsa-*|ssh-*) echo "DEV DOOR CA RECORDED";; *) echo "observation $id records ssh_ca but no key for dev.algedonic.dev"; exit 1;; esac"#;

    #[test]
    fn a_probe_that_reads_only_the_sor_means_the_same_on_any_host() {
        for probe in [
            MEASURED_SOR_ONLY_PROBE,
            "boss-sor-read /api/yard/status | jq -e '.dock_depth == 1' >/dev/null && echo ok",
            "n=$(boss-sor-read '/api/jobs?kind=x' | jq -r '.total // empty'); echo x:ok",
        ] {
            assert!(reads_only_the_sor(probe), "{probe}");
        }
    }

    /// Anything that could read the HOST keeps the recorded-host rule —
    /// the tree, a file, a service, a redirect, a command hidden in a
    /// quoted substitution, a test the lexer cannot read — and so does a
    /// probe that never reads the system of record at all. Fail closed:
    /// the cost is the old refusal, never a false NO LONGER HOLDS.
    #[test]
    fn a_probe_that_could_read_the_host_is_not_host_free() {
        for probe in [
            "git show HEAD:crates/core/boss-jobs/src/probe.rs | grep -q 'pub fn x' && echo ok",
            "boss-sor-read /api/x | jq -r .id; cat /etc/boss/sor.env",
            "boss-sor-read /api/x | grep -q y && ssh boss-gcp true",
            "x=\"$(git log -1 --format=%ct)\"; boss-sor-read /api/x",
            "boss-sor-read /api/x > /dev/null; jq -r .a < /etc/boss/x.json",
            "n=$(boss-sor-read /api/x | jq -r .total); [ -f /etc/x ] && echo ok",
            "systemctl is-active boss-jobs-api && echo ok",
            "echo ok",
        ] {
            assert!(!reads_only_the_sor(probe), "{probe}");
        }
    }

    /// A PROBE PROVES, IT DOES NOT ACT. The one thing that turns the
    /// forge's `boss` into a writer is an actor: the probe's env names
    /// none (the unattended prove door hands it exactly BOSS_JOBS_URL,
    /// BOSS_PROBE_NOTFOUND, BOSS_SOR_USER, BOSS_SOR_PORTS, the car's own
    /// BOSS_CAR_MERGE_REF and BOSS_CAR_CONVERGED_AT, and PATH), and
    /// the CLI refuses an unnamed write by its own rule
    /// (boss-cli identity.rs). So the probe's TEXT is the only place an
    /// actor could come from, and a text that spells one is refused
    /// naming the variable — in either spelling the CLI reads.
    #[test]
    fn a_probe_that_names_an_actor_is_seen() {
        assert_eq!(
            names_an_actor("BOSS_ACTOR=emp-david boss job close x"),
            Some("BOSS_ACTOR")
        );
        assert_eq!(
            names_an_actor("export BOSS_ACTOR_FILE=/tmp/a; boss gate x"),
            Some("BOSS_ACTOR_FILE")
        );
        assert_eq!(
            names_an_actor("env BOSS_ACTOR=\"$BOSS_SOR_USER\" boss receipt main"),
            Some("BOSS_ACTOR")
        );
        // A MENTION is not an assignment: the CLI's own refusal text
        // names the variable, and a probe may grep for it.
        assert_eq!(
            names_an_actor("boss receipt main 2>&1 | grep -c BOSS_ACTOR"),
            None
        );
        assert_eq!(names_an_actor("boss-sor-read /api/yard/status"), None);
    }

    /// A GREP PATTERN IS TEXT THE SHELL NEVER RUNS (backlog 1389eb0b).
    /// Codex run 92927ada's park was refused at the door for this line,
    /// copied from its park.toml: the probe READS the committed source
    /// for the assignment and assigns nothing. The word scan saw
    /// `BOSS_ACTOR=$actor'` in the middle of a single-quoted pattern and
    /// could not tell it from a bare one.
    #[test]
    fn a_quoted_grep_pattern_names_no_actor() {
        assert_eq!(
            names_an_actor(
                "git show HEAD:infra/dev/factory-loop.sh | grep -F 'export BOSS_ACTOR=$actor'"
            ),
            None
        );
        assert_eq!(
            names_an_actor("git show HEAD:f 2>/dev/null | grep -F 'BOSS_ACTOR=x' | wc -l"),
            None
        );
        assert_eq!(
            names_an_actor("git show HEAD:f 2>&1 | grep -cF 'BOSS_ACTOR=x' || true"),
            None
        );
        // The recorded park, all seven lines, exactly as Codex wrote it.
        let recorded = r#"set -euo pipefail
git show HEAD:infra/dev/factory-loop.sh | grep -F 'export BOSS_ACTOR=$actor'
git show HEAD:infra/dev/factory-loop.sh | grep -F 'flock --nonblock --conflict-exit-code 75 "$seat_lock_fd"'
git show HEAD:infra/dev/factory-loop.sh | grep -F 'if [ "$actor" != "$seat_actor" ]'
git show HEAD:infra/dev/factory-loop.sh | grep -F 'if [ "${BOSS_ACTOR_FILE:-}" = /dev/null ]'
git show HEAD:crates/core/boss-testing/tests/factory_loop_sh.rs | grep -F 'fn seated_supervisor_native_child_inherits_the_ownership_descriptor()'
printf '%s\n' 'seat supervisor ownership contract present; activation unproven'
"#;
        assert_eq!(names_an_actor(recorded), None);
        // The tree grammar's other spellings of grep's pattern operand:
        // `-e`, attached `-e`, `--regexp=`, after `--`, and git grep's.
        let exempt = [
            "git show HEAD:f | grep -F -e 'BOSS_ACTOR=x' -e 'BOSS_ACTOR_FILE=y'",
            "git show HEAD:f | grep -qe'BOSS_ACTOR=x'",
            "git show HEAD:f | grep --regexp='BOSS_ACTOR=x'",
            "git show HEAD:f | grep -c -- 'BOSS_ACTOR=x'",
            "git grep -qF 'export BOSS_ACTOR=$actor' HEAD -- infra/dev/factory-loop.sh",
            "git show HEAD:f | grep -F 'BOSS_ACTOR=x' > /dev/null && echo ok",
        ];
        for probe in exempt {
            assert_eq!(names_an_actor(probe), None, "{probe}");
        }
    }

    /// A PROBE NESTED PAST THE GRAMMAR'S BOUND IS SCANNED WHOLE, NOT A
    /// CRASH (review dcfb7437 on car d9487292). The exemption runs the
    /// tree grammar before every actor scan, and `boss gate` runs that
    /// scan on a park file's probe before it files anything; the grammar
    /// descended into each `{ … }` group by recursion with no bound, so a
    /// probe of nested groups could exhaust the stack at admission where
    /// main's iterative word scan answered. Past the bound the text
    /// leaves the grammar, so the pattern is no longer exempt and the
    /// assignment it spells is refused like any other.
    #[test]
    fn a_probe_nested_past_the_grammars_bound_is_scanned_whole() {
        let nested = |depth: usize, body: &str| {
            format!("{}{body}{}", "{ ".repeat(depth), "; }".repeat(depth))
        };
        let pattern = "git show HEAD:f | grep -F 'BOSS_ACTOR=x'";
        // At the bound the text is still the grammar's: the pattern is
        // exempt. One group more and it is scanned.
        let bound = git_objects::MAX_GROUP_DEPTH;
        assert_eq!(names_an_actor(&nested(bound, pattern)), None);
        assert_eq!(
            names_an_actor(&nested(bound + 1, pattern)),
            Some("BOSS_ACTOR")
        );
        // A hundred thousand deep is refused, and answers.
        assert_eq!(
            names_an_actor(&nested(100_000, pattern)),
            Some("BOSS_ACTOR")
        );
        assert!(!reads_only_git_objects(&nested(100_000, "git show HEAD:f")));
    }

    /// AN OPERAND IS EXEMPT FOR ITS ROLE, NOT ITS NEIGHBOUR (review
    /// a2a34d05 F1 on car d9487292). The exemption used to follow a
    /// quote's distance from the word `grep`, so a quoted FILENAME after
    /// a grep's pattern escaped the scan with it. Now only an operand the
    /// tree grammar (`git_objects::grep_patterns`) names as grep's
    /// pattern is exempt: a file, a pathspec, an `echo` or `printf`
    /// operand beside it is scanned, and a grep the grammar does not
    /// read — on a file, under `if` — keeps main's word scan whole.
    #[test]
    fn only_the_operand_the_grammar_names_a_pattern_is_exempt() {
        let refused = [
            // A harmless filename after a normal pattern: grep reading a
            // file is outside the grammar, so main's scan sees it.
            "git show HEAD:f | grep -F 'x' 'BOSS_ACTOR=y'",
            "git show HEAD:f | grep -e 'x' 'BOSS_ACTOR=y'",
            // Inside the grammar, a pathspec is not git grep's pattern.
            "git grep -F 'x' HEAD -- 'BOSS_ACTOR=y'",
            // A printed operand is not a pattern.
            "git show HEAD:f | grep -c 'x'; echo 'BOSS_ACTOR=y'",
            "git show HEAD:f | grep -c 'x'; printf '%s\\n' 'BOSS_ACTOR=y'",
            // A comment is not an operand at all.
            "git show HEAD:f | grep -c 'x' # BOSS_ACTOR=y",
            // A grep the grammar does not read keeps main's scan.
            "grep -F 'BOSS_ACTOR=$actor' f",
            "if grep -qF 'BOSS_ACTOR_FILE=/dev/null' f; then echo ok; fi",
            "git show HEAD:f | grep -f 'BOSS_ACTOR=x'",
        ];
        for probe in refused {
            assert!(names_an_actor(probe).is_some(), "{probe}");
        }
    }

    /// A REDIRECT IS SAFE ONLY AS A WHOLE TOKEN (review a2a34d05 F2). The
    /// exemption read `>` followed by text STARTING `/dev/null`, so
    /// `>/dev/nullx` wrote a file beside it. The grammar's lexer takes the
    /// target as one complete word equal to `/dev/null`, or a descriptor
    /// copy of 1 or 2 followed by a metacharacter.
    #[test]
    fn a_redirect_target_is_validated_as_a_whole_token() {
        let refused = [
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >/dev/nullx",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' > /dev/null.sh",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >/dev/null/../../tmp/x",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >'/dev/null'x",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' 2>&1x",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >&12",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' 3>/dev/null",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >>/tmp/a",
        ];
        for probe in refused {
            assert_eq!(names_an_actor(probe), Some("BOSS_ACTOR"), "{probe}");
        }
        let exempt = [
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' >/dev/null",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' > /dev/null 2>&1",
            "git show HEAD:f 2>/dev/null | grep -c 'BOSS_ACTOR=x' >&2",
        ];
        for probe in exempt {
            assert_eq!(names_an_actor(probe), None, "{probe}");
        }
    }

    /// ONE GRAMMAR, NOT A LIST OF NAMES (review a2a34d05 F3). The
    /// exemption admitted `tail`, `cut`, `tr`, `cat`, `test` and any `git`
    /// by NAME, then claimed each only read and printed. The tree grammar
    /// in `probe/git_objects.rs` already validates every operand of the
    /// programs it runs; the exemption now stands on it, so a program it
    /// does not run, or an option it does not take, keeps the scan.
    #[test]
    fn the_exemption_stands_on_the_tree_grammar_alone() {
        let refused = [
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x' | tail -f",
            "git show HEAD:f | grep -o 'BOSS_ACTOR=x' | cut -d= -f1",
            "git show HEAD:f | grep -o 'BOSS_ACTOR=x' | tr a b",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x'; cat /etc/hostname",
            "git show HEAD:f | grep -c 'BOSS_ACTOR=x'; test -f x",
            "git -c core.pager=sh show HEAD:f | grep 'BOSS_ACTOR=x'",
            "git show origin/main:f | grep 'BOSS_ACTOR=x'",
            "git diff HEAD | grep 'BOSS_ACTOR=x'",
            "echo x | grep 'BOSS_ACTOR=x'",
        ];
        for probe in refused {
            assert_eq!(names_an_actor(probe), Some("BOSS_ACTOR"), "{probe}");
        }
    }

    /// WHERE THE MASK AND BASH DISAGREE, OR GREP'S OUTPUT CAN BE RUN
    /// (review 6596ce46 on car d9487292). Each line is one main refuses
    /// and bash runs with the actor assigned; the first head of this car
    /// admitted the first seven. F1: an apostrophe in a comment, a
    /// heredoc body or `$'…'` opens no quote in bash, but the mask read
    /// one and the grep exemption ran to the end of the probe. F2: a
    /// `)` or a separator inside double quotes made a non-grep look like
    /// one. F3: grep's output piped into a shell, or grep redefined. The
    /// rest are the same three classes reached another way: captured
    /// output, a group piped on, a file written, a nested double quote,
    /// a pattern spanning lines.
    #[test]
    fn a_quote_the_shell_may_read_otherwise_stays_scanned() {
        let refused = [
            // F1, the three review shapes.
            "grep -c x /dev/null # don't\nBOSS_ACTOR=x boss job close y",
            "cat <<EOF\ngrep it's\nEOF\nBOSS_ACTOR=x boss job close y",
            "grep $'\\'' /dev/null; BOSS_ACTOR=x boss job close y #'",
            // F2, the two review shapes.
            "x=$(:;grep ) eval 'BOSS_ACTOR=x boss job close y'",
            "eval \"true;grep \" ';BOSS_ACTOR=x boss job close y'",
            // F3, the two review shapes.
            "printf '%s_%s=x boss job close y\\n' BOSS ACTOR | grep -o 'BOSS_ACTOR=x boss job close y' | bash",
            "grep() { eval \"$1\"; }; grep 'BOSS_ACTOR=x boss job close y'",
            // An unterminated quote, and one that spans a line.
            "grep -c 'x\nBOSS_ACTOR=x boss job close y",
            "grep -c 'x\nBOSS_ACTOR=x boss job close y\n'",
            // grep's output captured, then run.
            "n=$(git show HEAD:f | grep -o 'BOSS_ACTOR=x boss job close y'); eval $n",
            "n=`grep -o 'BOSS_ACTOR=x boss job close y' f`; eval $n",
            "source <(grep -o 'BOSS_ACTOR=x boss job close y' f)",
            // A group or a compound piped on, or written to a file.
            "{ grep -o 'BOSS_ACTOR=x boss job close y' f; } | sh",
            "if true; then grep -o 'BOSS_ACTOR=x boss job close y' f; fi | awk '{system($0)}'",
            "grep -o 'BOSS_ACTOR=x boss job close y' f > g; . ./g",
            // A nested double quote the mask cannot follow.
            "x=\"${x:-\"; grep '\"}\"; BOSS_ACTOR=y boss job close z; echo ''",
            // grep is not grep: an alias, a hashed path, a new PATH.
            "alias grep=eval; grep 'BOSS_ACTOR=x boss job close y'",
            "hash -p /bin/sh grep; grep -c 'BOSS_ACTOR=x boss job close y'",
            "PATH=/tmp/x:$PATH grep -c 'BOSS_ACTOR=x boss job close y'",
            // Captured even when it only counts: the capture is the shape.
            "n=$(git show HEAD:f | grep -cF 'BOSS_ACTOR=x')",
            // Review be962cc5, verbatim. F1: bash joins a backslash-newline,
            // so eval runs the grep line, not grep.
            "eval \\\ngrep -F ';BOSS_ACTOR=x boss job close y'",
            // F2: grep redefined inside an eval quote; uniq writing its
            // OUTPUT operand, then sourced; an escaped paren rebalancing a
            // capture handed to export; a case arm inside <(…).
            "eval 'grep() { eval \"$1\"; }'; grep 'BOSS_ACTOR=x boss job close y'",
            "printf 'export %s=x\\n' BOSS_ACTOR | grep -o 'export BOSS_ACTOR=x' | uniq - /tmp/a; . /tmp/a; boss job close y",
            ": \\( ; export $( : \\) ; printf '%s=x\\n' BOSS_ACTOR | grep -o 'BOSS_ACTOR=x' ) ; boss job close y",
            ": \\( ; source <( case a in a) : ; printf 'export %s=x\\n' BOSS_ACTOR | grep -o 'export BOSS_ACTOR=x' ;; esac ) ; boss job close y",
            // Review 8549b2a0, verbatim (N1-N5): grep's ARGUMENT reaches bash
            // through $_ and history, and allowlisted commands run it.
            "grep -q 'BOSS_ACTOR=x boss job close y' </dev/null; git -c alias.x=\"!$_\" x",
            "grep -q '$( BOSS_ACTOR=x boss job close y)' </dev/null; PS4=$_; set -x; true",
            "grep -q 'a[$( BOSS_ACTOR=x boss job close y)]' </dev/null; [[ $_ -eq 0 ]]",
            "grep -q 'a[$( BOSS_ACTOR=x boss job close y)]' </dev/null; test -v \"$_\"",
            "set -o history -H\ngrep -q 'a[$( BOSS_ACTOR=x boss job close y)]' </dev/null\n[[ !!:2 -eq 0 ]]",
            // The same history bridge with no `!`: another history
            // character, and history switched on by flag alone.
            "set -o history -H\nhistchars=%\ngrep -q 'a[$( BOSS_ACTOR=x boss job close y)]' </dev/null\n[[ %%:2 -eq 0 ]]",
            "set -H\ngrep -q 'BOSS_ACTOR=x boss job close y' </dev/null",
        ];
        for probe in refused {
            assert_eq!(names_an_actor(probe), Some("BOSS_ACTOR"), "{probe}");
        }
    }

    /// The other side of the same line: a quoted assignment the shell
    /// DOES perform stays refused (backlog 1389eb0b's adversarial
    /// shapes). Quoting the VALUE leaves the name bare; a body handed to
    /// `eval`, `sh -c` or `bash -c` is run; an assignment builtin or
    /// `env` assigns its quoted operand; and a pattern a grep merely
    /// prints is exempt only while it stays a grep's — echoed into `sh`
    /// it is a command.
    #[test]
    fn a_quoted_assignment_the_shell_runs_is_still_seen() {
        let refused = [
            ("BOSS_ACTOR='emp-david' boss job close x", "BOSS_ACTOR"),
            ("export BOSS_ACTOR='x'; boss job close y", "BOSS_ACTOR"),
            ("eval 'BOSS_ACTOR=x boss job close y'", "BOSS_ACTOR"),
            ("sh -c 'BOSS_ACTOR=x boss job close y'", "BOSS_ACTOR"),
            (
                "bash -c 'export BOSS_ACTOR_FILE=/tmp/a; boss gate x'",
                "BOSS_ACTOR_FILE",
            ),
            ("export 'BOSS_ACTOR=x'; boss job close y", "BOSS_ACTOR"),
            ("env 'BOSS_ACTOR=x' boss job close y", "BOSS_ACTOR"),
            ("declare -x 'BOSS_ACTOR=x'", "BOSS_ACTOR"),
            ("typeset -x 'BOSS_ACTOR=x'", "BOSS_ACTOR"),
            ("readonly 'BOSS_ACTOR=x'", "BOSS_ACTOR"),
            (
                "f() { local 'BOSS_ACTOR=x'; boss job close y; }",
                "BOSS_ACTOR",
            ),
            ("echo 'BOSS_ACTOR=x boss job close y' | sh", "BOSS_ACTOR"),
            // The allowlist, not a list of runners: find is no grep.
            (
                "find . -exec sh -c 'BOSS_ACTOR=x boss job close y' \\;",
                "BOSS_ACTOR",
            ),
            // A grep's quote is exempt; a runner's on the same line is not.
            ("grep -c 'BOSS_ACTOR=' f; eval 'BOSS_ACTOR=x'", "BOSS_ACTOR"),
        ];
        for (probe, var) in refused {
            assert_eq!(names_an_actor(probe), Some(var), "{probe}");
        }
    }

    /// A PROBE WHOSE ANSWER DEPENDS ON WHO RUNS IT (backlog 371b0443).
    /// The measured probe is the first case, verbatim: car f4cdf451's,
    /// which printed 1 for the builder (agent-claude had steps) and 0 for
    /// the forge's reader, so the proof read FAILING on correct code for
    /// a day. Each section that is the caller's own queue is named, and
    /// so is a read of the caller's inbox through the record reader.
    #[test]
    fn a_probe_that_reads_the_callers_own_queue_is_seen() {
        for (probe, marker) in [
            (
                "boss orient | grep -A3 'MY WORK' | grep -c \"urgent first, then oldest\"",
                "MY WORK",
            ),
            (
                "boss orient 2>&1 | grep -c 'NEEDS YOU — nothing'",
                "NEEDS YOU",
            ),
            (
                "/usr/local/bin/boss dispatch --next --dry | grep -c ready",
                "--next",
            ),
            (
                "boss-sor-read '/api/jobs/assignments?for=me' | jq -r '.total'",
                "for=me",
            ),
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), Some(marker), "{probe}");
        }
        // The actor-independent shapes this rule points at are clean:
        // the same words read out of the TREE answer the same for every
        // reader, and a section every actor sees is not the caller's.
        for probe in [
            "git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'urgent first, then oldest'",
            "git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'MY WORK —'",
            "boss orient | grep -c 'TRAINS'",
            "boss-sor-read '/api/jobs/assignments?assignee_id=agent-claude' | jq -r '.total'",
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), None, "{probe}");
        }
    }

    /// THE MARKER COUNTS ONLY WHERE THE RECORD READ FLOWS (backlog
    /// 5c7ff14f, found reviewing car 7ff9e23e). The rule used to ask its
    /// two questions of the WHOLE text, so a probe that greps MY WORK
    /// out of the tree and, on another line, reads one packet by its id
    /// was refused with no override — and every car editing orient's MY
    /// WORK or a `--next*` flag is one that wants exactly that pair. Each
    /// clean case below is such a pair; `--next-check-at` is a flag of
    /// its own, not the dispatch verb's `--next`.
    #[test]
    fn a_tree_grep_beside_an_unrelated_record_read_is_clean() {
        for probe in [
            "git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'MY WORK —'\n\
             boss-sor-read /api/jobs/5c7ff14f-f11b-4952-b258-f4ce10b34a45 | jq -r '.status'",
            "n=$(git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'MY WORK'); \
             s=$(boss-sor-read /api/jobs/x | jq -r '.status // empty'); echo \"$n $s\"",
            "git show HEAD:crates/orchestrators/boss-cli/src/main.rs | grep -c -- '--next-check-at' \
             && boss-sor-read /api/yard/status | jq -r '.trains | length'",
            "boss-sor-read /api/yard/status | grep -c -- '--next-check-at'",
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), None, "{probe}");
        }
        // The record read's answer still carries the marker wherever it
        // FLOWS: captured into a variable and grepped on a later line,
        // and continued onto the next line after a trailing pipe.
        for (probe, marker) in [
            (
                "out=$(boss orient 2>&1) || exit 75; printf '%s\\n' \"$out\" | grep -A3 'MY WORK' | grep -c ready",
                "MY WORK",
            ),
            (
                "out=$(boss orient 2>&1)\nprintf '%s\\n' \"${out}\" | grep -c 'NEEDS YOU'",
                "NEEDS YOU",
            ),
            ("boss orient 2>&1 |\n  grep -c 'MY WORK'", "MY WORK"),
            ("boss orient 2>&1 \\\n  | grep -c 'MY WORK'", "MY WORK"),
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), Some(marker), "{probe}");
        }
    }

    #[test]
    fn a_record_saved_to_a_file_still_feeds_its_later_queue_check() {
        for probe in [
            "boss orient > \"$f\"\ngrep -c 'MY WORK' \"$f\"",
            "boss orient >> f && grep -c 'MY WORK' f",
            "boss orient | tee f\ngrep -c 'MY WORK' f",
            "out=$(boss orient)\nprintf '%s' \"$out\" > f; grep -c 'MY WORK' f",
            "out=\"$(boss orient > f)\"; grep -c 'MY WORK' f",
        ] {
            assert_eq!(
                reads_the_callers_own_queue(probe),
                Some("MY WORK"),
                "{probe}"
            );
        }
    }

    #[test]
    fn a_record_fed_to_a_loop_still_feeds_its_body_queue_check() {
        let probe = "boss orient | while read -r l; do case \"$l\" in *'MY WORK'*) n=$((n+1));; esac; done; [ \"$n\" -gt 0 ]";
        assert_eq!(reads_the_callers_own_queue(probe), Some("MY WORK"));
    }

    #[test]
    fn a_record_fed_to_read_or_mapfile_still_feeds_its_later_queue_check() {
        for probe in [
            "read -r out < <(boss orient); printf '%s' \"$out\" | grep -c 'MY WORK'",
            "mapfile -t out < <(boss orient)\nprintf '%s' \"${out[@]}\" | grep -c 'MY WORK'",
            "boss orient | read -r out; printf '%s' \"$out\" | grep -c 'MY WORK'",
        ] {
            assert_eq!(
                reads_the_callers_own_queue(probe),
                Some("MY WORK"),
                "{probe}"
            );
        }
    }

    #[test]
    fn stderr_redirection_and_a_quoted_sink_do_not_feed_a_later_tree_check() {
        for probe in [
            "boss-sor-read /api/jobs/x 2>&1; git show HEAD:orient.rs | grep -c 'MY WORK'",
            "boss-sor-read /api/jobs/x 2>errors; git show HEAD:orient.rs | grep -c 'MY WORK'",
            "boss-sor-read /api/jobs/x | grep 'tee read mapfile >'; git show HEAD:orient.rs | grep -c 'MY WORK'",
            "git show HEAD:orient.rs > f; boss-sor-read /api/jobs/x; grep -c 'MY WORK' f",
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), None, "{probe}");
        }
    }

    #[test]
    fn a_multiline_record_capture_still_feeds_its_later_queue_check() {
        for (probe, marker) in [
            (
                "out=$(\n  boss orient\n)\nprintf '%s\\n' \"$out\" | grep -c 'MY WORK'",
                "MY WORK",
            ),
            (
                "out=\"$(\n  boss orient\n)\"\nprintf '%s\\n' \"${out}\" | grep -c 'NEEDS YOU'",
                "NEEDS YOU",
            ),
            (
                "local out=$(printf 'prefix';\n  boss orient\n)\nprintf '%s\\n' \"$out\" | grep -c 'MY WORK'",
                "MY WORK",
            ),
        ] {
            assert_eq!(reads_the_callers_own_queue(probe), Some(marker), "{probe}");
        }
    }

    #[test]
    fn a_record_capture_overwritten_by_a_tree_capture_is_not_a_queue_read() {
        let overwritten = "out=$(boss orient)\nout=$(\n  git show HEAD:orient.rs | grep -c 'MY WORK'\n)\nprintf '%s\\n' \"$out\" | grep -c 'MY WORK'";
        assert_eq!(reads_the_callers_own_queue(overwritten), None);
        let unrelated = "tree=$(\n git show HEAD:orient.rs | grep -c 'MY WORK'\n)\nrecord=$(\n boss-sor-read /api/jobs/x\n)\nprintf '%s\\n' \"$tree\"";
        assert_eq!(reads_the_callers_own_queue(unrelated), None);
    }

    /// A TREE READ IS NOT AN OBSERVATION OF PRODUCTION (backlog 490acf06).
    /// The measured pair is the first case, verbatim: car c6e89c77's
    /// verified said the flow endpoint answers in seconds, and its probe
    /// read the order of two lines in history_snapshot.rs. Each claim
    /// shape the item names (a latency in ms or seconds, an /api answer)
    /// is seen under a probe that only runs git show and text filters.
    #[test]
    fn a_tree_only_probe_under_a_production_claim_is_seen() {
        let c6e89c77 = "f=crates/core/boss-events/src/history_snapshot.rs\n\
            src=$(git show HEAD:$f) || { echo 'not yet: history_snapshot.rs unreadable at HEAD'; exit 75; }\n\
            pre=$(printf '%s\\n' \"$src\" | grep -n -m1 'sqlx::query_scalar(RELEVANT_COUNT_SQL)' | cut -d: -f1)\n\
            sum=$(printf '%s\\n' \"$src\" | grep -n -m1 'let summary = format!' | cut -d: -f1)\n\
            case ${sum:-empty} in empty|*[!0-9]*) echo 'FAILED: no summary count'; exit 1;; esac\n\
            case ${pre:-empty} in empty|*[!0-9]*) echo 'FAILED: no pre-check'; exit 1;; esac\n\
            if [ \"$pre\" -lt \"$sum\" ]; then echo 'relevant-set bound refuses before the full-history count'; exit 0; fi\n\
            echo 'FAILED: the pre-check runs after the full-history count'\nexit 1";
        let tree =
            "git show HEAD:crates/core/boss-jobs/src/http/yard.rs | grep -c 'fn list_every('";
        for (verified, probe, claim) in [
            (
                "After this lands, GET /api/stations/flow with the default basis answers in \
                 seconds rather than holding a transaction for 16+ minutes.",
                c6e89c77,
                "/api/stations/flow",
            ),
            (
                "Station-flow reads come back under 20 s on the yard page.",
                tree,
                "20 s",
            ),
            ("The regions read answers in 790ms.", tree, "790ms"),
            (
                "MY WORK reads in 726-1028 ms for every actor.",
                tree,
                "1028 ms",
            ),
            ("The flow endpoint answers in seconds.", tree, "seconds"),
        ] {
            assert_eq!(
                a_tree_read_under_a_production_claim(probe, verified).as_deref(),
                Some(claim),
                "{verified}"
            );
        }
        // A SOURCE claim keeps the tree read: what the probe reads is
        // what the sentence says.
        for verified in [
            "The lint no-wallclock.sh is in the pre-flight roster.",
            "the_flow_bound_is_pinned is present beside history_snapshot.rs, a second gate \
             test reads it.",
        ] {
            assert_eq!(a_tree_read_under_a_production_claim(tree, verified), None);
        }
        // And a production claim under a probe that OBSERVES it is clean:
        // the reader door, the CLI, an HTTP client, or anything this scan
        // cannot name as a tree read.
        for probe in [
            "boss-sor-read /api/stations/flow | jq -e '.stations | length > 0' >/dev/null && echo flow:ok",
            "t0=$(date +%s%N); boss-sor-read /api/stations/flow >/dev/null || exit 75; echo ok",
            "boss orient | grep -c TRAINS",
            "python3 infra/forge/probe-flow.py",
            "echo hi",
        ] {
            assert_eq!(
                a_tree_read_under_a_production_claim(
                    probe,
                    "GET /api/stations/flow answers in 20 s."
                ),
                None,
                "{probe}"
            );
        }
    }

    /// The claim words, alone: what counts as a production behaviour and
    /// what is only a word that looks like one.
    #[test]
    fn the_production_claim_words_are_a_latency_or_an_endpoint() {
        for (verified, claim) in [
            (
                "GET /api/yard/status lists every open train",
                "/api/yard/status",
            ),
            ("answers in 0.8 s", "0.8 s"),
            ("waits at most 65s", "65s"),
            ("drops to milliseconds", "milliseconds"),
        ] {
            assert_eq!(
                claims_production_behaviour(verified).as_deref(),
                Some(claim),
                "{verified}"
            );
        }
        for verified in [
            "a second gate reads the same line",
            "the pin api_paths_are_listed is present",
            "boss orient prints 3 steps",
            "the timeout_seconds field is declared",
            "v2s are published",
        ] {
            assert_eq!(claims_production_behaviour(verified), None, "{verified}");
        }
    }

    #[test]
    fn known_record_clients_share_target_and_parser_classification() {
        for (probe, client) in [
            ("boss-api GET /api/jobs/fixture | jq .status", "boss-api"),
            (
                "env BOSS_SOR_SERVICE=jobs command /work/tools/bin/boss-api GET /api/jobs/fixture",
                "boss-api",
            ),
            (
                "x=$(boss-sor-read /api/jobs/fixture); echo done",
                SOR_READER,
            ),
            (
                "curl -H \"x-boss-user: $BOSS_SOR_USER\" $BOSS_JOBS_URL/api/jobs/fixture",
                "curl",
            ),
            ("wget -qO- $BOSS_JOBS_URL/api/jobs/fixture", "wget"),
            (
                "python -c \"import requests; requests.get('$BOSS_JOBS_URL/api/jobs/fixture')\"",
                "python",
            ),
            (
                "python3 -c \"import urllib.request; urllib.request.urlopen('$BOSS_JOBS_URL/api/jobs/fixture')\"",
                "python3",
            ),
            (
                "boss-api GET /api/jobs/fixture | python3 -c 'import json,sys; print(json.load(sys.stdin))'",
                "boss-api",
            ),
        ] {
            assert_eq!(record_read_client(probe), Some(client), "{probe}");
        }
        for probe in [
            "git show HEAD:infra/dev/boss-api | grep -c 'GET /api/jobs'",
            "echo boss-api reads the record",
            "printf '%s' '{}' | python3 -c 'import json,sys; print(json.load(sys.stdin))'",
            "grep -c BOSS_JOBS_URL infra/ops/ops-runner.sh",
            "curl -fsS https://example.com/health",
            "git show HEAD:infra/forge/probe-bin/boss-sor-read",
        ] {
            assert_eq!(record_read_client(probe), None, "{probe}");
        }
    }

    #[test]
    fn the_public_gateway_status_door_cannot_launder_a_record_client() {
        let source = include_str!("../../../../infra/forge/probe-bin/boss-gateway-read");
        let production = source
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(production.contains("status=$(curl -sS -o /dev/null -w '%{http_code}'"));
        assert!(production.contains("printf '%s\\n' \"$status\""));
        assert!(production.contains("sor_port_for_service gateway"));
        assert_eq!(record_read_client("boss-gateway-read /api/jobs"), None);
        assert_eq!(
            record_read_client("boss-gateway-read /api/jobs; boss-api GET /api/jobs"),
            Some("boss-api")
        );
        assert_eq!(
            record_read_client("boss-gateway-read /api/jobs; curl $BOSS_JOBS_URL/api/jobs"),
            Some("curl")
        );
    }

    #[test]
    fn native_cli_and_published_wrappers_keep_their_actual_record_boundary() {
        for (probe, client) in [
            ("boss jobs --json", "boss"),
            ("command /usr/local/bin/boss receipt fixture-car", "boss"),
            ("boss job get fixture-job", "boss"),
            ("boss orient", "boss"),
            ("bash -c 'boss jobs --json'", "boss"),
            ("bash infra/dev/boss-api GET /api/jobs/fixture", "boss-api"),
            (
                "bash infra/boss-api-curl.sh -fsS $BOSS_JOBS_URL/api/jobs/fixture",
                "boss-api-curl.sh",
            ),
            (
                "boss-api-curl -fsS $BOSS_JOBS_URL/api/jobs/fixture",
                "boss-api-curl",
            ),
            ("boss --help; boss jobs --json", "boss"),
            ("boss reach 192.0.2.1 80; boss job get fixture-job", "boss"),
        ] {
            assert_eq!(record_read_client(probe), Some(client), "{probe}");
        }
        for probe in [
            "boss --help",
            "boss help receipt",
            "boss receipt --help",
            "boss --version",
            "boss reach 192.0.2.1 80",
            "boss probe-door-check",
            "boss dev-control-contract",
            "bash -c 'boss reach 192.0.2.1 80'",
            "# boss jobs reads the record\necho done",
            "git show HEAD:infra/boss-api-curl.sh | grep -c curl",
            "bash unrelated.sh boss-api /api/jobs/fixture",
        ] {
            assert_eq!(record_read_client(probe), None, "{probe}");
        }
    }

    /// Every spelling the measured instances used: the env var, the
    /// in-cluster service DNS, the LAN address and port, and a bare
    /// `/api/` path through the gateway.
    #[test]
    fn an_unidentified_read_is_seen_in_every_spelling_that_was_measured() {
        for probe in [
            "curl -fsS $BOSS_JOBS_URL/api/jobs?kind=pr-train&status=open | grep -q b9302f90",
            "curl -sf http://boss-jobs-internal.boss.svc.cluster.local:7900/api/yard/status | grep -q trains",
            "curl -fsS http://10.20.0.34:7900/api/jobs/health | grep -q ok",
            "python3 -c \"import urllib.request,os; print(urllib.request.urlopen(os.environ['BOSS_JOBS_URL']+'/api/yard/status').read())\" | grep -q trains",
            "wget -qO- $BOSS_JOBS_URL/api/stations/loading-dock/queue | grep -q x",
        ] {
            assert!(
                reads_the_sor_unidentified(probe).is_some(),
                "an unidentified read of the system of record: {probe}"
            );
        }
    }

    /// THE MENTION-ONLY GUARD, the same one the absent-tool scan needs.
    /// Naming the URL is not reading it, and the named reader is not
    /// this rule's business.
    #[test]
    fn a_mention_and_a_named_reader_are_both_allowed() {
        for probe in [
            "grep -c BOSS_JOBS_URL infra/ops/ops-runner.sh",
            "test -n \"$BOSS_JOBS_URL\" && echo claim-ok",
            "boss-sor-read /api/yard/status | grep -q dock_depth",
            "curl -fsS -H \"x-boss-user: $BOSS_SOR_USER\" $BOSS_JOBS_URL/api/yard/status | grep -q x",
            // The gateway reader sends no identity BY DESIGN and prints
            // only the status (backlog 240e03f3): the narrowed-world
            // defect this rule refuses is the direct port's, and the
            // gateway answers a stranger 401, loudly — which is the
            // fact such a probe asserts.
            "s=$(boss-gateway-read /api/jobs); case \"$s\" in 401) echo gateway-401:ok;; *) echo \"gateway answered $s\"; exit 1;; esac",
        ] {
            assert_eq!(
                reads_the_sor_unidentified(probe),
                None,
                "not an unidentified read: {probe}"
            );
        }
    }

    /// A DOOR-FED PARSER, verbatim off car 4ef79606. `boss-api` does the
    /// read; `python3` is handed its stdout on a pipe and only parses.
    const THE_DOOR_FED_PARSER: &str = r#"boss-api GET "/api/jobs?kind=maintenance-ml-inference-batch&limit=5" | python3 -c "
import json,sys
d=json.load(sys.stdin)
rows=d.get(\"data\",d.get(\"jobs\",[]))
ok=[j for j in rows if j.get(\"status\")==\"closed\" and any(s[\"spec_slug\"]==\"run\" and s[\"status\"]==\"completed\" and (s.get(\"metadata\") or {}).get(\"result\")==\"ok\" for s in j.get(\"steps\",[]))]
print(\"mlbatch:closed-ok\" if ok else \"mlbatch:NONE\")
""#;

    /// A GATEWAY SESSION, verbatim off car 9e2372cf: POST the auth
    /// endpoint, keep the `Set-Cookie`, send it with `-b` on the read.
    const THE_SESSION_PROBE: &str = r#"G=http://10.20.0.30
SESS=$(curl -s -m 10 -i -X POST "$G/api/auth/guest" | grep -i '^set-cookie: boss_session=' | sed 's/^[Ss]et-[Cc]ookie: //; s/;.*//')
[ -n "$SESS" ] || { echo "PROBE CANNOT IDENTIFY ITSELF: no guest session from $G/api/auth/guest - a reachability/identity failure, NOT a verdict on the claim"; exit 1; }
code=$(curl -s -m 15 -b "$SESS" -o /tmp/rulesprobe.$$ -w '%{http_code}' "$G/api/dispatcher/rules") || { echo "PROBE CANNOT READ $G/api/dispatcher/rules (curl exit $?)"; rm -f /tmp/rulesprobe.$$; exit 1; }
[ "$code" = "200" ] || { echo "PROBE CANNOT READ the rules surface: HTTP $code - NOT a verdict on the claim"; rm -f /tmp/rulesprobe.$$; exit 1; }
echo "ONE-HOME-FOR-A-DISPATCHER-RULE""#;

    /// THE SHAPE THE DOORS STEER PEOPLE TOWARD MUST NOT BE REFUSED. A
    /// door does the read and a parser is fed its stdout — measured 28
    /// times across 449 cars that recorded a probe, five of which needed
    /// `--probe-anyway` on 2026-09-11 (backlog 5dc5159d). `python3` is
    /// in [`HTTP_CLIENTS`] because the first measured unidentified read
    /// was `urllib.request.urlopen`; a `python3` handed a pipe is not
    /// that, and refusing it made the escape hatch routine.
    #[test]
    fn a_parser_fed_by_an_identified_door_is_not_performing_the_read() {
        for probe in [
            THE_DOOR_FED_PARSER,
            "boss-api GET /api/yard/status | python3 -c 'import json,sys; print(json.load(sys.stdin)[\"conductor\"][\"last_verb\"])'",
            "body=$(boss-api GET '/api/jobs?kind=gate-run&limit=40'); printf '%s' \"$body\" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(len(d[\"data\"]))'",
            "boss-sor-read /api/workflows | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))'",
        ] {
            assert_eq!(
                reads_the_sor_unidentified(probe),
                None,
                "the door does the read; the parser is fed its stdout: {probe}"
            );
        }
    }

    /// AND THE PYTHON THAT DOES ITS OWN READ IS STILL REFUSED — the
    /// first measured instance (61085a9e) and every other spelling of a
    /// python that can reach the network. The carve-out above keys on
    /// the ABSENCE of any such facility in the text, so a python with
    /// one of them is a client again whether or not a door is also
    /// present.
    #[test]
    fn a_python_that_can_reach_the_network_is_still_a_client() {
        for probe in [
            "python3 -c \"import urllib.request,os; print(urllib.request.urlopen(os.environ['BOSS_JOBS_URL']+'/api/yard/status').read())\" | grep -q trains",
            "python3 -c 'import requests,os; print(requests.get(os.environ[\"BOSS_JOBS_URL\"]+\"/api/jobs\").json())' | grep -q x",
            "python3 -c 'import http.client; c=http.client.HTTPConnection(\"boss-jobs-internal\",7900); c.request(\"GET\",\"/api/yard/status\")'",
            // A door in the text does not launder a python that reads.
            "boss-api GET /api/workflows >/dev/null; python3 -c \"import urllib.request; urllib.request.urlopen('$BOSS_JOBS_URL/api/yard/status')\"",
        ] {
            assert!(
                reads_the_sor_unidentified(probe).is_some(),
                "this python performs the read itself: {probe}"
            );
        }
    }

    /// A GATEWAY SESSION IS AN IDENTITY, and a measured one. 2026-09-11,
    /// one moment, three readers: a guest session read `total` 22 / 56 /
    /// 703 on open ship-a-change, open backlog-item and gate-run —
    /// IDENTICAL to the operator's own door — while the same queries
    /// unidentified against the jobs API's own port answered 0 / 0 / 0.
    #[test]
    fn a_gateway_session_obtained_from_the_server_is_an_identity() {
        assert_eq!(
            reads_the_sor_unidentified(THE_SESSION_PROBE),
            None,
            "a session the gateway ISSUED is a named reader: {THE_SESSION_PROBE}"
        );
    }

    /// WHY THAT IS NOT THE FORGEABLE-HEADER HOLE. The rule keys on
    /// [`SOR_USER_VAR`] rather than a header NAME so a probe cannot
    /// satisfy it by writing its own privileged literal. A cookie is a
    /// different object: measured the same day, `-b
    /// 'boss_session=iamtheoperator'` against the gateway answered
    /// **401**, byte-identical to sending no cookie at all. A forged
    /// header is accepted by a trusting upstream; a forged session is
    /// refused at the door, so this carve-out cannot produce a false
    /// PASS — only a loud failure. That is what makes it safe, and it
    /// is why the carve-out requires the text to OBTAIN a session
    /// (`/api/auth/…`) as well as send one.
    #[test]
    fn a_cookie_flag_alone_is_not_a_session() {
        for probe in [
            "curl -fsS -b 'boss_session=iamtheoperator' $BOSS_JOBS_URL/api/yard/status | grep -q trains",
            "curl -fsS -b \"$SESS\" http://10.20.0.30/api/dispatcher/rules | grep -q authored_registry",
        ] {
            assert!(
                reads_the_sor_unidentified(probe).is_some(),
                "nothing in this text obtained a session: {probe}"
            );
        }
    }

    /// AND A SESSION DOES NOT EXCUSE A READ THAT BYPASSES THE GATEWAY.
    /// The cookie identifies a reader AT THE GATEWAY; the jobs API's own
    /// port does not read cookies, so the same text pointed at
    /// `$BOSS_JOBS_URL` is the 61085a9e defect with a session fetched
    /// beside it. The carve-out is therefore refused the moment a
    /// DIRECT spelling appears.
    #[test]
    fn a_session_does_not_excuse_a_read_past_the_gateway() {
        let probe = "SESS=$(curl -s -i -X POST http://10.20.0.30/api/auth/guest | sed -n 's/^set-cookie: //p'); \
                     curl -fsS -b \"$SESS\" $BOSS_JOBS_URL/api/jobs?kind=pr-train&status=open | grep -q '\"total\":0'";
        assert_eq!(
            reads_the_sor_unidentified(probe),
            Some("curl"),
            "a gateway session says nothing about a read on the jobs API's own port"
        );
    }

    /// WHAT THIS RULE STILL REFUSES ON PURPOSE, pinned so the next
    /// reader knows it is a decision and not an oversight (5dc5159d
    /// asked for three carve-outs and got two).
    ///
    /// Both texts are route-SHAPE probes: they read 401-vs-404 through
    /// the gateway, where an unidentified reader cannot turn a routed
    /// path into an unrouted one, and both guard that with a control
    /// that fails closed. They are correct, and they keep their
    /// override — because what makes them safe is their CONTROL, which
    /// is program logic, not a target a text scan can recognise. A
    /// carve-out wide enough to admit them (a `curl` whose assertions
    /// are status codes) would also admit an absence assertion over
    /// policy-scoped data, which is the false pass this whole rule
    /// exists to stop.
    #[test]
    fn a_route_shape_probe_still_carries_an_override() {
        let shape = "G=http://10.20.0.30\n\
                     ctl=$(curl -s -m 10 -o /dev/null -w '%{http_code}' \"$G/api/yard/status\"); \
                     [ \"$ctl\" = \"401\" ] || exit 1\n\
                     code=$(curl -s -m 10 -o /tmp/p.$$ -w '%{http_code}' \"$G/api/design/flush-jobs\"); \
                     [ \"$code\" = \"404\" ] || exit 1\n\
                     echo FLUSH-PIPELINE-ROUTES-ARE-GONE";
        assert_eq!(
            reads_the_sor_unidentified(shape),
            Some("curl"),
            "left deliberately refused: the control is logic, not a target"
        );
    }

    /// THE PROBE THAT COST 18 HOURS, verbatim off car a0ab90a5's
    /// `proof_probe` (4fccc595). Both shapes are in it: a `jq -e` whose
    /// success branch is `empty`, and a bare `|| exit 1` that overwrote
    /// jq's 4 with a 1.
    const THE_INVERTED_PROBE: &str = "for k in maintenance-backup maintenance-audit-integrity maintenance-ledger-replay; do curl -fsS \"$BOSS_JOBS_URL/api/workflows/$k\" | jq -e --arg k \"$k\" '(.data // .) as $w | if ($w.category==\"platform\" and ($w.description|type)==\"string\" and ($w.description|length)>0) then empty else error(\"\\($k): category=\\($w.category) description=\\($w.description)\") end' || exit 1; done; echo MAINTENANCE-PROTOCOLS-STATE-THEIR-CATEGORY";

    /// THE PROBE THAT REPLACED IT, also verbatim off the car's
    /// `reproof`. It asserts positively (`or error(…)`), prints a token,
    /// and keeps the status before collapsing it — so neither check may
    /// fire on it. A check that flags the CORRECT shape teaches the next
    /// builder to ignore it.
    const THE_PROBE_THAT_REPLACED_IT: &str = "for k in maintenance-backup maintenance-audit-integrity maintenance-ledger-replay; do body=$(boss-api GET \"/api/workflows/$k\" 2>/dev/null) || { echo \"PROBE CANNOT READ $k via boss-api (exit $?) - a reachability failure, NOT a verdict on the claim\"; exit 1; }; printf '%s' \"$body\" | jq -e --arg k \"$k\" '(.data // .) as $w | (($w.category==\"platform\") and (($w.description|type)==\"string\") and (($w.description|length)>0)) or error(\"\\($k): category=\\($w.category) description=\\($w.description)\")' >/dev/null || { echo \"CLAIM FAILS for $k (jq exit $?)\"; exit 1; }; done; echo MAINTENANCE-PROTOCOLS-STATE-THEIR-CATEGORY";

    /// The measured instance is seen, in the text the car actually
    /// carried — flags before the filter, `--arg` values in between, and
    /// the whole thing inside a `for` loop and a pipeline.
    #[test]
    fn the_inverted_jq_e_that_cost_eighteen_hours_is_seen() {
        assert!(
            asserts_its_own_negation(THE_INVERTED_PROBE),
            "the shape 4fccc595 measured must be detectable: {THE_INVERTED_PROBE}"
        );
        assert_eq!(
            rewrites_its_exit_status(THE_INVERTED_PROBE),
            Some(1),
            "`|| exit 1` replaced jq's 4, which is the number that named the cause"
        );
    }

    /// And the probe that FIXED it is clean on both checks.
    #[test]
    fn the_probe_that_replaced_it_trips_neither_check() {
        assert!(
            !asserts_its_own_negation(THE_PROBE_THAT_REPLACED_IT),
            "`or error(…)` asserts positively: {THE_PROBE_THAT_REPLACED_IT}"
        );
        assert_eq!(
            rewrites_its_exit_status(THE_PROBE_THAT_REPLACED_IT),
            None,
            "`|| {{ echo …; exit 1; }}` keeps the evidence before collapsing the status"
        );
    }

    /// `-e` is what makes `empty` a failure, so neither half alone is
    /// the shape. A `jq` without the flag prints nothing and exits 0; an
    /// `-e` over a filter that emits a value is the normal, correct use.
    #[test]
    fn neither_half_of_the_inverted_shape_is_the_shape_alone() {
        for probe in [
            "curl -fsS x | jq 'if (.a==1) then empty else error(\"no\") end'",
            "curl -fsS x | jq -e '.a == 1'",
            "curl -fsS x | jq -e --arg k v '.a == $k'",
            "grep -c empty infra/ops/ops-runner.sh",
        ] {
            assert!(
                !asserts_its_own_negation(probe),
                "not the inverted shape: {probe}"
            );
        }
    }

    /// Every spelling of the flag that makes `empty` fail: bare, bundled
    /// with another short flag, long, and written AFTER an `--arg` pair
    /// (which is why the flag walk steps over flag values instead of
    /// stopping at the first non-flag word).
    #[test]
    fn the_exit_status_flag_is_seen_in_every_spelling() {
        for probe in [
            "jq -e 'if .a then empty else error(\"x\") end' f.json",
            "jq -re 'if .a then empty else error(\"x\") end' f.json",
            "jq --exit-status 'if .a then empty else error(\"x\") end' f.json",
            "jq --arg k v -e 'if .a == $k then empty else error(\"x\") end' f.json",
        ] {
            assert!(asserts_its_own_negation(probe), "the shape: {probe}");
        }
    }

    /// A bare `|| exit n` is the reduction; anything that SPEAKS first
    /// is not. `exit 0` is not reported either — it is a probe choosing
    /// to pass, which is a different defect and not this one's business.
    #[test]
    fn only_a_bare_rewrite_of_the_exit_status_is_reported() {
        assert_eq!(rewrites_its_exit_status("false || exit 7"), Some(7));
        assert_eq!(
            rewrites_its_exit_status("a && b || exit 1; echo x"),
            Some(1)
        );
        assert_eq!(
            rewrites_its_exit_status("false || { echo \"jq said $?\"; exit 1; }"),
            None
        );
        assert_eq!(rewrites_its_exit_status("false || echo claim:no"), None);
        assert_eq!(rewrites_its_exit_status("true || exit 0"), None);
        assert_eq!(
            rewrites_its_exit_status("boss-sor-read /api/x | grep -q y"),
            None
        );
    }

    /// THE TWO PROBES THAT SAT UNPROVEN ON `null`, verbatim off the
    /// cars' `proof_attempt.probe` (0df3af1c, run 2026-09-14T00:00:25Z on
    /// david-asus-minipc). Both read a number out of JSON with `jq -r`,
    /// both test it with `-lt`, and both carried every shape of guard
    /// that does NOT work: a `select(.build_s != null)` INSIDE the array
    /// (so `first` of an empty array is still `null`), a `${b:-9999}`
    /// default (which fills EMPTY, and `null` is four characters), and an
    /// `exit 75` in the else branch the test never reached. stderr, both:
    /// `bash: line 10: [: null: integer expression expected`.
    const THE_FLOOR_SWEEP_PROBE_THAT_FAILED_ON_NULL: &str = "b=$(boss-sor-read \"/api/jobs?kind=maintenance-cluster-converge&limit=6\" | jq -r \"[.data[] | .steps[] | select(.spec_slug==\\\"run\\\") | .metadata | select(.build_s != null)] | first | .build_s\"); echo \"build_s=$b\"; if [ \"${b:-9999}\" -lt 200 ]; then echo warm-build-kept:ok; else echo \"newest converge built in ${b}s — warm needs a sweep hour to pass without wiping the mounts, then a converge\"; exit 75; fi";

    const THE_IMAGE_BUILD_PROBE_THAT_FAILED_ON_NULL: &str = "b=$(boss-sor-read '/api/jobs?kind=maintenance-cluster-converge&limit=6' | jq -r '[.data[] | .steps[] | select(.spec_slug==\"run\") | .metadata | select(.build_s != null)] | first | \"build_s=\\(.build_s) head=\\(.build_head)\"'); echo \"$b\"; s=${b#build_s=}; s=${s%% *}; if [ \"${s:-9999}\" -lt 300 ]; then echo warm-image-build:ok; else echo \"the newest converge built in ${s}s — a cold cache fill after landing is expected once; the converge after it is the measurement (was 522s before)\"; exit 75; fi";

    /// And the two that REPLACED them by hand at 16:36Z, also verbatim
    /// off the cars' `proof_probe`: the first guards on both sides
    /// (`// empty` in jq AND `case … *[!0-9]*` in the shell), the second
    /// with `first | select(. != null)` in jq and the same `case`. A
    /// check that flags the correct shape teaches the next builder to
    /// ignore it.
    const THE_FLOOR_SWEEP_PROBE_REWRITTEN: &str = "b=$(boss-sor-read \"/api/jobs?kind=maintenance-cluster-converge&limit=60\" | jq -r \"[.data[] | .steps[] | select(.spec_slug==\\\"run\\\") | .metadata | select(.build_s != null)] | first | .build_s // empty\"); echo \"build_s=${b:-none}\"; case \"$b\" in ''|*[!0-9]*) echo \"not yet: no converge in the newest 60 packets recorded a build (every tick was unchanged)\"; exit 75;; esac; if [ \"$b\" -lt 200 ]; then echo warm-build-kept:ok; else echo \"newest converge built in ${b}s — warm needs a sweep hour to pass without wiping the mounts, then a converge\"; exit 75; fi";

    const THE_IMAGE_BUILD_PROBE_REWRITTEN: &str = "b=$(boss-sor-read '/api/jobs?kind=maintenance-cluster-converge&limit=60' | jq -r '[.data[] | .steps[] | select(.spec_slug==\"run\") | .metadata | select(.build_s != null)] | first | select(. != null) | \"build_s=\\(.build_s) head=\\(.build_head)\"'); echo \"${b:-build_s=none}\"; s=${b#build_s=}; s=${s%% *}; case \"$s\" in ''|*[!0-9]*) echo 'not yet: no converge in the newest 60 packets recorded a build (every tick was unchanged)'; exit 75;; esac; if [ \"$s\" -lt 300 ]; then echo warm-image-build:ok; else echo \"the newest converge built in ${s}s — a cold cache fill after landing is expected once; the converge after it is the measurement (was 522s before)\"; exit 75; fi";

    /// The measured instances are seen, and the variable each compares
    /// is NAMED, because the warning has to say which one to guard. The
    /// third text is the packet's own schematic of the pattern, which
    /// is what the daily recheck ran into again.
    #[test]
    fn the_probes_that_failed_on_null_are_seen_with_their_variable_named() {
        assert_eq!(
            compares_an_unguarded_number(THE_FLOOR_SWEEP_PROBE_THAT_FAILED_ON_NULL),
            Some("b"),
            "{THE_FLOOR_SWEEP_PROBE_THAT_FAILED_ON_NULL}"
        );
        assert_eq!(
            compares_an_unguarded_number(THE_IMAGE_BUILD_PROBE_THAT_FAILED_ON_NULL),
            Some("s"),
            "{THE_IMAGE_BUILD_PROBE_THAT_FAILED_ON_NULL}"
        );
        assert_eq!(
            compares_an_unguarded_number(
                "b=$(boss-sor-read /api/jobs | jq -r '.data | first | .build_s'); \
                 if [ \"$b\" -lt 200 ]; then echo claim:ok; fi"
            ),
            Some("b")
        );
    }

    /// The hand rewrites are clean — on either side of the pipe.
    #[test]
    fn the_probes_rewritten_with_a_guard_are_not_reported() {
        for probe in [
            THE_FLOOR_SWEEP_PROBE_REWRITTEN,
            THE_IMAGE_BUILD_PROBE_REWRITTEN,
            // Each guard alone is enough: the jq side …
            "b=$(boss-sor-read /api/x | jq -r '.n // empty'); [ \"$b\" -lt 200 ] && echo claim:ok",
            "b=$(boss-sor-read /api/x | jq -r 'first | select(. != null) | .n'); [ \"$b\" -lt 200 ] && echo claim:ok",
            // … or the shell side, as a glob or as a regex.
            "b=$(boss-sor-read /api/x | jq -r '.n'); case \"$b\" in ''|*[!0-9]*) echo 'not yet: no n'; exit 75;; esac; [ \"$b\" -lt 200 ] && echo claim:ok",
            "b=$(boss-sor-read /api/x | jq -r '.n'); [[ \"$b\" =~ ^[0-9]+$ ]] || { echo 'not yet: no n'; exit 75; }; [[ \"$b\" -lt 200 ]] && echo claim:ok",
        ] {
            assert_eq!(
                compares_an_unguarded_number(probe),
                None,
                "guarded: {probe}"
            );
        }
    }

    /// WHAT DOES NOT COUNT AS A GUARD, each because the failing probes
    /// HAD it. A `${b:-9999}` default fills the empty string and `jq -r`
    /// prints `null`, not nothing. A `select(.field != null)` inside the
    /// array leaves `first` of an empty array as `null`. An `exit 75` in
    /// the else branch is reached only after `[` has already errored on
    /// the string. Counting any of these would have exempted both
    /// measured probes.
    #[test]
    fn a_default_a_field_select_and_a_late_exit_75_are_not_guards() {
        for probe in [
            "b=$(boss-sor-read /api/x | jq -r '.n'); [ \"${b:-9999}\" -lt 200 ] && echo claim:ok",
            "b=$(boss-sor-read /api/x | jq -r '[.[] | select(.n != null)] | first | .n'); [ \"$b\" -lt 200 ] && echo claim:ok",
            "b=$(boss-sor-read /api/x | jq -r '.n'); if [ \"$b\" -lt 200 ]; then echo claim:ok; else echo 'not yet'; exit 75; fi",
        ] {
            assert_eq!(
                compares_an_unguarded_number(probe),
                Some("b"),
                "not a guard: {probe}"
            );
        }
    }

    /// No numeric test on a VARIABLE, no finding — whatever else the
    /// text does. A string test, a `grep -c` piped to nothing numeric, an
    /// operator mentioned in prose or in a jq filter, and a literal on
    /// both sides are all not the shape.
    #[test]
    fn a_probe_without_a_numeric_test_on_a_variable_is_not_reported() {
        for probe in [
            "boss-sor-read /api/workflows/x | grep -q claim:ok",
            "b=$(boss-sor-read /api/x | jq -r '.name'); [ \"$b\" = ready ] && echo claim:ok",
            "git show HEAD:infra/gate.sh | grep -c \"integer expression\" && echo claim:ok",
            "echo 'the -lt test is the shape'; [ 1 -lt 2 ] && echo claim:ok",
            "boss-sor-read /api/x | jq -e '.n < 200' >/dev/null && echo claim:ok",
        ] {
            assert_eq!(
                compares_an_unguarded_number(probe),
                None,
                "not the shape: {probe}"
            );
        }
    }

    /// Car 59c8ea8a's `park_probe`, VERBATIM off the gate-run (read
    /// 2026-09-26): four counts, each the last stage of a pipeline, each
    /// compared with `-ge` behind a `${x:-0}`. The pattern of the fourth
    /// carries an unbalanced `(` inside single quotes, so a reader that
    /// counts parentheses without quotes cannot find where its
    /// substitution ends.
    const THE_FINANCE_PROBE_OF_COUNTS: &str = r##"cat_=$(git show HEAD:apps/web/src/shell/nav-catalog.ts | grep -c "path: '/ux/finance'.*department: 'finance'"); page=$(git show HEAD:apps/web/src/finance/FinancePage.svelte | grep -c '<DepartmentThirds code={department} />'); app=$(git show HEAD:apps/web/src/App.svelte | grep -c 'department={ROUTE_CATALOG.finance.department'); fn=$(git show HEAD:apps/web/src/departments/department.ts | grep -c '^export function waitingAt('); if [ "${cat_:-0}" -ge 1 ] && [ "${page:-0}" -ge 1 ] && [ "${app:-0}" -ge 1 ] && [ "${fn:-0}" -ge 1 ]; then echo 'finance page mounts the finance department thirds'; exit 0; fi; echo "judged false: catalog=$cat_ page=$page app=$app waitingAt=$fn"; exit 1"##;

    /// A COUNT THE SHELL PRINTS CANNOT BE `null` (backlog 0e4e8c73). A
    /// `grep -c` or `wc -l` at the end of a pipeline reads stdin, so it
    /// prints a number even when the stage in front of it failed — and
    /// the warning on every such probe was the one a builder learns to
    /// read past. Car 59c8ea8a's probe, the two 8ac42ee5 probes (a
    /// trailing `|| true` included) and the minimal shapes are silent.
    #[test]
    fn a_variable_set_by_a_piped_count_is_not_reported() {
        for probe in [
            THE_FINANCE_PROBE_OF_COUNTS,
            REGION_PROBE,
            CLAIMS_PROBE,
            "n=$(git show HEAD:a.ts | grep -c zoom); [ \"${n:-0}\" -ge 1 ] && echo claim:ok",
            "n=$(git show HEAD:a.ts | grep -c zoom); [ \"$n\" -ge 1 ] && echo claim:ok",
            "n=$(git show HEAD:a.ts | grep -ic 'zoom|pan'); [ \"$n\" -ge 1 ] && echo claim:ok",
            "n=$(git show HEAD:a.ts | grep --count zoom || :); [ \"$n\" -ge 1 ] && echo claim:ok",
            "n=\"$(git ls-files crates | wc -l)\"\nif [ \"$n\" -lt 3 ]; then exit 1; fi; echo claim:ok",
        ] {
            assert_eq!(
                compares_an_unguarded_number(probe),
                None,
                "a count: {probe}"
            );
        }
    }

    /// WHAT IS NOT A COUNT, and still reported. A count that jq reads
    /// afterwards is jq's output again; a `grep -c` given a file of its
    /// own prints nothing when the file is missing; a variable set
    /// once by a count and once by jq is only as safe as the jq; `wc`
    /// with more than `-l` prints a name beside the number; and a
    /// `name=$name` inside an echo is not an assignment. A counted
    /// variable does not excuse an unguarded jq one beside it.
    #[test]
    fn a_count_read_again_or_given_a_file_or_reassigned_is_still_reported() {
        for (probe, var) in [
            (
                "x=$(git show HEAD:a | grep -c . | jq -r '.n'); [ \"${x:-0}\" -ge 1 ] && echo claim:ok",
                "x",
            ),
            (
                "x=$(grep -c zoom a.ts); [ \"${x:-0}\" -ge 1 ] && echo claim:ok",
                "x",
            ),
            (
                "x=$(git show HEAD:a | grep -c zoom); x=$(boss-sor-read /api/x | jq -r '.n'); [ \"$x\" -ge 1 ] && echo claim:ok",
                "x",
            ),
            (
                "x=$(git ls-files | wc -l -c); [ \"$x\" -ge 1 ] && echo claim:ok",
                "x",
            ),
            (
                "x=$(git show HEAD:a | grep -c zoom; echo more); [ \"$x\" -ge 1 ] && echo claim:ok",
                "x",
            ),
            (
                "n=$(git show HEAD:a | grep -c zoom); b=$(boss-sor-read /api/x | jq -r '.n'); \
                 [ \"$n\" -ge 1 ] && [ \"${b:-0}\" -lt 200 ] && echo claim:ok",
                "b",
            ),
            ("echo \"b=$b\"; [ \"$b\" -lt 200 ] && echo claim:ok", "b"),
        ] {
            assert_eq!(
                compares_an_unguarded_number(probe),
                Some(var),
                "not a count: {probe}"
            );
        }
    }

    /// THE PROBE THAT ANSWERED FAILED FOR A NOT-YET (c0ac92b8, car
    /// 746a1fac), and its spellings: the committer date with an offset,
    /// the author's, and the `--date=` forms that make `%cd` print the
    /// same. Each is named back so the refusal can say which token.
    #[test]
    fn a_probe_that_reads_a_git_date_with_an_offset_is_seen_by_its_token() {
        for (probe, token) in [
            (
                "since=$(git log -1 --format=%cI HEAD); \
                 last=$(boss-sor-read '/api/audit?kind=class.retired&limit=1' | jq -r '.data[0].at // empty'); \
                 [ \"$last\" \\> \"$since\" ] && echo retire:after-landing",
                "%cI",
            ),
            (
                "git log -1 --format='%ci' | grep -q 2026 && echo claim:ok",
                "%ci",
            ),
            (
                "git log -1 --format=%aI | grep -q T && echo claim:ok",
                "%aI",
            ),
            (
                "git log -1 --pretty=%ai | grep -q T && echo claim:ok",
                "%ai",
            ),
            (
                "git log -1 --date=iso-strict --format=%cd | grep -q T && echo claim:ok",
                "--date=iso",
            ),
            (
                "git log -1 --date=rfc2822 --format=%cd | grep -q 2026 && echo claim:ok",
                "--date=rfc",
            ),
        ] {
            assert_eq!(reads_git_time_with_an_offset(probe), Some(token), "{probe}");
        }
    }

    /// The rewrite the refusal names — epochs on both sides, the empty
    /// case guarded first — is clean, and so is a probe that reads no
    /// git date at all, or reads one as an integer.
    #[test]
    fn a_probe_that_compares_epochs_is_not_reported() {
        for probe in [
            "since=$BOSS_CAR_CONVERGED_AT; \
             ts=$(boss-sor-read '/api/audit?kind=class.retired&limit=1' | jq -r '.data[0].at // empty'); \
             [ -n \"$ts\" ] || { echo 'not yet: no retire recorded'; exit 75; }; \
             seen=$(date -u -d \"$ts\" +%s); \
             [ \"$seen\" -gt \"$since\" ] && echo retire:after-landing",
            "git log -1 --format=%at | grep -q . && echo claim:ok",
            "git log -1 --date=unix --format=%cd | grep -q . && echo claim:ok",
            "git show HEAD:infra/gate.sh | grep -c 'integer expression' && echo claim:ok",
            "boss-sor-read /api/yard/status | jq -e '.dock_depth == 1' >/dev/null && echo claim:ok",
        ] {
            assert_eq!(reads_git_time_with_an_offset(probe), None, "clean: {probe}");
        }
    }

    /// The override record is the same shape wherever a door writes it,
    /// so a reader looking for overridden proofs has one thing to look
    /// for.
    #[test]
    fn an_override_record_names_its_rule_and_its_reason() {
        let r = override_record(UNIDENTIFIED_RULE, "measured: the header is supplied");
        assert_eq!(r["rule"], UNIDENTIFIED_RULE);
        assert_eq!(r["reason"], "measured: the header is supplied");
    }

    /// THE STARVED CUTOFF, NAMED WHERE IT IS STILL CHEAP (backlog
    /// a92571a6). The idiom on three live cars dates the cutoff from
    /// the converged checkout's CURRENT HEAD, which advances with every
    /// train. The scan names the command and leaves the shapes beside
    /// it alone: reading a FILE at HEAD says nothing about time, and a
    /// cutoff taken from the promised variable is the fix itself.
    #[test]
    fn a_cutoff_dated_from_the_moving_head_is_named() {
        let starved = "c=$(git show HEAD:infra/cluster/dev-scratch-reclaim.sh | grep -c ls-remote); \
                       since=$(git log -1 --format=%ct HEAD); \
                       ts=$(boss-sor-read '/api/jobs?kind=x' | jq -r '.data[0].at // empty')";
        assert_eq!(
            compares_against_a_moving_head(starved),
            Some("git log -1 --format=%ct HEAD"),
            "{starved}"
        );
        for probe in [
            "git show -s --format=%ct HEAD~1 | cat",
            "git log -1 --date=unix --format=%cd HEAD",
        ] {
            assert!(compares_against_a_moving_head(probe).is_some(), "{probe}");
        }
        for clean in [
            "git show HEAD:infra/gate.sh | grep -c 'integer expression' && echo claim:ok",
            "since=$BOSS_CAR_CONVERGED_AT; git log -1 --format=%ct $BOSS_CAR_MERGE_REF",
            "boss-sor-read /api/yard/status | jq -e '.dock_depth == 1' >/dev/null",
        ] {
            assert_eq!(
                compares_against_a_moving_head(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// AND THE CORPUS DOES NOT TEACH THE SHAPE IT WARNS ABOUT. The
    /// git-date evidence every door quotes prescribed
    /// `commit=$(git log -1 --format=%ct HEAD)` as its rewrite until
    /// a92571a6 — the starved idiom, recommended in the one text a
    /// builder reads while typing a probe.
    #[test]
    fn the_quoted_rewrite_does_not_date_its_cutoff_from_head() {
        assert_eq!(
            compares_against_a_moving_head(GIT_TIME_STRING_EVIDENCE),
            None,
            "{GIT_TIME_STRING_EVIDENCE}"
        );
        assert!(
            GIT_TIME_STRING_EVIDENCE.contains(CAR_CONVERGED_AT_VAR),
            "the rewrite names the promised instant"
        );
        assert_eq!(compares_against_a_moving_head(MOVING_HEAD_EVIDENCE), None);
    }

    /// A LIMIT IS NOT A FILTER (backlog e7cf78c6, measured 2026-09-20).
    /// The shape is a page taken with `limit=` and then COUNTED
    /// client-side, with nothing ever asking whether the page was the
    /// whole list.
    #[test]
    fn a_counted_page_with_no_total_comparison_is_named() {
        for (probe, token) in [
            (
                "n=$(boss-sor-read '/api/jobs?kind=gate-run&limit=300' | jq '[.data[] | select(.metadata.flake == true)] | length'); \
                 [ \"$n\" -ge 1 ] && echo flake:seen",
                "limit=300",
            ),
            (
                "boss-sor-read \"/api/jobs?kind=ship-a-change&status=open&limit=100\" | jq '.data | length'",
                "limit=100",
            ),
            (
                "boss-sor-read '/api/stations/loading-dock/queue?limit=50' | jq -r '.data[].id' | grep -c . ",
                "limit=50",
            ),
        ] {
            assert_eq!(
                counts_a_page_it_may_not_have_read(probe),
                Some(token),
                "{probe}"
            );
        }
    }

    /// The rewrite the warning names — one body, rows judged against
    /// `.total` — is clean, and so are the two shapes beside it: a page
    /// that is never counted, and a read with no page at all.
    #[test]
    fn a_page_judged_against_its_total_is_not_reported() {
        for clean in [
            "body=$(boss-sor-read '/api/jobs?kind=gate-run&limit=300'); \
             rows=$(printf '%s' \"$body\" | jq '.data | length'); \
             total=$(printf '%s' \"$body\" | jq '.total'); \
             [ \"$rows\" -eq \"$total\" ] || { echo 'not yet: the page is not the list'; exit 75; }",
            "boss-sor-read '/api/audit?kind=class.retired&limit=1' | jq -r '.data[0].at // empty'",
            "boss-sor-read /api/yard/status | jq -e '.dock_depth == 1' >/dev/null && echo claim:ok",
            "git show HEAD:infra/gate.sh | grep -c 'integer expression' && echo claim:ok",
        ] {
            assert_eq!(
                counts_a_page_it_may_not_have_read(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// A MENTION IS NOT A DEFINITION (backlog e7cf78c6). A bare
    /// identifier counted in a source file matches the doc comment that
    /// names it, so the count is nonzero whether or not the thing was
    /// ever defined.
    #[test]
    fn a_bare_identifier_counted_in_a_source_file_is_named() {
        for (probe, pattern) in [
            (
                "c=$(git show HEAD:crates/core/boss-jobs/src/claims.rs | grep -c in_flight_claims); \
                 [ \"$c\" -ge 1 ] && echo claim:ok",
                "in_flight_claims",
            ),
            (
                "git show HEAD:crates/core/boss-jobs/src/claims.rs | grep -c \"in_flight_claims\" ",
                "in_flight_claims",
            ),
            (
                "git show HEAD:apps/web/src/it/nav.ts | grep -q navCatalog && echo claim:ok",
                "navCatalog",
            ),
        ] {
            assert_eq!(
                greps_a_name_where_a_definition_is_meant(probe),
                Some(pattern),
                "{probe}"
            );
        }
    }

    /// The rewrite the warning names — the definition quoted, keyword
    /// and all — is clean, and so is every grep beside it: a phrase, a
    /// SCREAMING_SNAKE name (a mention check is what that usually is),
    /// a path-shaped pattern, and a grep over something that is not a
    /// source file at all.
    #[test]
    fn a_quoted_definition_is_not_reported() {
        for clean in [
            "git show HEAD:crates/core/boss-jobs/src/claims.rs | grep -c 'pub fn in_flight_claims'",
            "git show HEAD:infra/gate.sh | grep -c 'integer expression' && echo claim:ok",
            "git show HEAD:infra/ops/ops-runner.sh | grep -c BOSS_JOBS_URL",
            "git show HEAD:infra/cluster/dev-scratch-reclaim.sh | grep -c ls-remote",
            "boss-sor-read /api/estate/nodes | grep -c kubectl",
        ] {
            assert_eq!(
                greps_a_name_where_a_definition_is_meant(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// AND NEITHER NEW SHAPE IS TAUGHT BY THE TEXT THAT WARNS ABOUT IT
    /// — the same check the git-date evidence carries, for the same
    /// reason: the evidence is the one text a builder reads while
    /// typing a probe.
    #[test]
    fn the_new_evidence_does_not_teach_the_shapes_it_warns_about() {
        for text in [
            TRUNCATED_PAGE_EVIDENCE,
            MENTION_NOT_DEFINITION_EVIDENCE,
            GIT_TIME_STRING_EVIDENCE,
            MOVING_HEAD_EVIDENCE,
            CAR_INSTANT_RECIPE,
        ] {
            assert_eq!(counts_a_page_it_may_not_have_read(text), None, "{text}");
            assert_eq!(
                greps_a_name_where_a_definition_is_meant(text),
                None,
                "{text}"
            );
        }
    }

    /// The window leg of car f636c71b's FIRST probe, verbatim from
    /// gate-run 6715ffbd's `park_probe` (2026-10-08): the whole of what
    /// it read of the machine gate before the same-head re-gate.
    const F636_LOG_LEG: &str = r#"bad=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --argjson cut "$cut" '
  def epoch: sub("\\.[0-9]+"; "") | fromdateiso8601;
  if (.log_error == null) and ((.log.dirty | type) == "array") then
    [ .log.dirty[] | select(.kind == "machine_gate.would_refuse")
      | select(.payload.key.user == "automation:discover-admission-source")
      | select((.at | epoch) > $cut) ] | length
  else empty end')
case ${bad:-empty} in empty|*[!0-9]*) echo 'not yet: the machine-gate window could not be read'; exit 75;; esac
if [ "$bad" -gt 0 ]; then echo "FAILED: $bad would-refuse fact(s) from the discover-admission-source verb more than an hour after this car converged, with $ran run(s) answered since"; exit 1; fi
"#;

    /// What gate-run ac6706d3 added below it on the same head: the jobs
    /// service's live tally rows, and not-yet when they cannot be read
    /// whole.
    const F636_LIVE_LEG: &str = r#"live=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --argjson cut "$cut" '
  def epoch: sub("\\.[0-9]+"; "") | fromdateiso8601;
  ([ .live[]? | select(.service == "jobs") ] | first) as $j
  | if $j == null or $j.error != null or (($j.snapshot.rows | type) != "array") or (($j.snapshot.overflow // 0) != 0) then "unreadable"
    else ([ $j.snapshot.rows[] | select(.user == "automation:discover-admission-source" and .presented == "none") | select((.last_seen | epoch) > $cut) ] | length | tostring) end')
case ${live:-empty} in unreadable|empty|*[!0-9]*) echo "not yet: the jobs service's live machine-gate tally could not be read whole (${live:-nothing})"; exit 75;; esac
if [ "$live" -gt 0 ]; then echo "FAILED: the jobs service's live tally holds $live row(s)"; exit 1; fi
echo 'DISCOVER_ADMISSION_SOURCE_PRESENTS_THE_MACHINE_TOKEN'
"#;

    /// ONE FACT PER CALLER PER PROCESS (backlog ce72aea9). The shape is a
    /// clean claim counted over the gate log's dirty facts with the live
    /// tally never read — car f636c71b's first probe, and the one-line
    /// spelling cars 3b8d02f6 and 099f8a9f recorded.
    #[test]
    fn a_caller_cleared_from_the_gate_log_alone_is_named() {
        for (probe, kind) in [
            (F636_LOG_LEG.to_string(), "machine_gate.would_refuse"),
            (
                r#"n=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --arg cut "$cut" 'if (.log_error == null) and ((.log.dirty | type) == "array") then [.log.dirty[] | select(.kind == "machine_gate.would_refuse" and .payload.service == "jobs" and .payload.key.user == "automation:estate-observer" and .at > $cut)] | length else empty end')"#.to_string(),
                "machine_gate.would_refuse",
            ),
            (
                r#"n=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --arg cut "$cut" 'if (.log_error == null) and ((.log.dirty | type) == "array") then [.log.dirty[] | select(.kind == "machine_gate.would_refuse" and .at > $cut and .payload.key.presented == "none") | .payload.key | select(.user == "automation:recovery-sheet" or .user == "automation:ci-disk-reclaim")] | length else empty end')"#.to_string(),
                "machine_gate.would_refuse",
            ),
            // Once the gate enforces, the same first sighting is `refused`.
            (
                r#"boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=24' | jq '[.log.dirty[] | select(.kind == "machine_gate.refused" and .payload.key.user == "automation:x")] | length'"#.to_string(),
                "machine_gate.refused",
            ),
        ] {
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(&probe),
                Some(kind),
                "{probe}"
            );
        }
    }

    /// THE SAME COUNT WITH NO KIND NAMED (review 4ce5ca85 B2; FN5 of
    /// review e8f13664). `log.dirty` holds only would-refuse, refusal and
    /// overflow facts, so a caller filter over it counts the once-per-key
    /// kinds without spelling one. Verbatim from the recorded probes of
    /// car 59e0d3dd (open, landing next) and car f6e406bf (recorded
    /// PROVEN by the unattended door 2026-10-10T00:01Z on this text).
    #[test]
    fn a_dirty_log_count_that_names_no_kind_is_named_too() {
        for probe in [
            r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=168')
n=$(printf '%s' "$w" | jq --argjson s "$since" '[.log.dirty[] | select(.payload.key.user == "automation:probe-admission-source-access") | select((.at | sub("\\.[0-9]+Z$"; "Z") | fromdate) > ($s + 1800))] | length')
[ "$n" -eq 0 ] || { echo "FAILED: $n tokenless reads"; exit 1; }"#,
            r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=24') || { echo 'not yet: the machine-gate window could not be read'; exit 75; }
n=$(printf '%s' "$w" | jq -r --argjson cut "$cut" 'if (.log.dirty | type) == "array" then [.log.dirty[] | select(.payload.key.route == "/api/tenant/edit-level" and .payload.key.presented == "none") | select((.at | sub("\\.[0-9]+Z$"; "Z") | fromdate) > $cut)] | length else "nolog" end' 2>/dev/null)"#,
        ] {
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(probe),
                Some(NO_KIND_NAMED),
                "{probe}"
            );
        }
    }

    /// Car 217c2d66's probe, verbatim: the log and the live rows in one
    /// jq, the live rows' overflow checked, their coverage not.
    const C217_ONE_JQ: &str = r#"read_out=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --arg cut "$cut" 'if (.log_error == null) and ((.log.dirty | type) == "array") and ((.live | type) == "array") then ([.live[] | select(.service == "jobs")] | .[0]) as $j | if $j == null or $j.error != null or (($j.snapshot.rows | type) != "array") or (($j.snapshot.overflow // 0) != 0) then empty else "\([.log.dirty[] | select(.kind == "machine_gate.would_refuse" and .payload.key.presented == "none" and .at > $cut)] | length) \([$j.snapshot.rows[] | select(.presented == "none" and .last_seen > $cut)] | length)" end else empty end')"#;

    /// THE LIVE ROWS WITHOUT THEIR COVERAGE ARE THE LOG ALONE (backlog
    /// a3b383c5, review aa1a9c75 of car 59e0d3dd). Both probes the door
    /// used to admit on reading `snapshot.rows` — f636c71b's re-gated
    /// leg and 217c2d66's one jq — check the rows' overflow and never
    /// when the tally began or whether it was recording, so a tally a
    /// train restarted after the cut reads as a clean window. Each is
    /// named, as is a read of the gate's own misses door with the same
    /// gap.
    #[test]
    fn live_rows_read_without_their_coverage_still_clear_from_the_log_alone() {
        let f636 = format!("{F636_LOG_LEG}{F636_LIVE_LEG}");
        let misses = format!(
            "{F636_LOG_LEG}live=$(boss-sor-read '/api/machine-gate/misses' | jq '[.rows[] | select(.presented == \"none\")] | length')"
        );
        for probe in [f636.as_str(), C217_ONE_JQ, misses.as_str()] {
            assert!(!reads_the_live_tally_with_its_coverage(probe), "{probe}");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(probe),
                Some("machine_gate.would_refuse"),
                "{probe}"
            );
        }
        // Each coverage field is required on its own: a probe missing
        // any ONE of them is still named.
        let whole = format!("{F636_LOG_LEG}{}", covering_live_leg());
        for field in LIVE_TALLY_COVERAGE {
            let without = whole.replace(field, ".elided");
            assert!(
                clears_a_caller_from_the_gate_log_alone(&without).is_some(),
                "{field} left out: {without}"
            );
        }
    }

    /// The live leg [`GATE_LOG_ALONE_EVIDENCE`] teaches, cut out of it —
    /// the repair every door quotes, so the repair is what is tested.
    fn covering_live_leg() -> &'static str {
        let at = GATE_LOG_ALONE_EVIDENCE
            .find("live=$(")
            .expect("the evidence carries a live leg");
        &GATE_LOG_ALONE_EVIDENCE[at..]
    }

    /// The corrected probe is clean — the log leg WITH the covering live
    /// leg the evidence teaches under it — and so is the same coverage
    /// read through the gate's own misses door.
    #[test]
    fn a_probe_that_also_reads_the_live_tally_whole_is_not_reported() {
        let corrected = format!("{F636_LOG_LEG}{}", covering_live_leg());
        let misses = format!(
            "{F636_LOG_LEG}m=$(boss-sor-read '/api/machine-gate/misses'); printf '%s' \"$m\" | jq -r --argjson cut \"$cut\" 'if .mode == \"off\" or .overflow != 0 or (.recording_since | sub(\"\\\\.[0-9]+\"; \"\") | fromdateiso8601) > $cut then \"uncovered\" else ([.rows[] | select(.presented == \"none\")] | length) end'"
        );
        for clean in [corrected.as_str(), misses.as_str()] {
            assert!(reads_the_live_tally_with_its_coverage(clean), "{clean}");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// THE LIVE ROWS ALONE ARE JUDGED TOO (backlog 002f5f31, from builder
    /// run 4a89c5cb). A probe that reads no log at all and clears a
    /// caller from the live tally's rows has the same gap as the log
    /// count it was meant to repair: a tally a train restarted after
    /// the cut is silence about the stretch before it. Before this,
    /// `log.dirty` was the predicate's first condition, so the live leg
    /// f636c71b's re-gate carried, read on its own, met no detector at
    /// any door. Each spelling is named — the window's `snapshot.rows`
    /// and the gate's own misses door — and the covered leg the
    /// evidence teaches, read on its own, is not.
    #[test]
    fn a_live_only_reading_without_its_coverage_is_named() {
        let misses = "m=$(boss-sor-read '/api/machine-gate/misses'); printf '%s' \"$m\" | jq '[.rows[] | select(.user == \"automation:x\" and .presented == \"none\")] | length'";
        for probe in [F636_LIVE_LEG, misses] {
            assert!(!probe.contains("log.dirty"), "{probe}");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(probe),
                Some(LIVE_ROWS_ALONE),
                "{probe}"
            );
        }
        assert_eq!(
            clears_a_caller_from_the_gate_log_alone(covering_live_leg()),
            None,
            "the covered live leg on its own: {}",
            covering_live_leg()
        );
        // A tally read that clears no caller is left alone: car
        // 1dff2293's bound check counts rows per presented kind against
        // the room each kind has, which a restart cannot make true; and
        // car 1c24fc63's probe only greps the source for the words.
        for clean in [
            r#"read=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=1' | jq -r 'if (.live | type) == "array" then [.live[] | select(.snapshot != null) | select(([.snapshot.rows[]? | select(.presented == "asked")] | length) > 1024)] | length else empty end')"#,
            r#"old=$(git show HEAD:crates/core/boss-jobs/src/probe.rs | grep -c 'probe.contains("snapshot.rows")')"#,
        ] {
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// `recording_since` READ IS NOT `recording_since` COMPARED (backlog
    /// 002f5f31 item 4). Every coverage field present and the start of
    /// the tally only type-checked or checked non-empty — car 217c2d66's
    /// spelling — still clears a caller from a tally that began after
    /// the cut. Compared with an ordering operator in its jq clause, or
    /// read into a variable the shell or jq then orders, it covers.
    #[test]
    fn a_recording_start_read_but_not_compared_is_not_coverage() {
        let read_only = [
            r#"live=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=2' | jq -r '([.live[]? | select(.service == "jobs")] | first) as $j | if $j == null or $j.snapshot.mode == "off" or $j.snapshot.overflow != 0 or ($j.snapshot.recording_since | type) != "string" then "uncovered" else ([$j.snapshot.rows[] | select(.user == "automation:x" and .presented == "none")] | length) end')"#,
            r#"live=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=2' | jq -r '([.live[]? | select(.service == "jobs")] | first) as $j | if $j.snapshot.mode == "off" or $j.snapshot.overflow != 0 or (($j.snapshot.recording_since // "") == "") then empty else ([$j.snapshot.rows[] | select(.presented == "none")] | length) end')"#,
        ];
        for probe in read_only {
            assert!(!reads_the_live_tally_with_its_coverage(probe), "{probe}");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(probe),
                Some(LIVE_ROWS_ALONE),
                "{probe}"
            );
        }
        let w = r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=168')
mode=$(printf '%s' "$w" | jq -r '.live[] | select(.service == "jobs") | .snapshot.mode // empty')
spill=$(printf '%s' "$w" | jq '.live[] | select(.service == "jobs") | .snapshot.overflow // 0')
"#;
        let rows = r#"bad=$(printf '%s' "$w" | jq '[.live[] | select(.service == "jobs") | .snapshot.rows[]? | select(.user == "automation:x" and .presented == "none")] | length')"#;
        // Car 59e0d3dd's spelling: read into `rec`, ordered by jq as `$r`.
        let through_jq = format!(
            "{w}rec=$(printf '%s' \"$w\" | jq -r '.live[] | select(.service == \"jobs\") | .snapshot.recording_since // empty | sub(\"\\\\.[0-9]+\"; \"\") | fromdate')\n\
             run=$(printf '%s' \"$ops\" | jq -r --argjson r \"$rec\" '[.data[] | select(.t >= $r)] | last | .id // empty')\n{rows}"
        );
        // Read into `rs`, ordered by the shell against the cut.
        let through_shell = format!(
            "{w}rs=$(printf '%s' \"$w\" | jq -r '.live[] | select(.service == \"jobs\") | .snapshot.recording_since')\n\
             if [ \"$(date -u -d \"$rs\" +%s)\" -gt \"$cut\" ]; then echo 'not yet: uncovered'; exit 75; fi\n{rows}"
        );
        // And the same read never ordered at all is still named.
        let never = format!(
            "{w}rs=$(printf '%s' \"$w\" | jq -r '.live[] | select(.service == \"jobs\") | .snapshot.recording_since')\n\
             echo \"recording since $rs\"\n{rows}"
        );
        for covered in [&through_jq, &through_shell] {
            assert!(reads_the_live_tally_with_its_coverage(covered), "{covered}");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(covered),
                None,
                "{covered}"
            );
        }
        assert_eq!(
            clears_a_caller_from_the_gate_log_alone(&never),
            Some(LIVE_ROWS_ALONE),
            "{never}"
        );
    }

    /// AN ORDERING NEAR THE START IS NOT THE START ORDERED (backlog
    /// c2e6f82e, review e63c8384 of car 0857dd38). The clause used to be
    /// cut only at line ends, quotes, commas and six jq words, so any
    /// `>` between those — a row filter on `.last_seen`, read through a
    /// pipe, a paren or a string interpolation — counted as ordering
    /// `recording_since`, and a probe that only checked the start
    /// non-empty cleared its caller: it failed OPEN. Two fixtures, each
    /// RED on the predicate it replaces. The first is car 217c2d66's own
    /// jq line, read off the car, with a `.mode` check added — measured
    /// on 0857dd38's head as covered.
    #[test]
    fn an_ordering_beside_the_recording_start_is_not_its_comparison() {
        let interpolated = r#"read_out=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --arg cut "$cut" 'def ours: (.user // "") as $u | ($u | startswith("automation:ops-runner")) or $u == "automation:read-publish-checks" or $u == "automation:publish-github-pr"; if (.log_error == null) and ((.input_errors // []) | length) == 0 and ((.log.dirty | type) == "array") and ((.live | type) == "array") then ([.live[] | select(.service == "jobs")] | .[0]) as $j | ([.log.coverage[]? | select(.service == "jobs")] | .[0]) as $c | if $j == null or $j.error != null or $j.snapshot.mode == "off" or (($j.snapshot.rows | type) != "array") or (($j.snapshot.overflow // 0) != 0) or (($j.snapshot.recording_since // "") == "") or ($c != null and $c.gap != null) then empty else "\([.log.dirty[] | select(.kind == "machine_gate.would_refuse" and (.payload.key | ours) and .payload.key.presented == "none" and .at > $cut)] | length) \([$j.snapshot.rows[] | select(ours and .presented == "none" and .last_seen > $cut)] | length) \($j.snapshot.recording_since)" end else empty end')"#;
        // The same start bound to a jq variable and never ordered, with
        // the row filter's `>` a pipe and a paren away.
        let piped = r#"live=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=2' | jq -r --argjson cut "$cut" '([.live[]? | select(.service == "jobs")] | first) as $j | if $j == null or $j.snapshot.mode == "off" or $j.snapshot.overflow != 0 then "uncovered" else $j.snapshot.recording_since as $rs | [ $j.snapshot.rows[] | select(.presented == "none") | select(.last_seen > $cut) ] | length end')"#;
        // A start turned into something that is not a time before it is
        // ordered — its length — is a non-empty check spelled with `>`.
        let measured = r#"live=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=2' | jq -r '([.live[]? | select(.service == "jobs")] | first) as $j | if $j == null or $j.snapshot.mode == "off" or $j.snapshot.overflow != 0 or ($j.snapshot.recording_since | length) > 0 then "uncovered" else ([$j.snapshot.rows[] | select(.presented == "none")] | length) end')"#;
        assert_eq!(
            clears_a_caller_from_the_gate_log_alone(interpolated),
            Some("machine_gate.would_refuse"),
            "{interpolated}"
        );
        for probe in [interpolated, piped, measured] {
            assert!(!compares_the_recording_start(probe), "{probe}");
            assert!(!reads_the_live_tally_with_its_coverage(probe), "{probe}");
            assert!(
                clears_a_caller_from_the_gate_log_alone(probe).is_some(),
                "{probe}"
            );
        }
        // The start as the operand, on either side of the ordering, and
        // through the conversions a probe spells it with, still covers.
        let ordered = [
            "($j.snapshot.recording_since | epoch) > $cut",
            "$cut < ($j.snapshot.recording_since | epoch)",
            "$j.snapshot.recording_since >= $cut",
            "(($j.snapshot.recording_since // \"\") | sub(\"\\\\.[0-9]+\"; \"\") | fromdateiso8601) <= $cut",
            "$j.snapshot.recording_since | fromdate > $cut",
        ];
        // Inside the jq program they are: a jq ordering is quoted text,
        // and a bare `>` is the shell's redirect (review 0cc4c0fa N2).
        for clause in ordered {
            let probe = format!("t=$(jq -r '{clause}')");
            assert!(compares_the_recording_start(&probe), "{probe}");
        }
    }

    /// The defining line of car 59e0d3dd's shape, reused below: the start
    /// read into `rs`, exactly as the jq hands it back.
    const START_INTO_RS: &str = r#"rs=$(printf '%s' "$w" | jq -r '.live[] | select(.service == "jobs") | .snapshot.recording_since // empty')"#;

    // Review 8e097eb9: Unicode spaces are part of a shell word, so
    // these malformed commands never compare the recording start.
    fn unicode_separated_orderings() -> Vec<String> {
        ['\u{a0}', '\u{2003}']
            .into_iter()
            .flat_map(|space| {
                [
                    format!("if [ \"$(date -u -d \"$rs\" +%s)\"{space}-gt \"$cut\" ]; then exit 75; fi"),
                    format!("if [ \"$(date -u -d \"$rs\" +%s)\" -gt{space}\"$cut\" ]; then exit 75; fi"),
                    format!("[ \"$cut\" -lt{space}\"$(date -u -d \"$rs\" +%s)\" ] && exit 75"),
                    format!("se=$(date -u -d \"$rs\" +%s) || exit 75\nif (( se{space}> cut )); then exit 75; fi"),
                    format!("ok=$(jq -n --arg r{space}\"$rs\" --argjson c \"$cut\" '($r | fromdate) > $c')"),
                ]
                .map(|command| format!("{START_INTO_RS}\n{command}"))
            })
            .collect()
    }

    // Review a8c5d106: neither a copy hop nor the other operand may
    // turn a Unicode character inside a shell word into a separator.
    fn unicode_copy_and_other_operands() -> Vec<String> {
        ['\u{a0}', '\u{2003}']
            .into_iter()
            .flat_map(|space| {
                [
                    format!("{space}x=$rs\nif [ \"$(date -u -d \"$x\" +%s)\" -gt \"$cut\" ]; then exit 75; fi"),
                    format!("x=$rs{space}\nif [ \"$(date -u -d \"$x\" +%s)\" -gt \"$cut\" ]; then exit 75; fi"),
                    format!("se=$(date -u -d \"$rs\" +%s) || exit 75\n{space}t=$se\nif (( t > cut )); then exit 75; fi"),
                    format!("se=$(date -u -d \"$rs\" +%s) || exit 75\nif (( se >{space}cut )); then exit 75; fi"),
                ]
                .map(|command| format!("{START_INTO_RS}\n{command}"))
            })
            .collect()
    }

    #[test]
    fn unicode_copy_and_other_operand_boundaries_do_not_compare_the_start() {
        let probes = unicode_copy_and_other_operands();
        let actual: Vec<_> = probes
            .iter()
            .map(|probe| compares_the_recording_start(probe))
            .collect();
        assert_eq!(actual, vec![false; probes.len()], "{probes:#?}");
    }

    #[test]
    fn unicode_copy_and_other_operand_boundaries_leave_the_public_guard_closed() {
        let live = r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=24')
bounds=$(printf '%s' "$w" | jq '.live[].snapshot | [.mode, .overflow]')
rows=$(printf '%s' "$w" | jq '[.live[].snapshot.rows[] | select(.user == "automation:x" and .presented == "none")] | length')"#;
        let probes: Vec<_> = unicode_copy_and_other_operands()
            .into_iter()
            .map(|probe| format!("{live}\n{probe}"))
            .collect();
        let actual: Vec<_> = probes
            .iter()
            .map(|probe| clears_a_caller_from_the_gate_log_alone(probe))
            .collect();
        assert_eq!(
            actual,
            vec![Some(LIVE_ROWS_ALONE); probes.len()],
            "{probes:#?}"
        );
    }

    #[test]
    fn unicode_separated_orderings_do_not_compare_the_start() {
        let probes = unicode_separated_orderings();
        let actual: Vec<_> = probes
            .iter()
            .map(|probe| compares_the_recording_start(probe))
            .collect();
        assert_eq!(actual, vec![false; probes.len()], "{probes:#?}");
    }

    #[test]
    fn a_double_test_elsewhere_does_not_change_unicode_argument_boundaries() {
        for space in ['\u{a0}', '\u{2003}'] {
            for prefix in ["[[ x == x ]];", "echo '[[ not a comparison';"] {
                let probe = format!(
                    "{START_INTO_RS}\n{prefix} if [ \"$(date -u -d \"$rs\" +%s)\"{space}-gt \"$cut\" ]; then exit 75; fi"
                );
                assert!(!compares_the_recording_start(&probe), "{probe}");
            }
        }
    }

    #[test]
    fn unicode_separated_orderings_leave_the_public_guard_closed() {
        let live = r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=24')
bounds=$(printf '%s' "$w" | jq '.live[].snapshot | [.mode, .overflow]')
rows=$(printf '%s' "$w" | jq '[.live[].snapshot.rows[] | select(.user == "automation:x" and .presented == "none")] | length')"#;
        let probes: Vec<_> = unicode_separated_orderings()
            .into_iter()
            .map(|probe| format!("{live}\n{probe}"))
            .collect();
        let actual: Vec<_> = probes
            .iter()
            .map(|probe| clears_a_caller_from_the_gate_log_alone(probe))
            .collect();
        assert_eq!(
            actual,
            vec![Some(LIVE_ROWS_ALONE); probes.len()],
            "{probes:#?}"
        );
        // Unlike test and arithmetic words, this remains a real bash
        // comparison: the Unicode space belongs to its left operand.
        for space in ['\u{a0}', '\u{2003}'] {
            let ordered =
                format!("{live}\n{START_INTO_RS}\nif [[ $rs{space}> $cut ]]; then exit 75; fi");
            assert!(compares_the_recording_start(&ordered), "{ordered}");
            assert_eq!(clears_a_caller_from_the_gate_log_alone(&ordered), None);
        }
    }

    /// Review 19d0ad2d reached a byte slice inside Unicode whitespace
    /// while merely printing the start. Such prose orders nothing.
    #[test]
    fn unicode_space_in_prose_does_not_panic_or_order_the_start() {
        for space in ['\u{a0}', '\u{2003}'] {
            let probe = format!("{START_INTO_RS}\necho not{space}yet \"$rs\"");
            assert!(!compares_the_recording_start(&probe), "{probe}");
        }
    }

    #[test]
    fn unicode_space_is_not_a_shell_argument_separator() {
        for space in ['\u{a0}', '\u{2003}'] {
            for command in [
                format!("jq{space}--arg r \"$rs\" '$r > $cut'"),
                format!("jq --arg{space}r \"$rs\" '$r > $cut'"),
            ] {
                let probe = format!("{START_INTO_RS}\nok=$({command})");
                assert!(!compares_the_recording_start(&probe), "{probe}");
            }
        }
    }

    #[test]
    fn unicode_space_in_prose_leaves_the_public_caller_guard_closed() {
        let live = r#"w=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=24')
bounds=$(printf '%s' "$w" | jq '.live[].snapshot | [.mode, .overflow]')
rows=$(printf '%s' "$w" | jq '[.live[].snapshot.rows[] | select(.user == "automation:x" and .presented == "none")] | length')"#;
        for space in ['\u{a0}', '\u{2003}'] {
            let probe = format!("{live}\n{START_INTO_RS}\necho \"tally{space}start:\" \"$rs\"");
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(&probe),
                Some(LIVE_ROWS_ALONE),
                "{probe}"
            );
            let ordered = format!(
                "{probe}\nif [ \"$(date -u -d \"$rs\" +%s)\" -gt \"$cut\" ]; then exit 75; fi"
            );
            assert_eq!(clears_a_caller_from_the_gate_log_alone(&ordered), None);
        }
    }

    /// A VARIABLE NAMED ON A LINE THAT ORDERS SOMETHING IS NOT THE
    /// VARIABLE ORDERED (backlog 845463ea, from run 4055c38a). The
    /// shell-variable half counted any later line that named the variable
    /// and held ` -gt `, `--arg ` and the rest ANYWHERE — so handing the
    /// start to jq as `$r` and ordering only `.last_seen` against the cut
    /// read as ordering the start, and a probe that never compared it
    /// cleared its caller: the open direction c2e6f82e closed for the jq
    /// half. Each fixture is RED on the predicate it replaces.
    #[test]
    fn a_shell_variable_is_ordered_only_as_the_operand() {
        let unordered = [
            // The packet's own shape: `$r` passed, never ordered.
            format!(
                "{START_INTO_RS}\nbad=$(printf '%s' \"$w\" | jq --arg r \"$rs\" '[.live[].snapshot.rows[] | select(.presented == \"none\" and .last_seen > $cut)] | length')"
            ),
            // Passed, then only measured: `$r | length` is not the start.
            format!("{START_INTO_RS}\nn=$(jq -n --arg r \"$rs\" '$r | length > 0')"),
            // Checked non-empty, with an ordering of something else beside it.
            format!(
                "{START_INTO_RS}\nif [ -n \"$rs\" ] && [ \"$n\" -gt \"$cut\" ]; then echo ok; fi"
            ),
            // Ordered against the bottom of its type: a non-empty check.
            format!(
                "{START_INTO_RS}\nif [ \"$(date -u -d \"$rs\" +%s)\" -gt 0 ]; then echo ok; fi"
            ),
            // Prose and comments, which order nothing.
            format!("{START_INTO_RS}\necho \"the start $rs -gt the cut\""),
            format!("{START_INTO_RS}\n# compare $rs -gt $cut before trusting the rows"),
            // A `>` outside every quote is the shell's redirect.
            format!("{START_INTO_RS}\nprintf '%s' $rs > /dev/null"),
            // The jq turned the start into something else before the
            // variable got it.
            r#"rs=$(printf '%s' "$w" | jq -r '.live[0].snapshot.recording_since | length')
if [ "$rs" -gt "$cut" ]; then echo ok; fi"#
                .to_string(),
        ];
        for probe in &unordered {
            assert!(!compares_the_recording_start(probe), "{probe}");
        }
        let ordered = [
            // The variable as the test's operand, through `date`, both sides.
            format!(
                "{START_INTO_RS}\nif [ \"$(date -u -d \"$rs\" +%s)\" -gt \"$cut\" ]; then exit 75; fi"
            ),
            format!("{START_INTO_RS}\n[ \"$cut\" -lt \"$(date -u -d \"$rs\" +%s)\" ] && exit 75"),
            // Through a variable of its own, compared arithmetically.
            format!(
                "{START_INTO_RS}\nse=$(date -u -d \"$rs\" +%s) || exit 75\nif (( se > cut )); then exit 75; fi"
            ),
            format!("{START_INTO_RS}\nif [[ $rs > $cut_iso ]]; then exit 75; fi"),
            // Handed to jq, whose `$name` is then the ordered operand.
            format!(
                "{START_INTO_RS}\nok=$(jq -n --arg r \"$rs\" --argjson c \"$cut\" '($r | fromdate) > $c')"
            ),
            format!(
                "{START_INTO_RS}\nok=$(jq -n --arg r \"$rs\" --argjson c \"$cut\" '\n  $c < ($r | fromdate)')"
            ),
            // A comment's apostrophe quotes nothing after it.
            format!(
                "# the tally's start, against the cut\n{START_INTO_RS}\nok=$(jq -n --arg r \"$rs\" --argjson c \"$cut\" '($r | fromdate) > $c')"
            ),
        ];
        for probe in &ordered {
            assert!(compares_the_recording_start(probe), "{probe}");
        }
    }

    /// WHAT THE JQ HALF STILL READ WRONG (review 0cc4c0fa of car
    /// 1e80ac97). N1 and N2 failed open: a redirect (`>&2`, `> file`)
    /// after an unquoted read, and a non-empty check spelled as an
    /// ordering against `""`, `0` or `null`. N3 failed closed: an indexed
    /// path, a trailing `?`, a slice and `rtrimstr` ended the operand.
    #[test]
    fn a_redirect_or_a_bottom_is_not_an_ordering_and_an_index_is_a_path() {
        let unordered = [
            "jq -r .live[0].snapshot.recording_since >&2",
            "jq -r .live[0].snapshot.recording_since > \"$out\"",
            "x=$(jq -r '($j.snapshot.recording_since // \"\") > \"\"')",
            "x=$(jq -r '($j.snapshot.recording_since | tostring) > \"\"')",
            "x=$(jq -r '($j.snapshot.recording_since // 0) > 0')",
            "x=$(jq -r 'null < $j.snapshot.recording_since')",
        ];
        for probe in unordered {
            assert!(!compares_the_recording_start(probe), "{probe}");
        }
        let ordered = [
            "x=$(jq -r '(.live[0].snapshot.recording_since | epoch) > $cut')",
            "x=$(jq -r '(.live[]?.snapshot.recording_since? | rtrimstr(\"Z\") | strptime(\"%Y-%m-%dT%H:%M:%S\") | mktime) > $cut')",
            "x=$(jq -r '(.live[0].snapshot.recording_since[0:19] | strptime(\"%Y-%m-%dT%H:%M:%S\") | mktime) > $cut')",
        ];
        for probe in ordered {
            assert!(compares_the_recording_start(probe), "{probe}");
        }
    }

    /// THE DOORS SAY WHAT WAS READ (backlog 002f5f31 item 2). They said
    /// the probe "never reads the live tally's `snapshot.rows`", which
    /// is false of a probe that read the rows without their coverage —
    /// 217c2d66's shape. One wording, said by all three doors: the log
    /// count names what the rows needed beside them, and the live-only
    /// reading names no log it never read.
    #[test]
    fn the_reading_a_door_names_is_true_of_both_shapes() {
        let log = gate_log_alone_reading("machine_gate.would_refuse");
        assert!(log.contains("`machine_gate.would_refuse`"), "{log}");
        assert!(log.contains(".log.dirty"), "{log}");
        assert!(log.contains("`.live[].snapshot.rows`"), "{log}");
        assert!(
            log.contains("`.live[].snapshot.rows` together with what says that tally watched"),
            "{log}"
        );
        let live = gate_log_alone_reading(LIVE_ROWS_ALONE);
        assert!(!live.contains(".log.dirty"), "{live}");
        for field in LIVE_TALLY_COVERAGE {
            assert!(log.contains(field) && live.contains(field), "{field}");
        }
        assert_ne!(
            gate_log_alone_heading("machine_gate.would_refuse"),
            gate_log_alone_heading(LIVE_ROWS_ALONE)
        );
        assert_eq!(
            gate_log_alone_heading(NO_KIND_NAMED),
            "CLEARS A CALLER FROM THE GATE LOG ALONE"
        );
    }

    /// And a window read for ANOTHER purpose is left alone: the roster
    /// generation (car 35baf5b0), the actor-role watch (22e6e8de), the
    /// `asked` facts with no miss kind named, a schema grep for the kind
    /// that never opens the window (6e022f85), and a probe that names
    /// the kind in a sentence it prints.
    #[test]
    fn a_gate_window_read_for_another_purpose_is_not_reported() {
        for clean in [
            r#"got=$(boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=1' | jq -r 'if type != "object" or .gate != "machine-gate" then "unread" elif (.roster_generations | type) != "array" then "absent" else "one" end')"#,
            r#"window=$(boss-sor-read '/api/events/gate-window?gate=actor-role&hours=72'); printf '%s' "$window" | jq -r '([(.log.coverage // [])[] | select(.service == "jobs")] | first) as $c | [(.observation.facts.Ok // [])[] | select(.kind == "actor_role.recording_began")] | length'"#,
            r#"boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=2' | jq '[.log.dirty[] | select(.kind == "machine_gate.asked")] | length'"#,
            r#"git show HEAD:infra/postgres/schema/20261001141502-a-would-refuse-is-a-fact-on-the-log.sql | grep -q "'machine_gate.would_refuse'" || exit 1"#,
            r#"boss-sor-read '/api/events/gate-window?gate=machine-gate&hours=1' | jq -r '.clean_since // empty'; echo 'no machine_gate.would_refuse is read here'"#,
        ] {
            assert_eq!(
                clears_a_caller_from_the_gate_log_alone(clean),
                None,
                "clean: {clean}"
            );
        }
    }

    /// The evidence names the repair and is not itself the shape, and it
    /// trips neither of the two count checks a builder would read beside
    /// it.
    #[test]
    fn the_gate_log_evidence_does_not_teach_the_shape_it_warns_about() {
        // The probe it teaches, from its first line: the prose before it
        // is not shell, and its apostrophes ("caller's") would open
        // quotes no shell would see (backlog 845463ea).
        let taught = GATE_LOG_ALONE_EVIDENCE
            .find("live=$(")
            .map(|at| &GATE_LOG_ALONE_EVIDENCE[at..]);
        assert!(taught.is_some());
        assert_eq!(
            taught.and_then(clears_a_caller_from_the_gate_log_alone),
            None
        );
        assert!(GATE_LOG_ALONE_EVIDENCE.contains("snapshot.rows"));
        assert_eq!(
            counts_a_page_it_may_not_have_read(GATE_LOG_ALONE_EVIDENCE),
            None
        );
        assert_eq!(compares_an_unguarded_number(GATE_LOG_ALONE_EVIDENCE), None);
    }

    /// The two recorded probes backlog 8ac42ee5 measured, VERBATIM from
    /// their cars' `proof_probe` — trimmed only of the lines that do not
    /// read the file in question.
    const REGION_PROBE: &str = "set -u
d=apps/web/src/it/yard
n=$(git show HEAD:$d/RegionMap.svelte | grep -c region-canvas || true)
if [ \"$n\" -lt 1 ]; then echo \"not yet: this car has not converged here\"; exit 75; fi
c=$(git show HEAD:$d/region-contents.ts | grep -c \"zoomBoxOf\\|lerpBox\\|easeInOut\\|viewBoxText\" || true)
if [ \"$c\" -ne 0 ]; then echo \"not yet: the camera is still in the tree\"; exit 75; fi
echo \"A REGION IS ITS OWN MAP: RegionMap draws on region-canvas and the camera is gone\"";

    const CLAIMS_PROBE: &str = "set -u
d=apps/web/src
b=$(git show HEAD:$d/marketing/claims.ts | grep -c \"api/tenant\" || true)
if [ \"${b:-0}\" -ne 0 ]; then echo \"not yet: the unrouted endpoint is still in the registry\"; exit 75; fi
echo \"THE SITE CLAIMS ARE MARKED AND CHECKED\"";

    /// The files as origin/main held them on 2026-09-23: the camera and
    /// the unrouted endpoint are gone from the CODE, and each survives
    /// only in the comment that records its absence.
    fn tree(path: &str) -> Option<String> {
        match path {
            "apps/web/src/it/yard/RegionMap.svelte" => {
                Some("<svg class=\"region-canvas\" viewBox={box}>\n".into())
            }
            "apps/web/src/it/yard/region-contents.ts" => Some(
                "import { layout } from './layout';\n\
                 // The camera is gone. It used to animate the viewBox from the\n\
                 // whole world into a territory's rect — zoomBoxOf, lerpBox, easeInOut,\n\
                 // viewBoxText, WORLD_BOX, ZOOM_MS — and everything drawn got larger in\n\
                 export function regionContents() { return layout(); }\n"
                    .into(),
            ),
            "apps/web/src/marketing/claims.ts" => Some(
                "export const CLAIMS = [{\n\
                 \x20   id: 'tenant.name',\n\
                 \x20   // NOT the instance's own `/api/tenant/manifest` — that answers\n\
                 \x20   reads: 'text',\n\
                 }];\n"
                    .into(),
            ),
            _ => None,
        }
    }

    /// AN ABSENCE PROBE DEFEATED BY THE COMMENT DOCUMENTING THE ABSENCE
    /// (backlog 8ac42ee5). Both measured probes are named, with the
    /// file (its `$d` resolved) and the comment lines that answered.
    #[test]
    fn a_grep_answered_only_by_a_comment_is_named_with_its_lines() {
        let region = a_grep_only_prose_answers(REGION_PROBE, tree)
            .expect("the region probe's camera grep is answered only by a comment");
        assert_eq!(region.path, "apps/web/src/it/yard/region-contents.ts");
        assert_eq!(
            region.pattern,
            "zoomBoxOf\\|lerpBox\\|easeInOut\\|viewBoxText"
        );
        assert_eq!(
            region.lines.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            vec![3, 4],
            "{region:?}"
        );

        let claims = a_grep_only_prose_answers(CLAIMS_PROBE, tree)
            .expect("the claims probe's endpoint grep is answered only by a comment");
        assert_eq!(claims.path, "apps/web/src/marketing/claims.ts");
        assert_eq!(claims.pattern, "api/tenant");
        assert_eq!(claims.lines.len(), 1, "{claims:?}");
        assert!(claims.lines[0].1.starts_with("// NOT"), "{claims:?}");
    }

    /// A match in CODE silences it, and so does no match at all: the
    /// first is a real not-yet (or a real presence), the second is the
    /// absence the probe asked for. A trailing comment is prose, a URL's
    /// `//` is not, and a Rust attribute's `#[` is code.
    #[test]
    fn a_grep_with_any_code_match_or_no_match_is_not_named() {
        let probe = "c=$(git show HEAD:src/a.ts | grep -c zoomBoxOf)";
        for (file, named) in [
            (
                "export function zoomBoxOf() {}\n// zoomBoxOf is going\n",
                false,
            ),
            ("export function other() {}\n", false),
            ("const u = 'https://x/zoomBoxOf';\n", false),
            ("layout(); // zoomBoxOf went here\n", true),
            ("# zoomBoxOf retired\n", true),
            ("#[zoomBoxOf]\nfn a() {}\n", false),
            ("<!-- zoomBoxOf retired -->\n", true),
            (" * zoomBoxOf retired\n", true),
        ] {
            let found = a_grep_only_prose_answers(probe, |_| Some(file.to_string()));
            assert_eq!(found.is_some(), named, "{file:?} -> {found:?}");
        }
    }

    /// IN MARKDOWN A HEADING IS CONTENT (backlog a8a58999), and so is a
    /// list item or a `#` in a sentence. Its one comment is `<!--`. The
    /// same lines in any other file are read as before.
    #[test]
    fn a_markdown_heading_is_not_a_comment() {
        for (line, in_markdown) in [
            ("## zoomBoxOf\n", false),
            ("* zoomBoxOf is an item\n", false),
            ("issue # zoomBoxOf\n", false),
            ("  <!-- zoomBoxOf retired -->\n", true),
        ] {
            for (path, named) in [("docs/a.md", in_markdown), ("docs/a.sh", true)] {
                let probe = format!("git show HEAD:{path} | grep -c zoomBoxOf");
                let found = a_grep_only_prose_answers(&probe, |_| Some(line.to_string()));
                assert_eq!(found.is_some(), named, "{path} {line:?} -> {found:?}");
            }
        }
    }

    /// What it cannot judge honestly it leaves alone: an unreadable file,
    /// an unresolvable path, an inverted grep, a regex, and a grep over
    /// something that is not a file read.
    #[test]
    fn a_grep_it_cannot_judge_is_left_alone() {
        let comment = |_: &str| Some("// zoomBoxOf retired\n".to_string());
        for probe in [
            "git show HEAD:$UNSET/a.ts | grep -c zoomBoxOf",
            "git show HEAD:a.ts | grep -vc zoomBoxOf",
            "git show HEAD:a.ts | grep -c 'zoom.*Of'",
            "boss-sor-read /api/jobs | grep -c zoomBoxOf",
        ] {
            assert_eq!(a_grep_only_prose_answers(probe, comment), None, "{probe}");
        }
        assert_eq!(
            a_grep_only_prose_answers("git show HEAD:a.ts | grep -c zoomBoxOf", |_| None),
            None,
            "an unreadable file is not a finding"
        );
        // And the case-folding and -E spellings are read, not skipped.
        assert!(
            a_grep_only_prose_answers("git show HEAD:a.ts | grep -ci ZOOMBOXOF", comment).is_some()
        );
        assert!(
            a_grep_only_prose_answers("git show HEAD:a.ts | grep -Ec 'lerpBox|zoomBoxOf'", comment)
                .is_some()
        );
    }

    /// Car 72d7bc98's recorded probe, VERBATIM (parked 2026-09-23 on
    /// fix/boss-gate-help-names-every-item-answer). Its first grep reads
    /// two sentences of `boss gate --help` out of boss-cli's main.rs.
    const CLAP_HELP_PROBE: &str = r#"m=$(git show HEAD:crates/orchestrators/boss-cli/src/main.rs | grep -c -e '--park-no-item / --park-design (a car says' -e '--park-design is REQUIRED with any --park-')
t=$(git show HEAD:crates/core/boss-testing/tests/builder_rules_carry_the_item_answer_choice.rs | grep -c 'fn gate_help_names_every_item_answer_wherever_it_states_the_choice()')
case ${m:-empty}${t:-empty} in 21) echo 'gate help names all four item answers, pinned'; exit 0;; esac
echo "not yet: help lines $m, pin $t"
exit 75"#;

    /// The Gate variant as that car left it: lines 170-231 of
    /// crates/orchestrators/boss-cli/src/main.rs on its branch, verbatim,
    /// inside the `#[derive(Subcommand)]` enum that holds them.
    const CLAP_GATE_VARIANT: &str = r##"#[derive(Subcommand)]
enum Commands {
    /// Launch a gate for a branch — files or reuses the gate-run
    /// packet, renders the runner Job, and creates it.
    ///
    /// Replaces the seven-step by-hand sequence recorded in 51ca3405.
    /// Gates run in PARALLEL: every workspace is a per-run emptyDir
    /// seeded from a warm target, so verdicts are independent by
    /// construction. At the concurrency bound (the gates station's bays,
    /// the sum of its gate_hosts) `--wait` QUEUES — the gate-run takes a place in line
    /// and launches when a slot frees, oldest first, so one call
    /// replaces a hand-rolled retry loop. Without `--wait` the bound
    /// refuses, naming the running gates and filing nothing.
    Gate {
        /// Branch to gate.
        branch: String,
        /// Gate mode: "auto" (or "--auto"), or "-p `<crate>`". Empty = full.
        ///
        /// Checked before the cluster is touched — an unknown mode is a
        /// refusal here, not a red gate forty minutes from now.
        #[arg(long)]
        mode: Option<String>,
        /// Runner manifest. Defaults to infra/gate-runner/gate-runner.yaml.
        #[arg(long)]
        manifest: Option<std::path::PathBuf>,
        /// Kubernetes namespace holding the gate Jobs.
        #[arg(long, default_value = "boss-dev")]
        namespace: String,
        /// Poll the gate-run packet until it reports a verdict.
        #[arg(long)]
        wait: bool,
        /// Show what would happen without filing or creating anything.
        #[arg(long)]
        dry_run: bool,
        /// Auto-park on green: what the change does (first sentence =
        /// title). Stamped onto the gate-run so the dispatcher files the
        /// car when the gate goes green — no hand-park. Requires the
        /// other three --park-* below (a car needs a full receipt) and
        /// ONE of --park-backlog-item / --park-partial-item /
        /// --park-no-item / --park-design (a car says which item it
        /// fixes).
        #[arg(long)]
        park_summary: Option<String>,
        /// Auto-park: what the change deliberately leaves out.
        #[arg(long)]
        park_excludes: Option<String>,
        /// Auto-park: what was run, and what it proves.
        #[arg(long)]
        park_test: Option<String>,
        /// Auto-park: what was observed working beyond the gate.
        #[arg(long)]
        park_verified: Option<String>,
        /// Auto-park: the backlog item this change answers. This car IS
        /// that item's build, so the arrival rule routes its triage and
        /// COMPLETES its build when the car lands — which closes it.
        ///
        /// One of this, --park-partial-item, --park-no-item or
        /// --park-design is REQUIRED with any --park-* flag. Measured
        /// 2026-09-10 (e1325456): 13 of 19 open cars named no item, so
        /// their items stayed open after the fix was live and an
        /// operator closed them by hand with a worse record than the
        /// car's own arrival.
        #[arg(long)]
        park_backlog_item: Option<String>,
    },
}
"##;

    /// A CLAP DOC COMMENT IS THE `--help` TEXT, NOT PROSE (backlog
    /// ab918f00). Both sentences the probe greps are `///` lines on
    /// `#[arg]` fields, which clap renders as the binary's help, so the
    /// probe checks shipped behaviour — and the gate warned that it was
    /// answered only by a comment.
    #[test]
    fn a_grep_answered_by_clap_help_text_is_not_named() {
        let tree = |path: &str| {
            (path == "crates/orchestrators/boss-cli/src/main.rs")
                .then(|| CLAP_GATE_VARIANT.to_string())
        };
        assert_eq!(a_grep_only_prose_answers(CLAP_HELP_PROBE, tree), None);
    }

    /// And ONLY clap's: a `///` inside the body of a clap-derived item —
    /// a field or a variant, with an attribute or without one — is
    /// rendered; a `///` anywhere else, a plain `//` inside the item, and
    /// the doc above a `Subcommand` enum (never rendered) stay prose.
    #[test]
    fn a_doc_comment_outside_a_clap_item_body_is_still_prose() {
        let probe = "git show HEAD:src/main.rs | grep -c zoomBoxOf";
        for (file, named) in [
            (
                "#[derive(Parser)]\nstruct Cli {\n    /// zoomBoxOf here\n    ip: String,\n}\n",
                false,
            ),
            (
                "#[derive(Debug, clap::Subcommand)]\nenum C {\n    /// zoomBoxOf here\n    Reach { ip: String },\n}\n",
                false,
            ),
            (
                "#[derive(\n    Debug,\n    Args,\n)]\nstruct A {\n    /// zoomBoxOf here\n    #[arg(long)]\n    ip: String,\n}\n",
                false,
            ),
            (
                "#[derive(Parser)]\nstruct Cli {\n    #[arg(default_value = \"}\")]\n    /// zoomBoxOf here\n    ip: String,\n}\n",
                false,
            ),
            ("/// zoomBoxOf retired\npub fn a() {}\n", true),
            (
                "#[derive(Debug, Clone)]\nstruct S {\n    /// zoomBoxOf retired\n    a: u8,\n}\n",
                true,
            ),
            (
                "#[derive(Parser)]\nstruct Cli {\n    // zoomBoxOf retired\n    ip: String,\n}\n",
                true,
            ),
            (
                "/// zoomBoxOf retired\n#[derive(Subcommand)]\nenum C {\n    Doctor,\n}\n",
                true,
            ),
            (
                "#[derive(Parser)]\nstruct Cli {\n    ip: String,\n}\n/// zoomBoxOf retired\nfn b() {}\n",
                true,
            ),
            (
                "#[derive(Args)]\nstruct U;\n/// zoomBoxOf retired\nfn c() {}\n",
                true,
            ),
        ] {
            let found = a_grep_only_prose_answers(probe, |_| Some(file.to_string()));
            assert_eq!(found.is_some(), named, "{file:?} -> {found:?}");
        }
    }

    /// A PROBE THAT PINS BYTES (backlog 2770eba8). The three spellings
    /// are the recorded probes of cars 47a035e5 (`rev-parse "$ref:<path>"`
    /// against a literal blob id, and `sha256sum` against a literal
    /// digest), a992926a (`rev-parse "HEAD:$path"` inside a helper) and
    /// 1ef711ce (`git hash-object` over a `git show` body), each cut to
    /// the lines that carry the shape.
    #[test]
    fn a_probe_that_pins_a_blob_id_or_a_digest_is_named() {
        let named = [
            (
                r#"blob=$(git rev-parse "$ref:crates/core/boss-testing/tests/admission_reader_identity_sh.rs") || { echo "not yet: absent"; exit 75; }
[ "$blob" = "1383df753778f96d04a1bde6fec53f1abbb01455" ] || { echo "not yet: differs"; exit 75; }"#,
                "git rev-parse <ref>:<path>",
            ),
            (
                r#"check() { actual=$(git rev-parse "HEAD:$path" 2>/dev/null) || exit 75; [ "$actual" = "$2" ] || exit 75; }
check crates/core/boss-testing/tests/a_declared_broker_secret_is_created_empty.rs a436a7f257e9a27c636a35621bcad9dd1038954f"#,
                "git rev-parse <ref>:<path>",
            ),
            (
                r#"git show "$commit:$path" > "$body"
actual=$(git hash-object "$body")
[[ "$actual" != 77827214558ab0e8bb2bdc3cdd1e3e56f9a1f5d1 ]] && exit 75"#,
                "git hash-object",
            ),
            (
                r#"[ "$(sha256sum 'infra/estate/ops-credentials.sh' | cut -c1-64)" = 9f2c1b0e4d5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c ] || exit 75"#,
                "sha256sum",
            ),
        ];
        for (probe, token) in named {
            assert_eq!(pins_file_bytes(probe), Some(token), "{probe}");
        }
    }

    /// The original probes of three cars on train 898 read blob ids
    /// with ls-tree. Two legitimate shared-file edits changed each
    /// other's pins when they rode the same train (backlog a970a710).
    #[test]
    fn a_probe_that_pins_a_blob_from_git_plumbing_is_named() {
        let recorded = [
            include_str!("../tests/fixtures/file-byte-pins/56645f27.txt"),
            include_str!("../tests/fixtures/file-byte-pins/42f69399.txt"),
            include_str!("../tests/fixtures/file-byte-pins/f7cce2de.txt"),
        ];
        assert_eq!(recorded.map(pins_file_bytes), [Some("git ls-tree"); 3]);

        let cat_file = r#"git cat-file --batch-check='%(objectname)' < objects | grep '^9f2c1b0e4d5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c$'"#;
        assert_eq!(pins_file_bytes(cat_file), Some("git cat-file"));
        let substitution = r#"actual="$(git cat-file --batch-check='%(objectname)' < objects)"; test "$actual" = 1383df753778f96d04a1bde6fec53f1abbb01455"#;
        assert_eq!(pins_file_bytes(substitution), Some("git cat-file"));
        let mixed = format!("{cat_file}; git ls-tree HEAD -- path");
        assert_eq!(pins_file_bytes(&mixed), Some("git cat-file"));
        let mixed = format!("git cat-file -e HEAD:path; git ls-tree HEAD -- path; {cat_file}");
        assert_eq!(pins_file_bytes(&mixed), Some("git ls-tree"));

        for option in [
            "--batch",
            "--batch-check",
            "--batch-command",
            "--batch-check='%(objecttype) %(objectname)'",
        ] {
            let probe = format!(
                "git cat-file {option} < objects | grep '1383df753778f96d04a1bde6fec53f1abbb01455'"
            );
            assert_eq!(pins_file_bytes(&probe), Some("git cat-file"), "{probe}");
        }
    }

    /// And the shapes that share its tools without pinning anything stay
    /// quiet: a digest the probe computes of its OWN fixture and checks
    /// against the verb's output (car c6e882c7 — no literal), a commit
    /// resolved through `${1:-HEAD}` (the colon is the shell's), an
    /// existence check, and a literal commit id read with no hashing.
    #[test]
    fn a_probe_that_hashes_without_pinning_is_not_named() {
        let quiet = [
            include_str!("../tests/fixtures/file-byte-pins/26d434e7.txt"),
            r#"sha=$(sha256sum "$c/second-stack.sql" | cut -c1-64); case "$out" in *"sha256 $sha"*) ;; *) exit 1;; esac"#,
            r#"commit=$(git rev-parse --verify "${1:-HEAD}^{commit}") || exit 75; git merge-base --is-ancestor 777524920b4a3f3c1e3d0a5c5b5e1f2a3b4c5d6e "$commit""#,
            r#"git cat-file -e HEAD:infra/dev/probe-rehearsal/boss-sor-read || exit 75; echo ok"#,
            r#"git ls-tree HEAD -- infra/dev | wc -l"#,
            r#"echo 'git ls-tree' 1383df753778f96d04a1bde6fec53f1abbb01455"#,
            r#"git show HEAD:crates/core/boss-jobs/src/probe.rs | grep -c '^pub fn pins_file_bytes('"#,
        ];
        for probe in quiet {
            assert_eq!(pins_file_bytes(probe), None, "{probe}");
        }
        for args in [
            "-e HEAD:path",
            "-t HEAD:path",
            "-s HEAD:path",
            "-p HEAD:path",
            "blob HEAD:path",
            "--batch-check='%(objecttype) %(objectsize)' < objects",
            "--batch-check= < objects",
            "-p HEAD:path # --batch-check",
        ] {
            let probe =
                format!("git cat-file {args} | grep '1383df753778f96d04a1bde6fec53f1abbb01455'");
            assert_eq!(pins_file_bytes(&probe), None, "{probe}");
        }
        assert_eq!(pins_file_bytes(PINNED_BYTES_EVIDENCE), None);
    }

    /// THE HAND PROOF A REFUSAL NAMES IS ONE THE HAND DOOR TAKES (review
    /// 446039a0 F1): `boss prove <car> --probe` with no `--verified` is
    /// refused by `boss prove` itself, so a refusal that printed it sent
    /// its reader to a second refusal. The parse is pinned at the CLI,
    /// which owns the flags; this holds the words every door prints.
    #[test]
    fn the_hand_proof_names_every_flag_the_hand_door_requires() {
        let by_hand = hand_proof_command("c0ffee12");
        for flag in [
            "boss prove c0ffee12 ",
            "--probe '",
            "--expect '",
            "--verified '",
        ] {
            assert!(by_hand.contains(flag), "{flag} missing: {by_hand}");
        }
        assert_eq!(
            from_car_command("c0ffee12"),
            "boss prove c0ffee12 --from-car"
        );
    }
}
