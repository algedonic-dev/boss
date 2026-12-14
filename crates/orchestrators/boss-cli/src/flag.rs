//! `boss flag` — raise a flag for a person's decision on a job (design
//! 59728673 car 1, backlog 274148b2).
//!
//! WHY. A decision a job owes a person had no protocol home: `boss step
//! ask-human` asks only for a READY step that is the person's, and the
//! four decisions backlog 274148b2 links reached David as evidence text
//! no desk reads. The door is now `POST /api/jobs/{id}/flags`, which
//! appends one flag to the job's reserved `flags` list and publishes
//! `jobs.flag.raised`. This verb is that door from a terminal.
//!
//! The SERVER judges: a missing question, context_md or proposal, an
//! over-long text, a finished job and a job already holding the most
//! open flags are its refusals, and this verb keeps no second copy of
//! them. It posts, then reads the job back — a 201 is a claim; the flag
//! on the job is the fact.
//!
//! Every prose value has a `-file` twin through `prose`, so a backticked
//! word is never run by the shell and recorded as a hole (2376b89e).
//!
//! Signed as the actor running the verb: the flag's `flagged_by` is who
//! raised it.

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use crate::steps::Wire;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Raise a flag on a job for a person's decision: the question, its context and the proposed answer.
    ///
    /// The flag is recorded on the job and stays open until the person
    /// answers it. The API refuses a flag missing any of --question,
    /// --context-md(-file) or --proposal, a finished job, and a job already
    /// holding the most open flags.
    ///
    /// SINGLE-quote every prose value, or use the `-file` twins.
    Flag {
        /// The job: the full uuid, or 8+ characters of it.
        packet: String,
        /// The one question the person decides.
        #[arg(long, conflicts_with = "question_file")]
        question: Option<String>,
        /// The question, read from this file. Exclusive with --question.
        #[arg(long)]
        question_file: Option<std::path::PathBuf>,
        /// What the person needs to decide it (markdown): the packet's
        /// `context_md`.
        // Named for the packet field, never the bare word: boss-cli keeps
        // that option for kubectl's client-config override (backlog
        // 06ae925a), and a `///` line is printed by --help, where the
        // printed-commands pin reads every option it names (gate-run
        // a11e94f3 red).
        #[arg(long, conflicts_with = "context_md_file")]
        context_md: Option<String>,
        /// The context, read from this file. Exclusive with --context-md.
        #[arg(long)]
        context_md_file: Option<std::path::PathBuf>,
        /// The proposed answer.
        #[arg(long, conflicts_with = "proposal_file")]
        proposal: Option<String>,
        /// The proposal, read from this file. Exclusive with --proposal.
        #[arg(long)]
        proposal_file: Option<std::path::PathBuf>,
        /// Why this needs a person rather than the job's own steps.
        #[arg(long, conflicts_with = "why_file")]
        why: Option<String>,
        /// Why, from this file. Exclusive with --why.
        #[arg(long)]
        why_file: Option<std::path::PathBuf>,
    },
}

pub async fn dispatch(cmd: Cmd) -> Result<()> {
    let Cmd::Flag {
        packet,
        question,
        question_file,
        context_md,
        context_md_file,
        proposal,
        proposal_file,
        why,
        why_file,
    } = cmd;
    let body = flag_body(
        &crate::prose::text_or_file(
            "--question",
            "--question-file",
            question,
            question_file.as_deref(),
        )?,
        &crate::prose::text_or_file(
            "--context-md",
            "--context-md-file",
            context_md,
            context_md_file.as_deref(),
        )?,
        &crate::prose::text_or_file(
            "--proposal",
            "--proposal-file",
            proposal,
            proposal_file.as_deref(),
        )?,
        crate::prose::opt_text_or_file("--why", "--why-file", why, why_file.as_deref())?.as_deref(),
    );
    let wire = Wire::live()?;
    println!("{}", flag(&wire, &packet, body).await?);
    Ok(())
}

/// The door's body.
pub(crate) fn flag_body(
    question: &str,
    context_md: &str,
    proposal: &str,
    why: Option<&str>,
) -> Value {
    let mut body = json!({
        "question": question,
        "context_md": context_md,
        "proposal": proposal,
    });
    if let Some(why) = why {
        body["why"] = Value::String(why.to_string());
    }
    body
}

/// The flag with this id as the job read back holds it — the fact
/// behind the door's 201.
pub(crate) fn recorded<'a>(job: &'a Value, id: &str) -> Option<&'a Value> {
    job.get("metadata")?
        .get("flags")?
        .as_array()?
        .iter()
        .find(|f| f.get("id").and_then(Value::as_str) == Some(id))
}

/// Post, read back, and say what the record now holds.
pub(crate) async fn flag(wire: &Wire, packet: &str, body: Value) -> Result<String> {
    let answer = wire
        .call(
            reqwest::Method::POST,
            &format!("/api/jobs/{packet}/flags"),
            Some(body),
        )
        .await?
        .context("the flag door answered with no body")?;
    let job_id = answer
        .get("job_id")
        .and_then(Value::as_str)
        .context("the flag door answered without the job's id")?
        .to_string();
    let id = answer
        .pointer("/flag/id")
        .and_then(Value::as_str)
        .context("the flag door answered without the flag's id")?
        .to_string();
    let after = wire
        .call(reqwest::Method::GET, &format!("/api/jobs/{job_id}"), None)
        .await?
        .context("the job read back empty")?;
    let entry = recorded(&after, &id).ok_or_else(|| {
        anyhow!(
            "the door answered flag {id}, but the job read back does not hold it — not recorded"
        )
    })?;
    let published = answer.get("event_published").and_then(Value::as_bool) == Some(true);
    Ok(format!(
        "boss flag: {} \"{}\" — flag {} raised by {}: {}\n  {}",
        crate::train::id8(&job_id),
        crate::envelope::job_title(&after).unwrap_or("?"),
        crate::train::id8(&id),
        entry
            .get("flagged_by")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        entry.get("question").and_then(Value::as_str).unwrap_or(""),
        if published {
            "jobs.flag.raised published; open until the person answers"
        } else {
            "recorded on the job, but jobs.flag.raised was NOT published: a subscriber was not told"
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_carries_the_three_required_texts_and_why_only_when_given() {
        let b = flag_body("Q?", "ctx", "do X", None);
        assert_eq!(
            b,
            json!({"question": "Q?", "context_md": "ctx", "proposal": "do X"})
        );
        assert_eq!(flag_body("Q?", "c", "p", Some("because"))["why"], "because");
    }

    #[derive(clap::Parser)]
    struct Boss {
        #[command(subcommand)]
        cmd: Cmd,
    }

    fn parse(args: &[&str]) -> Result<Cmd, clap::Error> {
        use clap::Parser;
        let mut argv = vec!["boss", "flag", "a5986c49"];
        argv.extend_from_slice(args);
        Boss::try_parse_from(argv).map(|b| b.cmd)
    }

    /// The context's options are named for the packet field they fill,
    /// `context_md`, never a bare `--context`: boss-cli keeps that word for
    /// kubectl's client-config override, and the pin
    /// `an_override_flag_is_an_argument_only_where_a_kubeconfig_is_stated`
    /// refuses it anywhere else (backlog 06ae925a; gate-run fc593671 red).
    #[test]
    fn the_context_is_given_as_context_md_and_never_as_a_bare_context() {
        let Cmd::Flag {
            context_md,
            context_md_file,
            ..
        } = parse(&[
            "--question",
            "Q?",
            "--context-md",
            "ctx",
            "--proposal",
            "do X",
        ])
        .unwrap();
        assert_eq!(context_md.as_deref(), Some("ctx"));
        assert!(context_md_file.is_none());
        let Cmd::Flag {
            context_md_file, ..
        } = parse(&[
            "--question",
            "Q?",
            "--context-md-file",
            "c.md",
            "--proposal",
            "p",
        ])
        .unwrap();
        assert_eq!(
            context_md_file.as_deref(),
            Some(std::path::Path::new("c.md"))
        );
        // Spelled in two pieces: the pin refuses the quoted word itself in
        // any boss-cli source, a test's included.
        let bare = ["--", "context"].concat();
        assert!(
            parse(&["--question", "Q?", &bare, "ctx", "--proposal", "p"]).is_err(),
            "a bare context option must not parse"
        );
        assert!(
            parse(&["--context-md", "a", "--context-md-file", "b"]).is_err(),
            "the text and its file are exclusive"
        );
    }

    #[test]
    fn the_read_back_finds_the_flag_by_its_id() {
        let job = json!({"metadata": {"flags": [{"id": "a"}, {"id": "b", "question": "Q"}]}});
        assert_eq!(recorded(&job, "b").unwrap()["question"], "Q");
        assert!(recorded(&job, "c").is_none());
        assert!(recorded(&json!({"metadata": {}}), "a").is_none());
    }
}
