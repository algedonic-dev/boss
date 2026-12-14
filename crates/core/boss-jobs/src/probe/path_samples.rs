//! Literal host-file operands for advisory proof diagnostics (04cc6bab D7).

use serde::{Deserialize, Serialize};

use super::{Lexed, invoked_commands, lexed_chars, shell_words};

const MAX_PROBE_BYTES: usize = 32 * 1024;
pub const MAX_PATH_SAMPLES: usize = 8;
const MAX_PATH_BYTES: usize = 256;

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathSampleKind {
    Missing,
    Wrapper,
    File,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PathSample {
    pub path: String,
    pub exists: bool,
    pub kind: PathSampleKind,
}

/// Recognise supported literal operands. The caller owns all filesystem
/// observation. Shell expansion and ambiguous option forms stay unchecked.
pub fn host_path_operands(probe: &str) -> Vec<String> {
    if probe.len() > MAX_PROBE_BYTES
        || probe.contains("$(")
        || probe.contains('`')
        || probe.contains("<<")
    {
        return Vec::new();
    }
    let mut paths = Vec::new();
    let mut start = 0;
    for (end, ch, lexed) in lexed_chars(probe).chain([(probe.len(), '\n', Lexed::Bare)]) {
        if lexed != Lexed::Bare || !matches!(ch, '\n' | ';' | '|' | '&') {
            continue;
        }
        let segment = &probe[start..end];
        start = end + ch.len_utf8();
        for path in file_arguments(segment)
            .into_iter()
            .flatten()
            .filter(|path| literal_path(path))
        {
            if !paths.contains(&path) {
                paths.push(path);
                if paths.len() == MAX_PATH_SAMPLES {
                    return paths;
                }
            }
        }
    }
    paths
}

fn file_arguments(segment: &str) -> Option<Vec<String>> {
    let end = lexed_chars(segment)
        .find(|&(_, ch, lexed)| {
            lexed == Lexed::Comment || (lexed == Lexed::Bare && matches!(ch, '<' | '>'))
        })
        .map_or(segment.len(), |(at, _, _)| at);
    let segment = &segment[..end];
    if segment.contains(['$', '\\'])
        || lexed_chars(segment).any(|(_, ch, lexed)| {
            lexed == Lexed::Bare && matches!(ch, '*' | '?' | '[' | '{' | '}' | '(' | ')')
        })
    {
        return None;
    }
    let (program, _) = invoked_commands(segment).next()?;
    let words = shell_words(segment);
    let at = words
        .iter()
        .position(|word| !matches!(word.as_str(), "if" | "then" | "elif" | "else" | "!"))?;
    let command = words[at].as_str();
    let known = command
        .strip_prefix("/usr/bin/")
        .or_else(|| command.strip_prefix("/bin/"))
        .unwrap_or(command);
    if known != program {
        return None;
    }
    let args = &words[at + 1..];
    let files = match program {
        "test" if args.len() == 2 && args[0] == "-f" => &args[1..],
        "cat" => after_flags(args, "AnsTEvbt")?,
        "sha256sum" => after_flags(args, "bt")?,
        "grep" => {
            let args = after_flags(args, "EFGHPcinqsvwxz")?;
            args.get(1..)?
        }
        "head" => match args {
            [flag, count, rest @ ..]
                if matches!(flag.as_str(), "-c" | "-n")
                    && !count.is_empty()
                    && count.bytes().all(|ch| ch.is_ascii_digit()) =>
            {
                after_flags(rest, "qv")?
            }
            _ => after_flags(args, "qv")?,
        },
        _ => return None,
    };
    files
        .iter()
        .all(|arg| !arg.starts_with('-'))
        .then(|| files.to_vec())
}

fn after_flags<'a>(args: &'a [String], allowed: &str) -> Option<&'a [String]> {
    for (i, arg) in args.iter().enumerate() {
        if arg == "--" {
            return Some(&args[i + 1..]);
        }
        let Some(flags) = arg.strip_prefix('-') else {
            return Some(&args[i..]);
        };
        if flags.is_empty() || !flags.chars().all(|flag| allowed.contains(flag)) {
            return None;
        }
    }
    Some(&[])
}

fn literal_path(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && !["/dev/", "/proc/", "/sys/"]
            .iter()
            .any(|root| path.starts_with(root))
        && path.strip_prefix('/').is_some_and(|parts| {
            parts.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')
                    })
            })
        })
}
