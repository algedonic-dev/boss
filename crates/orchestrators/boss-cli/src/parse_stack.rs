//! The CLI is parsed on a stack of its own (backlog 792638ff).
//!
//! clap builds and reads the command tree in a few deep frames, and in a
//! debug build every new flag makes one of them larger. By 2026-12-16
//! they had filled the 2 MiB a test thread gets, so a car that added two
//! flags aborted a test that names neither (gate a3d5a666, 2026-12-25).
//! [`Cli`] parses here instead, on [`PARSE_STACK`], whatever thread asks.
//! The derived tree is [`Tree`], and nothing else reads it.
//!
//! The tree itself is no smaller, and 792638ff stays open for that: it asks
//! for well under half of a test thread's stack. Measured 2026-12-26 in a
//! debug build, `Commands::augment_subcommands` holds 1,530 KB in one frame
//! and calls `JobAction`'s 439 KB from inside it.

use clap::{ArgMatches, Command, CommandFactory, Error, FromArgMatches, Parser};
use std::ffi::OsString;

use crate::{Cli, Tree};

/// Tests keep the parse inside half of this.
const PARSE_STACK: usize = 16 << 20;

/// Run `work` on a thread with [`PARSE_STACK`]. Its panic is the caller's.
fn wide<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    let done = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(PARSE_STACK)
            .spawn_scoped(scope, work)
            .map(std::thread::ScopedJoinHandle::join)
    });
    match done {
        Ok(Ok(value)) => value,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(error) => {
            eprintln!("boss: no thread to read the command line on: {error}");
            std::process::exit(1)
        }
    }
}

impl From<Tree> for Cli {
    fn from(tree: Tree) -> Self {
        Self {
            command: tree.command,
        }
    }
}

impl CommandFactory for Cli {
    fn command() -> Command {
        wide(Tree::command)
    }
    fn command_for_update() -> Command {
        wide(Tree::command_for_update)
    }
}

impl FromArgMatches for Cli {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        wide(|| Tree::from_arg_matches(matches)).map(Self::from)
    }
    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        wide(|| self.command.update_from_arg_matches(matches))
    }
}

impl Parser for Cli {
    fn parse() -> Self {
        wide(Tree::parse).into()
    }
    fn try_parse() -> Result<Self, Error> {
        wide(Tree::try_parse).map(Self::from)
    }
    fn try_parse_from<I, T>(args: I) -> Result<Self, Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        wide(|| Tree::try_parse_from(args)).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line whose test aborted at the gate.
    const LINE: [&str; 9] = [
        "boss", "rule", "revert", "demo", "--to", "v2", "--over", "v4", "--why=x",
    ];
    /// Set in the child, whose stack an overflow would end.
    const CHILD: &str = "PARSE_ON_A_SMALL_STACK";

    fn on(stack: usize, work: fn()) {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(work)
            .unwrap()
            .join()
            .unwrap();
    }
    /// Run `work` on `stack` in a process of its own, and answer whether it
    /// lived. An overflow aborts the whole process, so it cannot be caught.
    fn survives(test: &str, stack: usize, work: fn()) -> bool {
        if std::env::var_os(CHILD).is_some() {
            boss_testing::reexec::ready();
            on(stack, work);
            return true;
        }
        let mut child = boss_testing::reexec::ReExec::new(&format!("parse_stack::tests::{test}"));
        child.command().env(CHILD, "1");
        let ended = child.spawn().finish(std::time::Duration::from_secs(120));
        ended.succeeded()
    }

    #[test]
    fn a_caller_with_a_small_stack_can_read_a_command_line() {
        assert!(
            survives(
                "a_caller_with_a_small_stack_can_read_a_command_line",
                512 << 10,
                || {
                    assert!(Cli::try_parse_from(LINE).is_ok());
                    Cli::command().debug_assert();
                }
            ),
            "Cli was read on its caller's stack, not on PARSE_STACK"
        );
    }

    #[test]
    fn the_command_tree_fits_half_of_its_stack() {
        assert!(
            survives(
                "the_command_tree_fits_half_of_its_stack",
                PARSE_STACK / 2,
                || {
                    assert!(Tree::try_parse_from(LINE).is_ok());
                    Tree::command().build();
                }
            ),
            "the command tree no longer fits half of PARSE_STACK in a debug build: move the \
             flags this change adds into an Args struct of their own, or raise PARSE_STACK"
        );
    }

    #[test]
    fn an_update_keeps_what_its_line_leaves_out() {
        let mut cli = Cli::parse_from(["boss", "rule", "show", "one", "--before", "5"]);
        cli.update_from(["boss", "rule", "show", "two"]);
        let crate::Commands::Rule {
            action: crate::RuleAction::Show { name, before },
        } = cli.command
        else {
            panic!("the update changed the verb")
        };
        assert_eq!((name.as_str(), before), ("two", Some(5)));
    }
}
