//! Every `boss …` command line the CLI prints is one its own parser takes
//! (backlog 3aef1fbb).
//!
//! The stale-tree refusal told its reader to pass `--dry` where the flag is
//! `--dry-run`, and the test beside it asserted the text contained `--dry`,
//! which either spelling does. Review c4517e3d (B1) found the same spelling
//! in the qualification's own texts, and review 7fb6193c a printed `boss car
//! unland` without the flag the verb requires: three printed repairs nobody
//! had handed to the parser. So this reads the source as Rust, takes each
//! string literal a build without tests compiles, and hands every command
//! line in it to the real clap tree.
//!
//! WHAT IT READS. The modules `main.rs` declares, and those of the three
//! linked crates whose refusals it prints ([`ROOTS`]), followed by `mod` as
//! rustc follows them, less every `#[cfg(test)]` and `#[test]` item; and
//! every help text of the clap tree. Not read: a command assembled word by
//! word at run time, a file the binary prints (a document, a workflow row),
//! and a verb in a sentence that the tree does not have, which in prose is
//! any word after the system's name (in backticks it is refused).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use clap::error::ErrorKind;
use clap::{ArgAction, Command, CommandFactory, Parser};
use proc_macro2::{Delimiter, TokenStream, TokenTree};

/// A placeholder the reader fills (`<car>`), and one `format!` does (`{id}`).
const READER: char = '\u{1}';
const FORMAT: char = '\u{2}';

/// What a placeholder is filled with, in turn: a command line is taken when
/// any one of these satisfies the types behind its placeholders.
const FILLS: [&str; 4] = [
    "x",
    "1",
    "2026-12-01",
    "00000000-0000-0000-0000-000000000000",
];

// ── the source's own string literals ────────────────────────────────────

/// One printed text: where it was read, and its words.
struct Text {
    at: String,
    words: String,
}

#[derive(Default)]
struct Source {
    files: BTreeSet<PathBuf>,
    texts: Vec<Text>,
}

/// Does this attribute keep its item out of a build without tests?
fn test_only(attribute: &TokenStream) -> bool {
    let said: String = attribute
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    ["cfg(test)", "cfg(all(test", "tokio::test("]
        .iter()
        .any(|start| said.starts_with(start))
        || ["test", "tokio::test"].contains(&said.as_str())
}

impl Source {
    /// Read `file`, whose own child modules live in `children`.
    fn read(&mut self, file: &Path, children: &Path) {
        assert!(self.files.insert(file.to_path_buf()), "{file:?} read twice");
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file:?}: {e}"));
        let tokens: TokenStream = text.parse().unwrap_or_else(|e| panic!("{file:?}: {e}"));
        self.walk(tokens, file, children);
    }

    fn walk(&mut self, tokens: TokenStream, file: &Path, children: &Path) {
        let all: Vec<TokenTree> = tokens.into_iter().collect();
        let mut at = 0;
        let mut path: Option<String> = None;
        while at < all.len() {
            match &all[at] {
                // An attribute: a doc comment is one, and prints nothing
                // here (the clap tree's help is read from the tree).
                TokenTree::Punct(p) if p.as_char() == '#' => {
                    let inner =
                        matches!(&all.get(at + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!');
                    let next = at + 1 + usize::from(inner);
                    let Some(TokenTree::Group(g)) = all.get(next) else {
                        at += 1;
                        continue;
                    };
                    if g.delimiter() != Delimiter::Bracket {
                        at += 1;
                        continue;
                    }
                    let attribute = g.stream();
                    at = next + 1;
                    if test_only(&attribute) && !inner {
                        // The item it gates ends at its `;` or its braces.
                        while let Some(token) = all.get(at) {
                            at += 1;
                            match token {
                                TokenTree::Punct(p) if p.as_char() == ';' => break,
                                TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => break,
                                _ => {}
                            }
                        }
                        path = None;
                        continue;
                    }
                    let said: Vec<TokenTree> = attribute.into_iter().collect();
                    if let [TokenTree::Ident(name), _, TokenTree::Literal(to)] = &said[..]
                        && name == "path"
                    {
                        path = literal(&to.to_string());
                    }
                }
                TokenTree::Ident(word) if word == "mod" => {
                    let (name, after) = (all.get(at + 1), all.get(at + 2));
                    at += 1;
                    let Some(TokenTree::Ident(name)) = name else {
                        continue;
                    };
                    match after {
                        Some(TokenTree::Punct(p)) if p.as_char() == ';' => {
                            self.follow(&name.to_string(), path.take(), file, children);
                            at += 2;
                        }
                        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                            self.walk(g.stream(), file, &children.join(name.to_string()));
                            at += 2;
                        }
                        _ => {}
                    }
                }
                TokenTree::Group(g) => {
                    self.walk(g.stream(), file, children);
                    at += 1;
                }
                TokenTree::Literal(l) => {
                    if let Some(words) = literal(&l.to_string()) {
                        let name = file.strip_prefix(boss_testing::repo_root());
                        self.texts.push(Text {
                            at: format!(
                                "{}:{}",
                                name.unwrap_or(file).display(),
                                l.span().start().line
                            ),
                            words,
                        });
                    }
                    at += 1;
                }
                _ => {
                    at += 1;
                }
            }
        }
    }

    /// The file `mod name;` names, as rustc resolves it.
    fn follow(&mut self, name: &str, path: Option<String>, file: &Path, children: &Path) {
        if let Some(path) = path {
            let to = file.parent().expect("a file has a parent").join(path);
            let under = to.parent().expect("a file has a parent").to_path_buf();
            return self.read(&to, &under);
        }
        let flat = children.join(format!("{name}.rs"));
        let nested = children.join(name).join("mod.rs");
        let to = if flat.is_file() { flat } else { nested };
        self.read(&to, &children.join(name));
    }
}

/// The value of a string literal's source text; nothing for any other.
fn literal(source: &str) -> Option<String> {
    syn::parse_str::<syn::LitStr>(source)
        .ok()
        .map(|l| l.value())
}

const ROOTS: [&str; 4] = [
    "crates/orchestrators/boss-cli/src/main.rs",
    "crates/core/boss-jobs/src/lib.rs",
    "crates/core/boss-dispatcher/src/lib.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/lib.rs",
];

/// Everything the binary prints, as far as this module reads it.
fn printed() -> Source {
    let root = boss_testing::repo_root();
    let mut source = Source::default();
    for crate_root in ROOTS {
        let file = root.join(crate_root);
        let dir = file.parent().expect("a file has a parent").to_path_buf();
        source.read(&file, &dir);
    }
    source
}

// ── the command lines a text holds ──────────────────────────────────────

/// `text` with every `<…>` and every `{…}` in it as one character: what a
/// reader fills in is [`READER`], what `format!` does is [`FORMAT`].
fn holes(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(from) = rest.find(['<', '{']) {
        let (close, hole) = if rest[from..].starts_with('<') {
            ('>', READER)
        } else {
            ('}', FORMAT)
        };
        let Some(len) = rest[from..].find(close) else {
            break;
        };
        out.push_str(&rest[..from]);
        out.push(hole);
        rest = &rest[from + len + 1..];
    }
    out.push_str(rest);
    out
}

/// A command line's words as a shell splits them.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if matches!(c, '\'' | '"') && word.as_ref().is_none_or(|w| w.ends_with('=')) => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

/// One printed command line: its verb's words, the arguments after them,
/// and whether the text says there are more.
#[derive(Debug)]
struct Line {
    verb: Vec<String>,
    args: Vec<String>,
    more: bool,
}

impl Line {
    fn shown(&self) -> String {
        let all: Vec<&str> = self.verb.iter().chain(&self.args).map(|w| &**w).collect();
        all.join(" ").replace(READER, "<>").replace(FORMAT, "{}")
    }
}

/// The command lines `text` prints. Inside backticks a command is all of
/// them; on an indented line of its own it is that line; in a sentence it
/// is the verb and the arguments that follow, up to the first other word.
fn lines(text: &str, cli: &Command) -> Vec<Line> {
    let text = holes(&text.replace("\\\n", " "));
    let mut found = Vec::new();
    for (at, _) in text.match_indices("boss ") {
        let before = &text[..at];
        if before.ends_with(|c: char| c.is_alphanumeric() || "-_/.@".contains(c)) {
            continue;
        }
        let quoted = before.matches('`').count() % 2 == 1;
        let alone = before
            .rsplit_once('\n')
            .is_some_and(|(_, l)| l.trim().is_empty());
        let ends: &[char] = if quoted { &['`'] } else { &['`', '\n'] };
        let region = text[at..].split(ends).next().unwrap_or_default();

        let mut command = cli;
        let mut line = Line {
            verb: vec!["boss".to_string()],
            args: Vec::new(),
            more: false,
        };
        // Does the flag just read take the word that comes next?
        let mut owed = false;
        for word in words(region).into_iter().skip(1) {
            if ["&&", "||", "|", ";", ">", "#", "—", "->"].contains(&word.as_str())
                || word.starts_with('(')
            {
                break;
            }
            let bare = word.trim_matches(['[', ']']);
            let arg = bare.trim_end_matches([',', '.', ';', ':', ')']);
            let ended = arg != bare;
            if arg.is_empty() || arg.ends_with(['…', '*']) {
                line.more = true;
                break;
            }
            if let Some(next) = command.find_subcommand(arg)
                && line.args.is_empty()
            {
                command = next;
                line.verb.push(arg.to_string());
                if ended {
                    break;
                }
                continue;
            }
            let flag = arg.starts_with('-');
            if !(quoted || alone || flag || owed || arg.contains([READER, FORMAT])) {
                break;
            }
            // `--started{rest}`: what `format!` adds to a flag is the rest
            // of the line, with its own space.
            line.args
                .push(if flag && arg.ends_with(FORMAT) && !arg.contains('=') {
                    arg.trim_end_matches(FORMAT).to_string()
                } else {
                    arg.to_string()
                });
            owed = flag
                && command
                    .get_arguments()
                    .find(|a| a.get_long() == arg.strip_prefix("--"))
                    .is_some_and(|a| matches!(a.get_action(), ArgAction::Set | ArgAction::Append));
            if ended {
                break;
            }
        }
        // A verb in a sentence, with nothing after it, is a mention; in
        // backticks it is still held to naming a verb there is.
        if !line.args.is_empty() || line.verb.len() > 1 {
            found.push(line);
        }
    }
    found
}

/// Why the parser refuses this command line, when a reader could not run it.
fn refusal(line: &Line) -> Option<String> {
    let mut refused = None;
    for fill in FILLS {
        // A `format!` placeholder may stand for nothing at all.
        for empty in [false, true] {
            let args = match line.args.split_last() {
                Some((last, rest)) if empty && *last == FORMAT.to_string() => rest,
                _ => &line.args[..],
            };
            let argv = line.verb.iter().chain(args);
            let argv = argv.map(|w| w.replace([READER, FORMAT], fill));
            match crate::Cli::try_parse_from(argv) {
                Ok(_) => return None,
                Err(e) => refused = refused.or(Some(e)),
            }
        }
    }
    let e = refused?;
    let said = e.to_string().replace('\n', " ");
    let first = line.args.first();
    let last = line.args.last();
    let named = match e.kind() {
        ErrorKind::DisplayHelp
        | ErrorKind::DisplayVersion
        | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => true,
        // Flags alone name a flag (`boss gate --wait`), not a line to run.
        ErrorKind::MissingRequiredArgument => line.more || first.is_none_or(|a| a.starts_with('-')),
        // So does a line that ends in a flag whose value is the reader's.
        ErrorKind::InvalidValue => last.is_some_and(|a| a.starts_with('-')),
        ErrorKind::InvalidSubcommand => first.is_some_and(|a| a.contains([READER, FORMAT])),
        _ => false,
    };
    (!named).then_some(said)
}

/// The long flags `text` names, wherever it names them.
pub(crate) fn named_flags(text: &str) -> Vec<&str> {
    text.match_indices("--")
        .filter(|(at, _)| !text[..*at].ends_with(|c: char| c == '-' || c.is_alphanumeric()))
        .map(|(at, _)| {
            let flag = &text[at + 2..];
            let end = flag.find(|c: char| c != '-' && !c.is_ascii_alphanumeric());
            &flag[..end.unwrap_or(flag.len())]
        })
        .filter(|flag| flag.starts_with(|c: char| c.is_ascii_lowercase()))
        .collect()
}

/// The command lines with arguments `text` prints, each one the parser
/// takes: what a test of one refusal asserts in place of a substring.
pub(crate) fn runnable(text: &str) -> Vec<String> {
    let cli = built();
    let lines = lines(text, &cli);
    for line in &lines {
        if let Some(why) = refusal(line) {
            panic!(
                "prints a command that does not parse: {}: {why}",
                line.shown()
            );
        }
    }
    let run = lines.iter().filter(|l| !l.args.is_empty());
    run.map(Line::shown).collect()
}

// ── the two sweeps ──────────────────────────────────────────────────────

fn built() -> Command {
    let mut cli = crate::Cli::command();
    cli.build();
    cli
}

/// Every help text of the tree under `command`, less clap's own `help`.
fn help(command: &Command, texts: &mut Vec<Text>) {
    let name = command.get_bin_name().unwrap_or("boss").to_string();
    let mut add = |at: &str, words: Option<&clap::builder::StyledStr>| {
        texts.extend(words.map(|w| Text {
            at: format!("{name} --help{at}"),
            words: w.to_string(),
        }))
    };
    add("", command.get_long_about().or(command.get_about()));
    add("", command.get_after_help());
    add("", command.get_after_long_help());
    for arg in command.get_arguments() {
        let words = arg.get_long_help().or(arg.get_help());
        add(&format!(", {}", arg.get_id()), words);
    }
    for sub in command.get_subcommands().filter(|s| s.get_name() != "help") {
        help(sub, texts);
    }
}

fn declared_flags(command: &Command, all: &mut BTreeSet<String>) {
    let flags = command.get_arguments().filter_map(|a| a.get_long());
    all.extend(flags.map(str::to_string));
    for sub in command.get_subcommands() {
        declared_flags(sub, all);
    }
}

/// Lines the sweep reads that are not this parser's to take: where each
/// stands, and why. One the sweep no longer finds is refused as well.
const NOT_THE_PARSERS: [(&str, &str, &str); 2] = [
    (
        "crates/orchestrators/boss-cli/src/brief.rs",
        "boss --built",
        "the pod shim's own flag (infra/dev/boss), which never reaches the binary",
    ),
    (
        "boss --help",
        "boss backup",
        "named to say there is no such verb",
    ),
];

/// Flags the texts name that belong to another program, under its name.
const OTHER_PROGRAMS: [(&str, &[&str]); 8] = [
    (
        "git",
        &[
            "continue",
            "delete",
            "detached",
            "diff-filter",
            "ff-only",
            "find-renames",
            "format",
            "global",
            "is-ancestor",
            "local",
            "lock",
            "numstat",
            "push",
            "raw",
            "show-toplevel",
            "skip",
            "track",
            "unset-all",
            "verbatim",
        ],
    ),
    ("infra/gate.sh", &["auto", "lint", "roster"]),
    ("infra/dev/boss", &["built"]),
    ("dev-build", &["stdin", "unowned-after"]),
    ("kubectl", &["watch"]),
    ("jq", &["argjson"]),
    ("boss-workflows-bootstrap", &["dev", "force-republish"]),
    ("boss-rebuild-all", &["database-url", "only"]),
];

/// THE SWEEP (backlog 3aef1fbb). Every command line any build prints is
/// one the parser takes, and every flag a text names on its own ("pass
/// --x") is declared by some verb or is another program's.
#[test]
fn every_boss_command_line_the_cli_prints_parses() {
    let cli = built();
    let Source { files, mut texts } = printed();
    help(&cli, &mut texts);
    let mut declared = BTreeSet::new();
    declared_flags(&cli, &mut declared);
    let others: Vec<&str> = OTHER_PROGRAMS.iter().flat_map(|o| o.1).copied().collect();

    let (mut read, mut flags) = (0, BTreeSet::new());
    let (mut wrong, mut excepted) = (Vec::new(), BTreeSet::new());
    for text in &texts {
        for line in lines(&text.words, &cli) {
            read += 1;
            let shown = line.shown();
            let file = text.at.split(':').next().unwrap_or_default();
            let except = NOT_THE_PARSERS.iter().find(|e| e.0 == file && e.1 == shown);
            match (refusal(&line), except) {
                (Some(_), Some(except)) => _ = excepted.insert(*except),
                (Some(why), None) => wrong.push(format!("{}: {shown}: {why}", text.at)),
                (None, _) => {}
            }
        }
        // A literal of one word is an argument some code passes, not text.
        if !text.words.contains(char::is_whitespace) {
            continue;
        }
        for flag in named_flags(&text.words) {
            // `--park-*` names a family.
            let known = match flag.strip_suffix('-') {
                Some(_) => declared.iter().any(|d| d.starts_with(flag)),
                None => declared.contains(flag),
            };
            if !known && others.contains(&flag) {
                flags.insert(flag);
            } else if !known {
                wrong.push(format!("{}: no boss verb declares --{flag}", text.at));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new(), "{} wrong", wrong.len());

    // Neither list outlives what it names.
    let unused: Vec<_> = NOT_THE_PARSERS
        .iter()
        .filter(|e| !excepted.contains(*e))
        .collect();
    assert!(unused.is_empty(), "exceptions nothing prints: {unused:?}");
    let unused: Vec<_> = others.iter().filter(|o| !flags.contains(*o)).collect();
    assert!(unused.is_empty(), "flags nothing prints: {unused:?}");

    // The sweep read what it claims to: the modules, the lines (over 1000 on the
    // day it was written), and no test of them.
    for file in [
        "gate.rs",
        "freshness.rs",
        "steps/retire.rs",
        "train/conductor.rs",
    ] {
        let path = format!("crates/orchestrators/boss-cli/src/{file}");
        assert!(
            files.contains(&boss_testing::repo_root().join(&path)),
            "{path}"
        );
    }
    assert!(read > 900, "{read} command lines read");
    let this =
        boss_testing::repo_root().join("crates/orchestrators/boss-cli/src/printed_commands.rs");
    assert!(
        this.is_file() && !files.contains(&this),
        "a test module was read"
    );
}

/// CONTROLS: each shape a text prints a command in is read, and a wrong one
/// in that shape is refused.
#[test]
fn a_printed_command_is_read_in_every_shape_and_a_wrong_one_is_refused() {
    let cli = built();
    let one = |text: &str| {
        let mut found = lines(text, &cli);
        assert_eq!(found.len(), 1, "{text}: {found:?}");
        let line = found.remove(0);
        (line.shown(), refusal(&line).is_none())
    };
    for (text, shown, parses) in [
        // In backticks, all of them.
        (
            "run `boss prove <car> --from-car --dry-run`",
            "boss prove <> --from-car --dry-run",
            true,
        ),
        (
            "run `boss prove <car> --from-car --dry`",
            "boss prove <> --from-car --dry",
            false,
        ),
        ("run `boss unprove <car>`", "boss unprove <>", false),
        // In a sentence, up to the first word that is no argument.
        (
            "then boss train cancel {id8} --reason '<why>' and wait",
            "boss train cancel {} --reason <>",
            true,
        ),
        (
            "if it stands, boss train cancel {id8} by hand",
            "boss train cancel {}",
            false,
        ),
        ("(boss prove <car> --dry)", "boss prove <> --dry", false),
        // On a line of its own, all of it.
        (
            "gate it:\n    boss gate fix/x --wait --mode auto\nthen wait",
            "boss gate fix/x --wait --mode auto",
            true,
        ),
        (
            "gate it:\n    boss gate fix/x --wait --modes auto\nthen wait",
            "boss gate fix/x --wait --modes auto",
            false,
        ),
        // Review 7fb6193c's: a line without a flag its verb requires.
        (
            "`boss car unland 526974b0 --reverted-by <car> --superseded-by <car>`",
            "boss car unland 526974b0 --reverted-by <> --superseded-by <>",
            false,
        ),
        // What names a verb or a flag, and what says there is more, is no
        // line to run; a flag no verb has is refused there too.
        (
            "the gate (`boss gate --wait`) says so",
            "boss gate --wait",
            true,
        ),
        (
            "`boss car unland --reverted-by` wants one",
            "boss car unland --reverted-by",
            true,
        ),
        (
            "gate it (boss gate {branch} --park-file …)",
            "boss gate {} --park-file",
            true,
        ),
        (
            "the gate (`boss gate --waits`) says so",
            "boss gate --waits",
            false,
        ),
        // What `format!` adds to a flag may be nothing, or a line's tail.
        (
            "`boss dispatch {run} --started{tail}`",
            "boss dispatch {} --started",
            true,
        ),
    ] {
        assert_eq!(one(text), (shown.to_string(), parses), "{text}");
    }
    assert_eq!(named_flags("pass --dry: the same"), ["dry"]);
    // The system's own name in a sentence begins no command.
    assert!(lines("this build of boss knows no such step", &cli).is_empty());
}

/// A build without tests compiles none of what is gated, so none is read.
#[test]
fn what_only_a_test_build_compiles_is_not_read() {
    let read = |source: &str| {
        let mut s = Source::default();
        let file = Path::new("x.rs");
        s.walk(source.parse().expect("tokens"), file, Path::new(""));
        s.texts.into_iter().map(|t| t.words).collect::<Vec<_>>()
    };
    assert_eq!(read("fn f() { g(\"a\"); }"), ["a"]);
    assert_eq!(read("fn f() { println!(r#\"a \\ {b}\"#) }"), ["a \\ {b}"]);
    assert_eq!(read("/// a doc\nconst A: &str = \"a \\\n   b\";"), ["a b"]);
    assert_eq!(
        read("#[cfg(test)] mod t { const A: &str = \"a\"; } const B: &str = \"b\";"),
        ["b"]
    );
    assert_eq!(read("#[cfg(test)] mod t; const B: &str = \"b\";"), ["b"]);
    assert_eq!(
        read("#[test] fn t() { g(\"a\"); } fn f() { g(\"b\"); }"),
        ["b"]
    );
    assert_eq!(
        read("#[tokio::test] async fn t() { g(\"a\") } const B: &str = \"b\";"),
        ["b"]
    );
    assert_eq!(read("#[cfg(not(test))] fn f() { g(\"a\"); }"), ["a"]);
}
