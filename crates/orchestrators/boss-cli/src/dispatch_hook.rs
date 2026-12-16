//! `boss dispatch <session|-> --from-hook` — the Agent tool's call,
//! recorded as a run.
//!
//! THE SHOP FLOOR (design 511fa7d4, decided 2026-09-18; car 2b of
//! c87fb59b, backlog da925366). Car 2 made `boss dispatch` the door
//! that hands a step to an agent as a packet. But the operator's
//! Agent-tool call — the thing that actually starts a builder — did not
//! go through it: the verb printed a prompt, the operator pasted it,
//! and whether the paste happened was in nobody's record. This door
//! closes that gap from the other side. Claude Code fires a PreToolUse
//! hook on every Agent call (`infra/dev/hooks/agent-start.sh`,
//! registered in `.claude/settings.json`); the hook pipes the hook's
//! stdin JSON into this verb, which reads the prompt the agent is ABOUT
//! to be given and does one of four things:
//!
//! - the prompt names no packet → an UNTRACKED run: counted on the
//!   session packet (`untracked_runs`), nothing filed, nothing changed.
//!   A hook that refused an Agent call because it could not parse it
//!   would be the executor waiting on its visibility, so the answer to
//!   "no packet" is a count, never a refusal.
//! - the prompt already carries a run (`Your run is agent-run <id>`,
//!   `boss dispatch`'s own run section — the operator ran the verb by
//!   hand and pasted its output) → the run EXISTS; only the session and
//!   the host the agent is starting on are written onto it. Filing a
//!   twin here was the obvious defect.
//! - the prompt names a packet — a `Packet: <ref>` line, or a builder
//!   brief path `…/builders/<ref>/brief.txt` — → a dispatch exactly as
//!   the hand verb does it (`dispatch::dispatch_at`), with the prompt
//!   itself as the brief (`BriefSource::Handed`: what the agent was
//!   told, verbatim, never re-rendered) and the session on the run.
//!   The run section is then HANDED BACK to the hook as Claude Code's
//!   `updatedInput` so the agent's prompt carries its run id and the
//!   BOSS_AGENT_RUN export, the same way the printed prompt does — the
//!   gate the builder launches then records the run, and the green
//!   lands it.
//! - not an Agent call at all, or an Agent call inside a subagent
//!   (`agent_id` on the payload: a builder spawning an explorer) →
//!   nothing.
//! - the prompt names a packet whose effort selects a definition THIS
//!   session never loaded (backlog e1c4dc93) → a DENY, before the
//!   claim. This is the one refusal here, and it refuses a call the
//!   harness is about to refuse anyway: Claude Code reads
//!   `.claude/agents/*.md` once, at session start, so a car that adds
//!   one lands under sessions already running. Measured live
//!   2026-09-22 — `Agent type 'effort-ultra-nonexistent' not found.
//!   Available agents: …` — the harness's answer is loud and
//!   immediate, never a silent fallback, so what the raw failure costs
//!   is not the diagnosis but the RESIDUE it leaves: a step claimed
//!   and a run filed for a builder that never started, which the
//!   restart that fixes the session does not clean up. Refusing first
//!   leaves nothing behind and says what to do. What the session
//!   loaded is `session-start.sh`'s snapshot, named by
//!   [`crate::dispatch::SESSION_DEFINITIONS_ENV`]; no snapshot means
//!   nothing is known, and an unknown is never a refusal.
//!
//! - the dispatch refuses AFTER it has claimed the step (design
//!   11b9d856, backlog 63639424) → a DENY, and only once it is written
//!   is the run ended `refused` and the step released, the way a printed
//!   dispatch's refusal does at once. The hook exits 0 whatever this
//!   verb answers, so before this the agent ran without its run section
//!   on a step claimed for a run left at `briefed`. A refusal before any
//!   claim still lets the call go ahead unrecorded. A create that answers
//!   success with no run id is denied too, and keeps its claim, since a
//!   run may stand that nothing can name (review 6cc2ab86).
//!
//! For a run it dispatched or linked, the door is also the run's
//! LAUNCHER, so it writes the model the Agent call hands the harness as
//! the run's first `launch.model` record before the agent exists — the
//! only record a release counts (backlog e6b05dd6, [`call_record`]).
//!
//! stdout is the hook's answer and nothing else: the updatedInput JSON
//! when there is one, empty otherwise. Every status line goes to
//! stderr, and the run's id goes there too as one machine-readable
//! `agent_run=<id>` line, which the hook stores under the call's
//! `tool_use_id` so the PostToolUse hook can report the run when the
//! agent returns.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::Path;

use crate::dispatch::{BriefSource, Dispatched, Isolation, Overrides, dispatch_at};

/// The tool whose calls are dispatches.
const AGENT_TOOL: &str = "Agent";

/// The one line the hook parses off stderr.
pub(crate) const RUN_LINE_PREFIX: &str = "agent_run=";

/// What the hook's payload asks for, read off the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// Not the Agent tool, or a nested call — nothing to record.
    NotADispatch { why: String },
    /// The prompt carries a run `boss dispatch` already filed.
    ExistingRun { run: String },
    /// The prompt names a packet: dispatch it, the prompt as the brief.
    Packet { packet_ref: String },
    /// An Agent call naming no packet: counted, never refused.
    Untracked,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// A packet reference as `boss job get` takes it: a full uuid or 8+
/// hex characters of one.
fn is_packet_ref(s: &str) -> bool {
    if s.len() == 36 {
        return s.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            && s.chars().all(|c| c == '-' || c.is_ascii_hexdigit());
    }
    s.len() >= 8 && is_hex(s)
}

/// The run the prompt says is its own: `Your run is agent-run <uuid>`,
/// the run section's own sentence (`dispatch::run_section`).
///
/// ONLY THE SENTENCE, AND THE LAST ONE (review fd7f1030 F2, backlog
/// e6b05dd6). The run read here gets this call's host and an immutable
/// launch record, so a prompt that merely mentions another run (a review
/// naming the builder's) must not be read as that run's launch. The
/// sentence is `Your run is agent-run <id>`, as every renderer spells it
/// (`dispatch::run_section`, the executor adapter, a coordinator's
/// pointer prompt), with whatever punctuation follows the id; the last
/// one stands, since a brief can quote an earlier prompt above its own.
fn existing_run(prompt: &str) -> Option<String> {
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(5)
        .rev()
        .find_map(|w| {
            let sentence = w[0].trim_start_matches(|c: char| !c.is_alphanumeric()) == "Your"
                && w[1] == "run"
                && w[2] == "is"
                && w[3] == "agent-run";
            let id = w[4].trim_end_matches(|c: char| !c.is_ascii_hexdigit());
            (sentence && id.len() == 36 && is_packet_ref(id)).then(|| id.to_string())
        })
}

/// The first `Packet: <ref>` line, then the first brief path
/// `…/builders/<ref>/brief.txt`.
fn packet_in(prompt: &str) -> Option<String> {
    let by_line = prompt.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("Packet:")?;
        let token = rest
            .split_whitespace()
            .next()?
            .trim_matches(|c: char| !c.is_ascii_hexdigit() && c != '-');
        is_packet_ref(token).then(|| token.to_string())
    });
    by_line.or_else(|| {
        prompt.split_whitespace().find_map(|word| {
            let (before, _) = word.split_once("/brief.txt")?;
            let (_, id) = before.rsplit_once("/builders/")?;
            is_packet_ref(id).then(|| id.to_string())
        })
    })
}

/// Read the hook's payload. Pure: the wire is the caller's.
pub(crate) fn parse(input: &Value) -> Parsed {
    let tool = input.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if tool != AGENT_TOOL {
        return Parsed::NotADispatch {
            why: format!("tool_name is {tool:?}, not {AGENT_TOOL}"),
        };
    }
    if input.get("agent_id").and_then(Value::as_str).is_some() {
        return Parsed::NotADispatch {
            why: "an Agent call inside a subagent is the agent's own helper, not a dispatch"
                .to_string(),
        };
    }
    let prompt = input
        .pointer("/tool_input/prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(run) = existing_run(prompt) {
        return Parsed::ExistingRun { run };
    }
    match packet_in(prompt) {
        Some(packet_ref) => Parsed::Packet { packet_ref },
        None => Parsed::Untracked,
    }
}

/// The hook's answer for a dispatch: the tool's input with the prompt
/// replaced by the brief-plus-run-section, in the shape Claude Code
/// reads off a PreToolUse hook's stdout.
pub(crate) fn updated_input(
    input: &Value,
    prompt: &str,
    subagent_type: Option<&str>,
    isolation: Option<Isolation>,
) -> Value {
    let mut tool_input = input.get("tool_input").cloned().unwrap_or(json!({}));
    tool_input["prompt"] = json!(prompt);
    // THE EFFORT REACHES A CONTROL HERE (backlog e720dd00, 2026-09-19).
    // The block declares an effort; the harness takes reasoning effort
    // from an agent definition named as `subagent_type`. So the door
    // that already rewrites the prompt names the definition too, and
    // the declaration selects the CPU instead of describing it. `None`
    // — a checkout without the definitions — leaves the caller's own
    // type rather than naming one that cannot be loaded.
    if let Some(name) = subagent_type {
        tool_input["subagent_type"] = json!(name);
        tool_input["model"] = json!(boss_jobs::agent_spec::DEFINITION_MODEL);
    }
    // THE LANE SETS THE ISOLATION (backlog 65cea113, 2026-09-23), by
    // the same reasoning one level over: a car-lane run gets its own
    // worktree whether or not the operator typed it, and a step-lane
    // run loses one it was handed — the worktree guard it brings
    // refuses heredocs and compound reads that touch no git.
    // `Isolation` says why at length; `None` leaves the caller's.
    match (isolation, tool_input.as_object_mut()) {
        (Some(Isolation::Worktree), Some(obj)) => {
            obj.insert("isolation".into(), json!("worktree"));
        }
        (Some(Isolation::Shared), Some(obj)) => {
            obj.remove("isolation");
        }
        _ => {}
    }
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "updatedInput": tool_input,
        }
    })
}

/// The hook's answer for a definition this session cannot load
/// (backlog e1c4dc93): a PreToolUse DENY, which is the only shape that
/// stops the Agent call while the door still owns the words. It names
/// the definitions and the restart, because the harness's own refusal
/// — `Agent type 'effort-high' not found. Available agents: …`,
/// measured live 2026-09-22 — arrives only AFTER the claim and the run
/// are filed, leaving a run packet for an agent that never started.
pub(crate) fn refusal(missing: &[String]) -> Value {
    let names = missing.join(", ");
    let dir = boss_jobs::agent_spec::DEFINITIONS_DIR;
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!(
                "boss dispatch: this session started before {dir} held {names}, so it cannot \
                 load that definition and the Agent call would fail with `Agent type not \
                 found` (backlog e1c4dc93). Nothing was claimed and no run was filed. Restart \
                 the session — a new session reads {dir} again — then dispatch this packet."
            ),
        }
    })
}

/// PURE: the hook's answer when the snapshot's NAME never arrived at a
/// `boss` reached through the published isolation door (backlog
/// c02f30c5) — `None` when there is nothing to refuse. `agent-start.sh`
/// exports [`crate::dispatch::SESSION_DEFINITIONS_ENV`] on every call,
/// so its absence there means the door dropped it, and passing would
/// leave the unloaded-definitions refusal above silently not running.
/// Only a call that would be DISPATCHED is checked, as the snapshot
/// itself is; without isolation an absent name is a hand-run verb, and
/// that unknown still passes.
pub(crate) fn lost_snapshot_refusal(input: &Value, named: bool, isolated: bool) -> Option<Value> {
    if named || !isolated || !matches!(parse(input), Parsed::Packet { .. }) {
        return None;
    }
    let name = crate::dispatch::SESSION_DEFINITIONS_ENV;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!(
                "boss dispatch: {name} did not arrive, and dev isolation is on, so this `boss` \
                 was reached through the published door (infra/dev/control-tools.py), which \
                 hands on only the names it lists. The hook sets {name} on every call, so the \
                 activated generation dropped it, and without it this door cannot tell whether \
                 the session loaded the definition it is about to name (backlog c02f30c5). \
                 Nothing was claimed and no run was filed. Activate a generation whose door \
                 carries {name}, then dispatch this packet."
            ),
        }
    }))
}

/// How the Agent tool call reaches the harness, as the launch record
/// names it.
const VIA_AGENT_TOOL: &str = "the Agent tool call the PreToolUse hook handed back";

/// PURE: the launch record of an Agent tool call `call` (its
/// `tool_input`): the `model` it hands the harness, verbatim, and the
/// definition it names. Claude Code resolves both itself, so this pins
/// a model only if the name is one the rate card prices — which the
/// reader judges, not this.
pub(crate) fn call_record(call: &Value, actor: &str) -> Value {
    let text = |k: &str| {
        call.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let mut record =
        crate::dispatch_launch::launched_model(text("model"), None, VIA_AGENT_TOOL, actor);
    record["subagent_type"] = json!(text("subagent_type"));
    record
}

/// Write [`call_record`] onto `run` through the launcher's door
/// ([`crate::dispatch_launch::record_launched_model`]). A record that
/// could not be written is a stderr line in the journal, while the run's
/// release reads `launched unknown`, and the call goes ahead.
///
/// ONE REFUSAL (re-review 211cbae4 N2): when a DIFFERENT launch record
/// already stands on the run, the answer is a PreToolUse deny naming it,
/// returned here for the caller to print. Going ahead would start an
/// agent whose release believes someone else's launch — the stored
/// record is evidence of exactly the squat the review described, and a
/// stderr line nobody reads is not where that evidence belongs.
async fn record_the_call<F, Fut>(api: &F, run: &str, call: &Value, actor: &str) -> Option<Value>
where
    F: Fn(reqwest::Method, String, Option<Value>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Value>>>,
{
    use crate::dispatch_launch::NotRecorded;
    let record = call_record(call, actor);
    let short = &run[..8.min(run.len())];
    match crate::dispatch_launch::record_launched_model(api, run, &record).await {
        Ok(()) => {
            eprintln!(
                "boss dispatch --from-hook: run {short} — the launch is on the record (model {})",
                record["model"]
            );
            None
        }
        Err(why @ NotRecorded::Contradicted { .. }) => {
            eprintln!("boss dispatch --from-hook: run {short} — REFUSED: {why}");
            Some(contradicted(run, &why))
        }
        Err(why) => {
            eprintln!(
                "boss dispatch --from-hook: run {short} — the launch is NOT on the record: {why}"
            );
            None
        }
    }
}

/// The hook's deny for a run whose launch record contradicts this call.
pub(crate) fn contradicted(run: &str, why: &crate::dispatch_launch::NotRecorded) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!(
                "boss dispatch: run {run} — {why}. The agent was not started. Read the run's \
                 building step (launch.model: its writer and time) before anything else; a new \
                 launch is a new run (backlog e6b05dd6)."
            ),
        }
    })
}

/// The hook's deny for a dispatch refused AFTER its claim (design
/// 11b9d856, backlog 63639424): the call is stopped, so no agent works
/// a step the record has claimed for a run it never heard of. Written
/// BEFORE the end and the release, so it says only what the hook will
/// TRY, never what read back (review 6cc2ab86 of car 97fac683): either
/// write can still be refused, and the journal line after it says which
/// held. With `direct` false nothing follows it (see
/// [`HOOK_STDOUT_ENV`]), and it says so; nor for a run no id names,
/// whose claim is kept for reconciliation.
pub(crate) fn refused_after_claim(refused: &crate::dispatch::HandedRefusal, direct: bool) -> Value {
    let packet = refused.packet();
    let cause = refused.cause();
    let then = if refused.run_unidentified() {
        "the run's create answered with no id, so a run may stand that this hook cannot name: \
         no run is ended and the step stays claimed for reconciliation (review 6cc2ab86)"
            .to_string()
    } else if direct {
        let tries = refused.run_id().map_or_else(
            || "hand the step back, no run having been filed".to_string(),
            |r| {
                format!(
                    "end run {} on `refused` and hand the step back",
                    &r[..8.min(r.len())]
                )
            },
        );
        format!(
            "after this deny the hook tries to {tries}, and its journal line says which of \
             those read back (design 11b9d856)"
        )
    } else {
        "the step stays claimed, because this hook has not said this deny reaches you \
         (design 11b9d856, review cbe998fe); release it by hand once no agent works it"
            .to_string()
    };
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!(
                "boss dispatch: packet {packet} was claimed for this call, and its dispatch then \
                 refused: {cause:#}. The agent was not started, so nothing runs without its \
                 run; {then}. Fix the cause, then dispatch the packet again."
            ),
        }
    })
}

/// The word `agent-start.sh` sets, `=1`, on the one `boss dispatch
/// --from-hook` it runs: this verb's stdout IS the hook's own stdout,
/// the pipe the harness reads, not a `$(…)` the script prints later
/// (review cbe998fe of car 97fac683). Only then does a flushed deny
/// stand for one the harness holds before the release that follows it.
/// Unset — a hook that still captures, a hand-run verb, a published
/// door that does not hand the name on — the deny is written and
/// NOTHING is released. Held equal to the script by
/// `the_hook_declares_its_stdout_the_way_the_verb_reads_it`, and to the
/// published door's list by door_env.rs's session-data pin.
pub(crate) const HOOK_STDOUT_ENV: &str = "BOSS_HOOK_ANSWER_IS_HOOK_STDOUT";

/// Deny the call, and only then end and release what the refusal left
/// (design 11b9d856). The release waits on the deny's DELIVERY, not
/// only its write: a deny that cannot be written, or one written where
/// the hook has not said the harness reads it (`direct` false, see
/// [`HOOK_STDOUT_ENV`]), may leave the Agent call going ahead, so it
/// releases NOTHING: the run is left to the died and unreported clocks,
/// and a possibly-live agent never meets a second builder on its step.
async fn deny_then_release(
    door: crate::dispatch::HandBackDoor<'_>,
    out: &mut (dyn std::io::Write + Send),
    direct: bool,
    refused: crate::dispatch::HandedRefusal,
) -> Result<Outcome> {
    let packet = refused.packet().to_string();
    let run = refused.run_id().map(str::to_string);
    let deny = refused_after_claim(&refused, direct);
    if let Err(e) = answer_on(out, &deny) {
        return Err(e.context(format!(
            "{refused:#} — the deny could not be written, so the Agent call may go ahead: \
             nothing is ended or released, and the run is left to the died and unreported clocks"
        )));
    }
    if !direct {
        eprintln!(
            "boss dispatch --from-hook: the Agent call was DENIED, and nothing is ended or \
             released — {HOOK_STDOUT_ENV} is not 1, so this deny went to a stdout the hook has not \
             said the harness reads, and its delivery is unknown; the run is left to the died and \
             unreported clocks — {refused:#}"
        );
        return Ok(Outcome::Denied {
            packet,
            run,
            ended: false,
            released: false,
        });
    }
    // What READ BACK, not what was tried (review 6cc2ab86 of car
    // 97fac683): the journal line names each failure, and the outcome
    // must not contradict it.
    let (said, cleaned) = refused.end_and_release(door).await;
    eprintln!("boss dispatch --from-hook: the Agent call was DENIED — {said:#}");
    Ok(Outcome::Denied {
        packet,
        run,
        ended: cleaned.ended,
        released: cleaned.released,
    })
}

/// The session's next untracked count, off its current metadata.
pub(crate) fn next_untracked(session: &Value) -> u64 {
    session
        .pointer("/metadata/untracked_runs")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1
}

/// What the door did, for the hook.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome {
    Nothing,
    Untracked {
        session: Option<String>,
        count: Option<u64>,
    },
    Linked {
        run: String,
    },
    /// A definition this session never loaded: refused before the
    /// claim, so no run is filed for an agent that cannot start.
    Refused {
        missing: Vec<String>,
    },
    /// A different launch record already stands on the run: the call
    /// was denied rather than started (re-review 211cbae4 N2).
    Contradicted {
        run: String,
    },
    /// The dispatch refused after its claim: the call was denied, then
    /// the run (when one was filed) ended and the step released (design
    /// 11b9d856). `ended` and `released` are what READ BACK (review
    /// 6cc2ab86): false when a write was refused, when the hook had not
    /// said its stdout reaches the harness, or when no id named the run
    /// and the claim was kept — in the last two nothing was tried.
    Denied {
        packet: String,
        run: Option<String>,
        ended: bool,
        released: bool,
    },
    Dispatched(Dispatched),
}

/// The hook's answer onto `out`, flushed. A write that fails is an
/// error, never a panic (`print!` panics on a closed stdout, backlog
/// 7fd39d1b) — and for a deny it is the one fact the release after it
/// waits on (design 11b9d856).
fn answer_on(out: &mut (dyn std::io::Write + Send), answer: &Value) -> Result<()> {
    write!(out, "{answer}")
        .and_then(|()| out.flush())
        .context("writing the hook's answer to stdout")
}

/// The verb against an explicit base — the seam the wire tests go
/// through. `session` is the work-session packet, when the hook has one;
/// `out` is where the hook's answer is written (stdout, in [`run`]), and
/// `direct` whether the hook said that stdout is the harness's own
/// ([`HOOK_STDOUT_ENV`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn from_hook_at(
    http: &crate::machine_http::MachineClient,
    base: &str,
    repo: &Path,
    input: &Value,
    session: Option<&str>,
    actor: &str,
    owner: &str,
    host: &str,
    definitions: Option<&Path>,
    out: &mut (dyn std::io::Write + Send),
    direct: bool,
) -> Result<Outcome> {
    use reqwest::Method;
    let api_at = |method: Method, path: String, body: Option<Value>| {
        let signature = crate::identity::Signature::As(actor.to_string());
        async move { crate::sor_client::api_at_signed(http, base, method, &path, body, signature).await }
    };
    match parse(input) {
        Parsed::NotADispatch { why } => {
            eprintln!("boss dispatch --from-hook: nothing to record — {why}");
            Ok(Outcome::Nothing)
        }
        Parsed::Untracked => {
            let Some(session) = session else {
                eprintln!(
                    "boss dispatch --from-hook: the prompt names no packet and the hook has no \
                     session — an untracked run, uncounted"
                );
                return Ok(Outcome::Untracked {
                    session: None,
                    count: None,
                });
            };
            let row = api_at(Method::GET, format!("/api/jobs/{session}"), None)
                .await?
                .with_context(|| format!("the session {session} read returned no body"))?;
            let count = next_untracked(&row);
            api_at(
                Method::PATCH,
                format!("/api/jobs/{session}/metadata"),
                Some(json!({ "untracked_runs": count })),
            )
            .await
            .with_context(|| format!("counting an untracked run on session {session}"))?;
            eprintln!(
                "boss dispatch --from-hook: the prompt names no packet — untracked run {count} on \
                 session {}",
                &session[..8.min(session.len())]
            );
            Ok(Outcome::Untracked {
                session: Some(session.to_string()),
                count: Some(count),
            })
        }
        Parsed::ExistingRun { run } => {
            // The HOST is re-stated with the session (backlog 5d1b64b3):
            // the cluster observer ends a run whose host pod is gone, so
            // a prompt printed on a pod that has since rolled and pasted
            // here must say where the agent is starting now, or a live
            // run is ended as dead within one observer pass.
            // The session goes with its source (review 08686447): a run
            // the shell filed as `shell` and the hook now relinks
            // carries the hook's packet, and must say so.
            let mut link = json!({ "host": host });
            if let Some(session) = session {
                crate::dispatch_session::Linked {
                    session: session.to_string(),
                    source: crate::dispatch_session::Source::Hook,
                    // The hook reads a Claude Code payload and observed no
                    // shell family; the null deletes a stale shell one
                    // through the merge door (backlog 5c58d393, S2).
                    namespace: None,
                }
                .record(&mut link);
            }
            api_at(
                Method::PATCH,
                format!("/api/jobs/{run}/metadata"),
                Some(link),
            )
            .await
            .with_context(|| format!("linking run {run} to host {host}"))?;
            eprintln!(
                "boss dispatch --from-hook: the prompt carries run {} already — linked, not refiled",
                &run[..8]
            );
            // This call is the run's launch too, unrewritten: its model,
            // as the call carries it, goes on the record — refused by
            // the writer when the run has already begun (backlog
            // e6b05dd6).
            let call = input.get("tool_input").cloned().unwrap_or(Value::Null);
            if let Some(deny) = record_the_call(&api_at, &run, &call, actor).await {
                answer_on(out, &deny)?;
                return Ok(Outcome::Contradicted { run });
            }
            eprintln!("{RUN_LINE_PREFIX}{run}");
            Ok(Outcome::Linked { run })
        }
        Parsed::Packet { packet_ref } => {
            // BEFORE the claim (backlog e1c4dc93): a definition this
            // session never loaded fails the Agent call whatever we
            // do, and dispatching first would leave the step claimed
            // and a run filed behind a builder that never started.
            let missing = crate::dispatch::unloaded_for_session(repo, definitions);
            if !missing.is_empty() {
                let answer = refusal(&missing);
                eprintln!(
                    "boss dispatch --from-hook: this session never loaded {} — refused, nothing \
                     claimed and no run filed; restart the session",
                    missing.join(", ")
                );
                answer_on(out, &answer)?;
                return Ok(Outcome::Refused { missing });
            }
            let prompt = input
                .pointer("/tool_input/prompt")
                .and_then(Value::as_str)
                .unwrap_or("");
            let dispatched = match dispatch_at(
                http,
                base,
                repo,
                &packet_ref,
                None,
                None,
                &Overrides::default(),
                false,
                actor,
                owner,
                host,
                BriefSource::Handed { prompt, session },
            )
            .await
            {
                Ok(dispatched) => dispatched,
                // Refused AFTER the claim: deny, then end and release
                // (design 11b9d856). Any other refusal came before the
                // claim and the call goes ahead unrecorded, as ever — a
                // hook that blocked on an API outage would make every
                // session depend on the API.
                Err(e) => {
                    return match e.downcast::<crate::dispatch::HandedRefusal>() {
                        Ok(refused) => {
                            let door = crate::dispatch::HandBackDoor { http, base };
                            deny_then_release(door, out, direct, refused).await
                        }
                        Err(e) => Err(e),
                    };
                }
            };
            eprintln!("{RUN_LINE_PREFIX}{}", dispatched.run_id);
            let answer = updated_input(
                input,
                &dispatched.prompt,
                dispatched.subagent_type.as_deref(),
                dispatched.isolation,
            );
            // The call it hands back is the launch: its model goes on the
            // record before the agent exists (backlog e6b05dd6).
            if let Some(deny) = record_the_call(
                &api_at,
                &dispatched.run_id,
                &answer["hookSpecificOutput"]["updatedInput"],
                actor,
            )
            .await
            {
                answer_on(out, &deny)?;
                return Ok(Outcome::Contradicted {
                    run: dispatched.run_id,
                });
            }
            answer_on(out, &answer)?;
            Ok(Outcome::Dispatched(dispatched))
        }
    }
}

/// `boss dispatch <session|-> --from-hook`: stdin is the hook's
/// payload. The hook script owns the exit code the operator sees — it
/// exits 0 whatever this verb answers — so a refusal here is a stderr
/// line in the journal, never a blocked Agent call. The calls this door
/// stops, it stops with a deny on stdout (a definition never loaded,
/// a contradicted launch, a refusal after the claim).
pub async fn run(session: String) -> Result<()> {
    let input: Value = {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .context("reading the hook payload from stdin")?;
        serde_json::from_str(&text).context("the hook payload is not JSON")?
    };
    let session = (session != "-" && !session.trim().is_empty()).then_some(session);
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let repo = crate::brief::repo_root()?;
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;
    let owner = crate::owner::for_filing_at(&base).await;
    let host = crate::prove::host();
    // `session-start.sh` wrote this at the one moment Claude Code
    // reads the definitions directory (backlog e1c4dc93); unset, the
    // door knows nothing about the session and refuses nothing.
    let definitions = std::env::var(crate::dispatch::SESSION_DEFINITIONS_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(std::path::PathBuf::from);
    // ...unless the name was lost behind the isolation door (c02f30c5):
    // then "unknown" is a dropped name, and refusing is the only way the
    // refusal above is still running.
    if let Some(deny) = lost_snapshot_refusal(
        &input,
        definitions.is_some(),
        crate::door_env::isolation_forwards(),
    ) {
        eprintln!(
            "boss dispatch --from-hook: {} did not arrive behind the isolation door — refused, \
             nothing claimed and no run filed (backlog c02f30c5)",
            crate::dispatch::SESSION_DEFINITIONS_ENV
        );
        answer_on(&mut std::io::stdout(), &deny)?;
        return Ok(());
    }
    from_hook_at(
        &crate::sor_client::machine_client()?,
        &base,
        &repo,
        &input,
        session.as_deref(),
        &actor,
        &owner,
        &host,
        definitions.as_deref(),
        &mut std::io::stdout(),
        std::env::var(HOOK_STDOUT_ENV).as_deref() == Ok("1"),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
    const PACKET: &str = "da925366-cce4-4bff-ac0b-c1e88ac6023c";

    fn call(prompt: &str) -> Value {
        json!({
            "session_id": "s-1", "cwd": "/work/boss", "hook_event_name": "PreToolUse",
            "tool_name": "Agent", "tool_use_id": "toolu_01",
            "tool_input": { "prompt": prompt, "description": "build", "subagent_type": "claude" },
        })
    }

    /// The three prompt shapes the operator writes, and the one `boss
    /// dispatch` writes.
    #[test]
    fn the_prompt_names_a_packet_a_run_or_nothing() {
        // Shape 1: a `Packet:` line, full uuid or short.
        let p = format!("You are a builder.\nPacket: {PACKET}\nRead RULES.md first.");
        assert_eq!(
            parse(&call(&p)),
            Parsed::Packet {
                packet_ref: PACKET.into()
            }
        );
        let p = "Build this.\n  Packet: da925366 (backlog)\n";
        assert_eq!(
            parse(&call(p)),
            Parsed::Packet {
                packet_ref: "da925366".into()
            }
        );
        // Shape 2: the brief path, as the briefing prompt spells it.
        let p = "Read …/scratchpad/builders/RULES.md FULLY first, then your brief at \
                 /tmp/claude-0/-work-boss/e9c8a14d/scratchpad/builders/da925366/brief.txt \
                 (the packet's detail is the spec).";
        assert_eq!(
            parse(&call(p)),
            Parsed::Packet {
                packet_ref: "da925366".into()
            }
        );
        // The RULES.md path is not a packet, and a short token that is
        // not hex is not one either.
        let p = "Read /x/builders/RULES.md and /x/builders/notes/brief.txt";
        assert_eq!(parse(&call(p)), Parsed::Untracked);
        // Shape 3: nothing named — a helper agent, an explore.
        assert_eq!(
            parse(&call("Find where the yard reads gate-runs.")),
            Parsed::Untracked
        );
        // Shape 4: `boss dispatch`'s own run section, pasted by hand.
        let p = format!(
            "== THE PACKET ==\nPacket: {PACKET}\n\n== THE RUN ==\n\nYour run is agent-run {RUN} \
             (profile `builder`, model opus-5[1m], budget $5, effort high).\n"
        );
        assert_eq!(parse(&call(&p)), Parsed::ExistingRun { run: RUN.into() });
    }

    /// THE RUN IS THE ONE THE PROMPT SAYS IS ITS OWN (review fd7f1030 F2).
    /// The hook now writes an immutable launch record onto the run it
    /// reads here, so a prompt that merely MENTIONS another run — a
    /// review naming the builder's run, a rework quoting an earlier one —
    /// must not be read as that run's launch: it would pre-empt the real
    /// launcher's record and re-point that run's host. Only the run
    /// section's own sentence, `Your run is agent-run <id>`, names the
    /// run, and the last one stands, since a brief can quote an earlier
    /// prompt above its own run section.
    #[test]
    fn only_the_prompts_own_run_sentence_names_its_run() {
        const OTHER: &str = "0bf3c2d1-aaaa-4bbb-8ccc-0123456789ab";
        // Mentioned, never claimed: not this call's run.
        let p = format!("Review the car built by agent-run {OTHER} and report.");
        assert_eq!(parse(&call(&p)), Parsed::Untracked);
        let p = format!("Packet: {PACKET}\nThe builder (agent-run {OTHER}, green) asks for this.");
        assert_eq!(
            parse(&call(&p)),
            Parsed::Packet {
                packet_ref: PACKET.into()
            }
        );
        // The sentence, wherever punctuation ends it: the executor
        // adapter's `…agent-run <id>.` and a coordinator's pointer prompt
        // `…agent-run <id> (item …). Your full brief is the file …`.
        for p in [
            format!("== EXECUTOR ADAPTER ==\nYour run is agent-run {RUN}.\n"),
            format!(
                "Your run is agent-run {RUN} (item e6b05dd6, car 1b944a52). Your full brief is \
                 the file /x/scratchpad/p-e6b0-rw.txt"
            ),
            format!("Your run is agent-run {RUN}, briefed in /x/brief.txt"),
        ] {
            assert_eq!(
                parse(&call(&p)),
                Parsed::ExistingRun { run: RUN.into() },
                "{p}"
            );
        }
        // A quoted earlier prompt above this one's own run section: the
        // last sentence is the run.
        let p = format!(
            "Earlier prompt, quoted: \"Your run is agent-run {OTHER}.\"\n\n== THE RUN ==\nYour \
             run is agent-run {RUN} (profile `builder`)."
        );
        assert_eq!(parse(&call(&p)), Parsed::ExistingRun { run: RUN.into() });
    }

    #[test]
    fn only_a_top_level_agent_call_is_a_dispatch() {
        let mut bash = call("Packet: da925366");
        bash["tool_name"] = json!("Bash");
        assert!(matches!(parse(&bash), Parsed::NotADispatch { .. }));
        let mut nested = call("Packet: da925366");
        nested["agent_id"] = json!("a4d2c8f1");
        assert!(matches!(parse(&nested), Parsed::NotADispatch { why } if why.contains("subagent")));
        let mut no_input = call("");
        no_input["tool_input"] = json!({});
        assert_eq!(parse(&no_input), Parsed::Untracked);
    }

    /// The hook's answer keeps every other input key and replaces the
    /// prompt; the count reads absent as zero.
    /// The refusal is the hook's own stdout answer: a PreToolUse deny
    /// whose reason names every definition the session is missing and
    /// the one act that repairs it (backlog e1c4dc93).
    #[test]
    fn the_refusal_names_the_definition_and_the_restart() {
        let out = refusal(&["effort-high".to_string(), "effort-low".to_string()]);
        let hs = &out["hookSpecificOutput"];
        assert_eq!(hs["hookEventName"], "PreToolUse");
        assert_eq!(hs["permissionDecision"], "deny");
        let why = hs["permissionDecisionReason"].as_str().expect("a reason");
        assert!(why.contains("effort-high"), "{why}");
        assert!(why.contains("effort-low"), "{why}");
        assert!(why.contains("Restart"), "{why}");
        assert!(why.contains("e1c4dc93"), "{why}");
        assert!(
            why.contains("nothing was claimed") || why.contains("Nothing was claimed"),
            "{why}"
        );
    }

    /// Backlog c02f30c5 (found 2026-10-18 building 19dbaab9). The hook
    /// names the snapshot on EVERY call (`agent-start.sh` exports it
    /// unconditionally), so a dispatch that arrives without the name lost
    /// it in transit — and with isolation on, the hook's `boss` IS the
    /// published door, which dropped it. "Unknown is never a refusal" was
    /// written for a door that carried the name; behind one that lost it,
    /// passing meant the unloaded-definitions refusal never ran at all.
    /// So: refused, before the claim, saying which name and why. Without
    /// isolation — a hand-run verb — the unknown still passes.
    #[test]
    fn a_snapshot_name_lost_behind_the_isolation_door_is_refused_not_passed() {
        let packet = call(&format!("Packet: {PACKET}"));
        let deny = lost_snapshot_refusal(&packet, false, true)
            .expect("a packet dispatched behind the door with no snapshot name is refused");
        let hs = &deny["hookSpecificOutput"];
        assert_eq!(hs["hookEventName"], "PreToolUse");
        assert_eq!(hs["permissionDecision"], "deny");
        let why = hs["permissionDecisionReason"].as_str().expect("a reason");
        for needed in [
            crate::dispatch::SESSION_DEFINITIONS_ENV,
            "infra/dev/control-tools.py",
            "c02f30c5",
            "Nothing was claimed",
        ] {
            assert!(why.contains(needed), "{needed}: {why}");
        }
        // The name arrived: the snapshot check itself judges the call.
        assert_eq!(lost_snapshot_refusal(&packet, true, true), None);
        // No isolation: nothing is known, and an unknown still passes.
        assert_eq!(lost_snapshot_refusal(&packet, false, false), None);
        // Only a dispatch is checked against the snapshot; an untracked
        // call or a pasted run is never refused for it.
        let untracked = call("Find where the yard reads gate-runs.");
        assert_eq!(lost_snapshot_refusal(&untracked, false, true), None);
        let pasted = call(&format!("Your run is agent-run {RUN}."));
        assert_eq!(lost_snapshot_refusal(&pasted, false, true), None);
    }

    #[test]
    fn the_updated_input_keeps_the_calls_other_keys() {
        let out = updated_input(
            &call("Packet: da925366"),
            "Packet: da925366\n== THE RUN ==",
            None,
            None,
        );
        let ti = &out["hookSpecificOutput"]["updatedInput"];
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(ti["prompt"], "Packet: da925366\n== THE RUN ==");
        assert_eq!(ti["description"], "build");
        // No definition in this tree: the caller's own type stands.
        assert_eq!(ti["subagent_type"], "claude");

        // The declared effort SELECTS the CPU: the door that rewrites
        // the prompt names the definition on the call (e720dd00).
        let named = updated_input(&call("Packet: da925366"), "p", Some("effort-high"), None);
        let ti = &named["hookSpecificOutput"]["updatedInput"];
        assert_eq!(ti["subagent_type"], "effort-high");
        assert_eq!(ti["description"], "build");
        assert_eq!(ti["prompt"], "p");

        // The lane decides the isolation (65cea113). A step-lane run
        // drops the operator's `isolation`, so no worktree guard
        // stands between an analyst and a heredoc; a car-lane run gets
        // one whether or not the operator typed it; unknown leaves the
        // call as it came.
        let mut isolated = call("Packet: da925366");
        isolated["tool_input"]["isolation"] = json!("worktree");
        let shared = updated_input(&isolated, "p", None, Some(Isolation::Shared));
        let ti = &shared["hookSpecificOutput"]["updatedInput"];
        assert!(ti.get("isolation").is_none(), "{ti}");
        assert_eq!(ti["description"], "build");
        let built = updated_input(&call("p"), "p", None, Some(Isolation::Worktree));
        assert_eq!(
            built["hookSpecificOutput"]["updatedInput"]["isolation"],
            "worktree"
        );
        let kept = updated_input(&isolated, "p", None, None);
        assert_eq!(
            kept["hookSpecificOutput"]["updatedInput"]["isolation"],
            "worktree"
        );

        assert_eq!(next_untracked(&json!({ "metadata": {} })), 1);
        assert_eq!(
            next_untracked(&json!({ "metadata": { "untracked_runs": 4 } })),
            5
        );
    }

    #[test]
    fn selecting_a_definition_controls_its_model_despite_a_caller_override() {
        let mut input = call("Packet: da925366");
        input["tool_input"]["model"] = json!("sonnet");
        let selected = updated_input(&input, "p", Some("effort-high"), None);
        assert_eq!(
            selected["hookSpecificOutput"]["updatedInput"]["model"],
            boss_jobs::agent_spec::DEFINITION_MODEL
        );
        let untouched = updated_input(&input, "p", None, None);
        assert_eq!(
            untouched["hookSpecificOutput"]["updatedInput"]["model"],
            "sonnet"
        );
    }
}

// ---------------------------------------------------------------------
// The wire: the same in-memory jobs API shape `dispatch.rs` tests
// against, for the three outcomes that write.
// ---------------------------------------------------------------------
#[cfg(test)]
mod wire_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const PACKET: &str = "39d0b528-ff69-4cb8-ba82-408b641da66c";
    const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";
    const SESSION: &str = "7a1e2b3c-0000-4000-8000-00000000abcd";

    type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

    async fn stub() -> (String, Calls) {
        let (base, calls, _) = stub_seeded(None).await;
        (base, calls)
    }

    /// The stub, holding `seed` as the run [`RUN`] from the start — a
    /// run `boss dispatch` filed before the Agent call carried it — and
    /// handing back the run it keeps.
    async fn stub_seeded(seed: Option<Value>) -> (String, Calls, Arc<Mutex<Option<Value>>>) {
        stub_with_cars(
            seed,
            ("200 OK", json!({ "total": 0, "data": [] }).to_string()),
        )
        .await
    }

    /// The stub, answering the closing-car listing (`GET /api/jobs`,
    /// [`crate::dispatch::cars_for_item_query`]) with `cars`. A backlog
    /// build is admitted only once that listing answers (70192032), so
    /// every other test reads it as an empty answer; until 6caa1b59 the
    /// listing fell to the unstubbed 404 and the hook refused there.
    async fn stub_with_cars(
        seed: Option<Value>,
        cars: (&'static str, String),
    ) -> (String, Calls, Arc<Mutex<Option<Value>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let run: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(seed));
        let kept = run.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 65536];
                let mut want = None;
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if want.is_none()
                        && let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        want = Some(end + 4 + len);
                    }
                    if want.is_some_and(|w| buf.len() >= w) {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let mut words = text.split_whitespace();
                let method = words.next().unwrap_or("GET").to_string();
                let target = words.next().unwrap_or("/").to_string();
                let body: Value = text
                    .split("\r\n\r\n")
                    .nth(1)
                    .and_then(|b| serde_json::from_str(b).ok())
                    .unwrap_or(Value::Null);
                log.lock()
                    .unwrap()
                    .push((method.clone(), target.clone(), body.clone()));
                let path = target.split('?').next().unwrap_or("").to_string();
                let (status, resp): (&str, String) = match (method.as_str(), path.as_str()) {
                    ("GET", p) if p == format!("/api/jobs/{PACKET}") => (
                        "200 OK",
                        json!({
                            "id": PACKET, "kind": "backlog-item", "title": "Shop floor",
                            "status": "open", "priority": "standard", "opened_on": "2026-09-18",
                            "metadata": { "detail": "Decided as proposed." },
                            "steps": [
                                { "id": "s-build", "spec_slug": "build", "status": "ready",
                                  "title": "Build the change",
                                  "metadata": { "authority_role": "platform-admin",
                                    "agent_profile": "builder", "agent_model": "opus-5[1m]",
                                    "agent_budget_usd": 5, "agent_effort": "high" } },
                            ],
                        })
                        .to_string(),
                    ),
                    ("GET", p) if p == format!("/api/jobs/{SESSION}") => (
                        "200 OK",
                        json!({ "id": SESSION, "kind": "work-session", "status": "open",
                                "metadata": { "actor": "emp-david", "untracked_runs": 2 } })
                        .to_string(),
                    ),
                    ("POST", p) if p.ends_with("/claim") => {
                        ("200 OK", json!({ "status": "active" }).to_string())
                    }
                    ("POST", p) if p.ends_with("/metadata/records") => {
                        crate::dispatch::stub_record(&run, RUN, p, &body)
                    }
                    ("POST", "/api/jobs") => {
                        let mut filed = body.clone();
                        filed["id"] = json!(RUN);
                        filed["steps"] = json!([
                            { "id": "run-claimed", "spec_slug": "claimed", "status": "completed", "metadata": {} },
                            { "id": "run-briefed", "spec_slug": "briefed", "status": "ready", "metadata": {} },
                            { "id": "run-building", "spec_slug": "building", "status": "pending", "metadata": {} },
                        ]);
                        *run.lock().unwrap() = Some(filed);
                        ("201 Created", json!({ "id": RUN }).to_string())
                    }
                    ("GET", p) if p == format!("/api/jobs/{RUN}") => {
                        match run.lock().unwrap().clone() {
                            Some(r) => ("200 OK", r.to_string()),
                            None => ("404 Not Found", "no such job".into()),
                        }
                    }
                    // The merge door stores what it is sent: dispatch
                    // reads `briefed`'s field back (backlog e381689d).
                    ("PATCH", p) => {
                        crate::dispatch::stub_merge(&run, RUN, p, &body);
                        ("204 No Content", String::new())
                    }
                    // The run's Building, placed with the session's
                    // registered agent and read back (review fb32661d).
                    ("GET", "/api/jobs") => (cars.0, cars.1.clone()),
                    ("GET", "/api/agents") => (
                        "200 OK",
                        json!({ "total": 1, "data": [
                            { "id": "agent-claude", "aliases": ["emp-david"] },
                        ] })
                        .to_string(),
                    ),
                    ("PUT", p) => {
                        crate::dispatch::wire_tests::kept_placement(&run, RUN, "PUT", p, &body)
                            .unwrap_or_else(|| ("204 No Content", String::new()))
                    }
                    _ => ("404 Not Found", format!("unstubbed {method} {target}")),
                };
                let out = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        (format!("http://{addr}"), calls, kept)
    }

    fn repo() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .expect("the workspace root is above this crate")
    }

    fn call(prompt: &str) -> Value {
        json!({
            "session_id": "s-1", "cwd": "/work/boss/.claude/worktrees/agent-x",
            "hook_event_name": "PreToolUse", "tool_name": "Agent", "tool_use_id": "toolu_01",
            "tool_input": { "prompt": prompt, "description": "build" },
        })
    }

    async fn go(base: &str, input: &Value, session: Option<&str>) -> Outcome {
        go_with(base, input, session, None).await
    }

    async fn go_with(
        base: &str,
        input: &Value,
        session: Option<&str>,
        definitions: Option<&std::path::Path>,
    ) -> Outcome {
        from_hook_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            input,
            session,
            "emp-david",
            "emp-david",
            "boss-dev-0",
            definitions,
            &mut Vec::new(),
            true,
        )
        .await
        .expect("the door answers")
    }

    /// A prompt naming a packet is dispatched as the hand verb does it —
    /// claim, file, brief — with the prompt as the brief, the session on
    /// the run, and the run section handed back for the tool's input.
    #[tokio::test]
    async fn a_packet_in_the_prompt_is_dispatched_with_the_prompt_as_its_brief() {
        let (base, calls) = stub().await;
        let prompt = format!("You are a builder.\nPacket: {PACKET}\nStop and report per rule 8.");
        let out = go(&base, &call(&prompt), Some(SESSION)).await;
        let Outcome::Dispatched(d) = out else {
            panic!("{out:?}");
        };
        assert_eq!(d.run_id, RUN);
        assert!(d.prompt.starts_with(&prompt), "the brief IS the prompt");
        assert!(
            d.prompt.contains(&format!("export BOSS_AGENT_RUN={RUN}")),
            "and the run section follows it"
        );
        // End to end (e720dd00): the block declares effort high, so the
        // definition this checkout holds for `high` is what the call is
        // rewritten to name — the declaration selecting the CPU.
        assert_eq!(
            d.subagent_type.as_deref(),
            Some("effort-high"),
            "the declared effort selects the definition"
        );
        assert!(
            d.prompt.contains("subagent_type effort-high"),
            "{}",
            d.prompt
        );
        // The step declares `builder`, whose document's lane is `car`:
        // the run is worktree-isolated (65cea113).
        assert_eq!(d.isolation, Some(crate::dispatch::Isolation::Worktree));
        let calls = calls.lock().unwrap().clone();
        let filed = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/api/jobs")
            .map(|(_, _, b)| b.clone())
            .expect("a run was filed");
        assert_eq!(filed["metadata"]["brief"], prompt);
        assert_eq!(filed["metadata"]["session"], SESSION);
        // The hook handed it, and the run says so (review 08686447).
        assert_eq!(
            filed["metadata"][crate::dispatch_session::SESSION_SOURCE_KEY],
            "hook"
        );
        assert_eq!(filed["metadata"]["packet"], PACKET);
        assert_eq!(filed["metadata"]["model"], "opus-5[1m]");
        assert!(
            calls
                .iter()
                .any(|(m, p, _)| m == "POST"
                    && *p == format!("/api/jobs/{PACKET}/steps/s-build/claim")),
            "the claim came first"
        );
        assert!(
            calls.iter().any(|(m, p, b)| m == "PUT"
                && *p == format!("/api/jobs/{RUN}/steps/run-briefed")
                && b["status"] == "completed"),
            "briefed is completed"
        );
        // THE LAUNCH ON THE RECORD (backlog e6b05dd6): the model the
        // call it hands back carries — the definition's `opus`, which the
        // harness resolves — as a first record on the run's Building,
        // signed by the actor running the hook.
        let record = calls
            .iter()
            .find(|(m, p, _)| {
                m == "POST" && *p == format!("/api/jobs/{RUN}/steps/run-building/metadata/records")
            })
            .map(|(_, _, b)| b.clone())
            .expect("the launch was recorded");
        assert_eq!(
            record,
            json!({ "key": boss_jobs::car_release::LAUNCHED_MODEL_KEY, "expected_absence": true,
                    "value": { "model": boss_jobs::agent_spec::DEFINITION_MODEL,
                               "via": VIA_AGENT_TOOL, "launched_by": "emp-david",
                               "subagent_type": "effort-high" } })
        );
    }

    /// AN UNREAD CLOSING-CAR LISTING ADMITS NO BUILD (70192032,
    /// 6caa1b59). A closed run's build claim is released while its
    /// closing car rides the dock, so the car, read through this
    /// listing, is what keeps a second build off the item; a listing
    /// that does not answer is not "no car". The hook's dispatch refuses
    /// before the claim, and nothing is written.
    #[tokio::test]
    async fn an_unread_closing_car_listing_refuses_the_build_before_the_claim() {
        let (base, calls, run) = stub_with_cars(
            None,
            ("503 Service Unavailable", "upstream unavailable".into()),
        )
        .await;
        let out = from_hook_at(
            &crate::sor_client::machine_client().unwrap(),
            &base,
            &repo(),
            &call(&format!("Packet: {PACKET}")),
            Some(SESSION),
            "emp-david",
            "emp-david",
            "boss-dev-0",
            None,
            &mut Vec::new(),
            true,
        )
        .await;
        assert!(
            !matches!(out, Ok(Outcome::Dispatched(_))),
            "an unread listing admits no build: {out:?}"
        );
        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(m, t, _)| m == "GET" && t.starts_with("/api/jobs?")),
            "the closing-car listing was asked: {calls:?}"
        );
        assert!(
            calls.iter().all(|(m, _, _)| m == "GET"),
            "nothing is claimed, filed or written: {calls:?}"
        );
        assert!(run.lock().unwrap().is_none(), "no run filed");
    }

    /// A session that never loaded the definition is refused HERE,
    /// before anything is written (backlog e1c4dc93). Claude Code
    /// reads `.claude/agents/*.md` once, at session start; a car that
    /// adds one lands under a session already running, and the hook
    /// would then name a `subagent_type` that session cannot load.
    /// Measured live 2026-09-22: the harness answers `Agent type
    /// 'effort-ultra-nonexistent' not found. Available agents: …` —
    /// loud, immediate, never a silent fallback — so what the raw
    /// failure costs is not the diagnosis but the RESIDUE, a step
    /// claimed and a run filed for an agent that never started. The
    /// door refuses first and says what repairs it.
    #[tokio::test]
    async fn a_session_that_never_loaded_the_definition_is_refused_before_the_claim() {
        let dir = boss_testing::scratch_dir("dispatch-hook-definitions");
        let snapshot = dir.join("definitions");
        // This session loaded the general agents and none of the
        // effort definitions — it started before the car that added
        // them, exactly the packet's case.
        std::fs::write(&snapshot, "claude\ngeneral-purpose\n").expect("write the snapshot");

        let (base, calls) = stub().await;
        let out = go_with(
            &base,
            &call(&format!("Packet: {PACKET}")),
            Some(SESSION),
            Some(snapshot.as_path()),
        )
        .await;
        let Outcome::Refused { missing, .. } = &out else {
            panic!("{out:?}");
        };
        assert!(missing.iter().any(|m| m == "effort-high"), "{missing:?}");
        assert!(
            calls.lock().unwrap().is_empty(),
            "nothing is claimed and no run is filed: {:?}",
            calls.lock().unwrap()
        );

        // The same session once it has been restarted: the snapshot
        // holds the definitions, and the dispatch proceeds.
        std::fs::write(
            &snapshot,
            "claude\neffort-low\neffort-medium\neffort-high\n",
        )
        .expect("rewrite the snapshot");
        let (base, _calls) = stub().await;
        let out = go_with(
            &base,
            &call(&format!("Packet: {PACKET}")),
            Some(SESSION),
            Some(snapshot.as_path()),
        )
        .await;
        assert!(matches!(out, Outcome::Dispatched(_)), "{out:?}");

        // No snapshot at all — a hand-run verb, or a session older
        // than the hook that writes one — is never refused.
        let (base, _calls) = stub().await;
        let out = go_with(
            &base,
            &call(&format!("Packet: {PACKET}")),
            Some(SESSION),
            None,
        )
        .await;
        assert!(matches!(out, Outcome::Dispatched(_)), "{out:?}");
    }

    /// A pasted `boss dispatch` prompt links the run it names to the
    /// session and files nothing — and re-states the HOST the agent is
    /// being launched on, because the cluster observer ends a run whose
    /// host pod is gone (backlog 5d1b64b3): a prompt printed on a pod
    /// that has since rolled and pasted on its successor is a live run,
    /// and only this write says so.
    #[tokio::test]
    async fn a_prompt_carrying_a_run_is_linked_not_refiled() {
        let (base, calls) = stub().await;
        let prompt = format!("== THE RUN ==\nYour run is agent-run {RUN} (profile `builder`).");
        let out = go(&base, &call(&prompt), Some(SESSION)).await;
        assert_eq!(out, Outcome::Linked { run: RUN.into() });
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls[0].0, "PATCH");
        assert_eq!(calls[0].1, format!("/api/jobs/{RUN}/metadata"));
        // The link names its source too: a run the shell filed and the
        // hook then linked carries the HOOK's session, so the source
        // beside it must say hook, not the shell's (review 08686447) —
        // and the shell's family, which the hook did not observe, is
        // deleted by the merge door's null (backlog 5c58d393, S2).
        assert_eq!(
            calls[0].2,
            json!({ "session": SESSION, "session_source": "hook",
                    "session_namespace": null, "host": "boss-dev-0" })
        );
        // A run this stub cannot read records no launch, and is still
        // linked: the record is never the call's refusal.
        assert!(
            !calls.iter().any(|(m, _, _)| m == "POST"),
            "nothing filed, nothing recorded: {calls:?}"
        );

        // No session: the host is still where the agent starts.
        let (base, calls) = stub().await;
        let out = go(&base, &call(&prompt), None).await;
        assert_eq!(out, Outcome::Linked { run: RUN.into() });
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls[0].2, json!({ "host": "boss-dev-0" }));
    }

    /// THE PASTED RUN'S LAUNCH IS ON THE RECORD TOO (backlog e6b05dd6):
    /// the Agent call that carries a run `boss dispatch` printed is that
    /// run's launch, so the model the call carries — here the
    /// definition named and no model, the shape an operator types — is
    /// written as the run's first record. But only for a run that has
    /// not begun: a prompt that merely names a run already working is
    /// not its launch, and a first record cannot be taken back.
    #[tokio::test]
    async fn a_pasted_runs_launch_is_recorded_only_before_the_run_begins() {
        let prompt = format!("== THE RUN ==\nYour run is agent-run {RUN} (profile `builder`).");
        let mut input = call(&prompt);
        input["tool_input"]["subagent_type"] = json!("effort-high");
        let filed = |building: &str| {
            json!({ "id": RUN, "kind": "agent-run", "metadata": {},
                    "steps": [{ "id": "run-building", "spec_slug": "building",
                                "status": building, "metadata": {} }] })
        };

        let (base, _calls, run) = stub_seeded(Some(filed("ready"))).await;
        let out = go(&base, &input, Some(SESSION)).await;
        assert_eq!(out, Outcome::Linked { run: RUN.into() });
        let kept = run.lock().unwrap().clone().unwrap();
        assert_eq!(
            kept["steps"][0]["metadata"][boss_jobs::car_release::LAUNCHED_MODEL_KEY],
            json!({ "model": null, "via": VIA_AGENT_TOOL, "launched_by": "emp-david",
                    "subagent_type": "effort-high" }),
            "{kept}"
        );

        // Claimed once and released back to Ready is begun too
        // (re-review 211cbae4 B1): no record is attempted.
        let mut released = filed("ready");
        released["steps"][0]["metadata"] =
            json!({ boss_jobs::records_before_claim::CLAIMED_KEY: "2026-10-10T00:00:00Z" });
        let (base, calls, _run) = stub_seeded(Some(released)).await;
        let out = go(&base, &input, Some(SESSION)).await;
        assert_eq!(out, Outcome::Linked { run: RUN.into() });
        assert!(
            !calls.lock().unwrap().iter().any(|(m, _, _)| m == "POST"),
            "a released run gets no launch record"
        );

        for begun in ["active", "completed"] {
            let (base, calls, run) = stub_seeded(Some(filed(begun))).await;
            let out = go(&base, &input, Some(SESSION)).await;
            assert_eq!(out, Outcome::Linked { run: RUN.into() }, "{begun}");
            assert!(
                !calls.lock().unwrap().iter().any(|(m, _, _)| m == "POST"),
                "{begun}: a run that has begun gets no launch record"
            );
            let kept = run.lock().unwrap().clone().unwrap();
            assert!(
                kept["steps"][0]["metadata"]
                    .get(boss_jobs::car_release::LAUNCHED_MODEL_KEY)
                    .is_none(),
                "{begun}"
            );
        }
    }

    /// A DIFFERENT LAUNCH ALREADY ON THE RECORD REFUSES THE CALL (re-review
    /// 211cbae4 N2). Anyone signing as the launcher's agent could write
    /// `launch.model` on a Ready Building first, the door keeps the first
    /// write, and the hook used to print one stderr line and start the
    /// agent anyway — its release then believed the squatter. Now the
    /// call is denied, naming the stored record, and nothing is written.
    /// The SAME record already there is this launch replayed, and goes on.
    #[tokio::test]
    async fn a_contradicting_launch_record_refuses_the_call() {
        let prompt = format!("== THE RUN ==\nYour run is agent-run {RUN} (profile `builder`).");
        let mut input = call(&prompt);
        input["tool_input"]["subagent_type"] = json!("effort-high");
        let held = |launch: Value| {
            json!({ "id": RUN, "kind": "agent-run", "metadata": {},
                    "steps": [{ "id": "run-building", "spec_slug": "building",
                                "status": "ready",
                                "metadata": { boss_jobs::car_release::LAUNCHED_MODEL_KEY: launch } }] })
        };

        let squat = json!({ "model": "opus-5-5", "via": "argv", "launched_by": "emp-david" });
        let (base, calls, run) = stub_seeded(Some(held(squat.clone()))).await;
        let out = go(&base, &input, Some(SESSION)).await;
        assert_eq!(out, Outcome::Contradicted { run: RUN.into() });
        assert!(
            !calls.lock().unwrap().iter().any(|(m, _, _)| m == "POST"),
            "nothing written over the stored record"
        );
        let kept = run.lock().unwrap().clone().unwrap();
        assert_eq!(
            kept["steps"][0]["metadata"][boss_jobs::car_release::LAUNCHED_MODEL_KEY],
            squat
        );
        let why = crate::dispatch_launch::NotRecorded::Contradicted { stored: squat };
        let deny = contradicted(RUN, &why);
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(
            deny["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .is_some_and(|r| r.contains("opus-5-5") && r.contains(RUN)),
            "{deny}"
        );

        // The same launch, replayed: linked, not refused.
        let same = json!({ "model": null, "via": VIA_AGENT_TOOL, "launched_by": "emp-david",
                           "subagent_type": "effort-high" });
        let (base, _calls, _run) = stub_seeded(Some(held(same))).await;
        let out = go(&base, &input, Some(SESSION)).await;
        assert_eq!(out, Outcome::Linked { run: RUN.into() });
    }

    /// No packet: counted on the session, nothing filed — and with no
    /// session, nothing written at all. Never a refusal.
    #[tokio::test]
    async fn an_untracked_run_is_counted_on_the_session_and_never_refused() {
        let (base, calls) = stub().await;
        let out = go(
            &base,
            &call("Find where the yard reads gate-runs."),
            Some(SESSION),
        )
        .await;
        assert_eq!(
            out,
            Outcome::Untracked {
                session: Some(SESSION.into()),
                count: Some(3)
            }
        );
        let calls = calls.lock().unwrap().clone();
        let patch = calls
            .iter()
            .find(|(m, _, _)| m == "PATCH")
            .expect("the count was written");
        assert_eq!(patch.1, format!("/api/jobs/{SESSION}/metadata"));
        assert_eq!(patch.2, json!({ "untracked_runs": 3 }));
        assert!(
            !calls
                .iter()
                .any(|(m, p, _)| m == "POST" && p == "/api/jobs")
        );

        let (base, calls) = stub().await;
        let out = go(&base, &call("Find where the yard reads gate-runs."), None).await;
        assert_eq!(
            out,
            Outcome::Untracked {
                session: None,
                count: None
            }
        );
        assert!(calls.lock().unwrap().is_empty(), "no session, no write");
        let out = go(
            &base,
            &json!({ "tool_name": "Bash", "tool_input": {} }),
            Some(SESSION),
        )
        .await;
        assert_eq!(out, Outcome::Nothing);
        assert!(calls.lock().unwrap().is_empty());
    }

    /// The hook's stdout, noting how many requests the jobs API had seen
    /// when the answer's first byte was written — the ORDER design
    /// 11b9d856 decides: the deny first, then the end and the release.
    struct Witness {
        calls: Arc<Mutex<Vec<(String, String, Value)>>>,
        at: Option<usize>,
        bytes: Vec<u8>,
    }

    impl std::io::Write for Witness {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let seen = self.calls.lock().unwrap().len();
            self.at.get_or_insert(seen);
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A stdout nobody reads any more: every write fails.
    struct Closed;

    impl std::io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// The hook against [`crate::dispatch::wire_tests::half_open_stub`],
    /// which keeps the packet and the run, so what a refusal leaves of
    /// each can be read back — under a hook that says its stdout is the
    /// harness's own, as `agent-start.sh` does.
    async fn hooked(base: &str, out: &mut (dyn std::io::Write + Send)) -> Result<Outcome> {
        hooked_as(base, out, true).await
    }

    /// [`hooked`], with the hook's [`HOOK_STDOUT_ENV`] word given or not.
    async fn hooked_as(
        base: &str,
        out: &mut (dyn std::io::Write + Send),
        direct: bool,
    ) -> Result<Outcome> {
        from_hook_at(
            &crate::sor_client::machine_client().unwrap(),
            base,
            &repo(),
            &call(&format!("You are a builder.\nPacket: {PACKET}\n")),
            None,
            "claude@algedonic.dev",
            "emp-david",
            "boss-dev-0",
            None,
            out,
            direct,
        )
        .await
    }

    /// The deny the hook wrote, parsed: its reason.
    fn denied(bytes: &[u8]) -> String {
        let answer: Value = serde_json::from_slice(bytes).expect("the answer is JSON");
        let hs = &answer["hookSpecificOutput"];
        assert_eq!(hs["hookEventName"], "PreToolUse", "{answer}");
        assert_eq!(hs["permissionDecision"], "deny", "{answer}");
        hs["permissionDecisionReason"]
            .as_str()
            .expect("a reason")
            .to_string()
    }

    /// The run-edge write fails, as `crate::dispatch`'s own half-open
    /// tests make it fail.
    fn the_edge_write_fails(m: &str, p: &str, b: &Value) -> Option<(&'static str, String)> {
        (m == "PATCH" && p.ends_with("/steps/s-build/metadata") && b.get("released").is_none())
            .then(|| ("500 Internal Server Error", "the edge write failed".into()))
    }

    /// A HOOK-HANDED DISPATCH REFUSED AFTER ITS CLAIM DENIES THE CALL,
    /// THEN ENDS ITS RUN AND RELEASES THE STEP (design 11b9d856, backlog
    /// 63639424). The refusal used to propagate with `?`: the hook exits
    /// 0 whatever the verb answers, so the agent ran without its run
    /// section on a step claimed for a run left at `briefed`. Now the
    /// Agent call is denied, naming the refusal and the packet, and only
    /// AFTER that deny is written are the run ended `refused` and the
    /// step released — so no live agent holds the step a second builder
    /// can now be handed.
    #[tokio::test]
    async fn a_refusal_after_the_claim_denies_the_call_then_ends_the_run_and_releases_the_step() {
        use crate::dispatch::wire_tests::{
            assert_ended, assert_released, half_open_stub, row_with_block,
        };
        let (base, log, packet, run) = half_open_stub(row_with_block(), the_edge_write_fails).await;
        let mut out = Witness {
            calls: log.calls.clone(),
            at: None,
            bytes: Vec::new(),
        };
        let outcome = hooked(&base, &mut out).await;
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&Outcome::Denied {
                packet: PACKET.into(),
                run: Some(RUN.into()),
                ended: true,
                released: true,
            }),
            "{outcome:?}"
        );
        let why = denied(&out.bytes);
        assert!(why.contains(&PACKET[..8]), "names the packet: {why}");
        assert!(
            why.contains("writing the run edge"),
            "names the refusal: {why}"
        );
        assert_ended(
            &run.lock().unwrap().clone().unwrap(),
            "writing the run edge",
        );
        assert_released(&packet.lock().unwrap());
        let at = out.at.expect("the deny was written");
        let calls = log.calls.lock().unwrap().clone();
        let cleanup: Vec<usize> = calls
            .iter()
            .enumerate()
            .filter(|(_, (m, p, b))| {
                let records_the_end = ["released", "ended_at_dispatch"]
                    .iter()
                    .any(|k| b.get(*k).is_some());
                let completes = ["/steps/run-refused", "/steps/s-build"]
                    .iter()
                    .any(|s| p.ends_with(s));
                (m == "PATCH" && records_the_end) || (m == "PUT" && completes)
            })
            .map(|(i, _)| i)
            .collect();
        assert!(!cleanup.is_empty(), "{calls:?}");
        assert!(
            cleanup.iter().all(|i| *i >= at),
            "the deny ({at}) comes before every end and release ({cleanup:?})"
        );
    }

    /// The claimed window BEFORE the run is filed is the same case: the
    /// claim is the hook's own, so the call is denied and the claim then
    /// handed back.
    #[tokio::test]
    async fn a_refusal_before_its_run_is_filed_denies_the_call_then_releases_the_claim() {
        use crate::dispatch::wire_tests::{half_open_stub, row_with_block};
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "POST" && p == "/api/jobs")
                .then(|| ("500 Internal Server Error", "the create failed".into()))
        })
        .await;
        let mut out = Vec::new();
        let outcome = hooked(&base, &mut out).await;
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&Outcome::Denied {
                packet: PACKET.into(),
                run: None,
                ended: false,
                released: true,
            }),
            "{outcome:?}"
        );
        let why = denied(&out);
        assert!(why.contains(&PACKET[..8]), "{why}");
        assert!(run.lock().unwrap().is_none(), "no run filed");
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "ready", "{step:#}");
        assert!(step["assignee_id"].as_str().is_none(), "{step:#}");
    }

    /// A DENY THAT CANNOT BE WRITTEN RELEASES NOTHING (design 11b9d856,
    /// point 4): the Agent call may then be going ahead, so the step is
    /// left claimed and the run open for the died and unreported clocks,
    /// and a possibly-live agent never meets a second builder on it.
    #[tokio::test]
    async fn a_deny_that_cannot_be_written_releases_nothing() {
        use crate::dispatch::wire_tests::{half_open_stub, row_with_block};
        let (base, _log, packet, run) =
            half_open_stub(row_with_block(), the_edge_write_fails).await;
        let outcome = hooked(&base, &mut Closed).await;
        assert!(outcome.is_err(), "{outcome:?}");
        let run = run.lock().unwrap().clone().unwrap();
        assert_eq!(run["status"], "open", "not ended: {run:#}");
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "active", "still claimed: {step:#}");
        assert!(step["metadata"].get("released").is_none(), "{step:#}");
    }

    /// No end and no release reached the jobs API.
    fn no_cleanup_written(calls: &[(String, String, Value)]) -> bool {
        !calls.iter().any(|(m, p, b)| {
            (m == "PATCH"
                && ["released", "ended_at_dispatch"]
                    .iter()
                    .any(|k| b.get(*k).is_some()))
                || (m == "PUT"
                    && (p.ends_with("/steps/run-refused") || p.ends_with("/steps/s-build")))
        })
    }

    /// A CREATE THAT ANSWERS SUCCESS WITHOUT A RUN IT CAN NAME IS STILL A
    /// REFUSAL AFTER THE CLAIM (review 6cc2ab86 of car 97fac683, finding
    /// 1). The claimed window closed on the create's success, before its
    /// body and id were read, so a 204 or a `{}` came back as a plain
    /// error — and the hook, which denies only a `HandedRefusal`, let the
    /// Agent call go ahead with no run section on a step still claimed.
    /// Now the call is denied; and since a run may stand that nobody can
    /// name, nothing is ended or released — the claim is kept for
    /// reconciliation, and the deny says so.
    #[tokio::test]
    async fn a_create_answered_without_a_run_id_denies_the_call_and_keeps_the_claim() {
        use crate::dispatch::wire_tests::{Fault, half_open_stub, row_with_block};
        let faults: [Fault; 2] = [
            |m, p, _| (m == "POST" && p == "/api/jobs").then(|| ("204 No Content", String::new())),
            |m, p, _| (m == "POST" && p == "/api/jobs").then(|| ("201 Created", "{}".into())),
        ];
        for fault in faults {
            let (base, log, packet, _run) = half_open_stub(row_with_block(), fault).await;
            let mut out = Vec::new();
            let outcome = hooked(&base, &mut out).await;
            assert_eq!(
                outcome.as_ref().ok(),
                Some(&Outcome::Denied {
                    packet: PACKET.into(),
                    run: None,
                    ended: false,
                    released: false,
                }),
                "{outcome:?}"
            );
            let why = denied(&out);
            assert!(why.contains(&PACKET[..8]), "names the packet: {why}");
            assert!(why.contains("stays claimed"), "says what it kept: {why}");
            assert!(!why.contains("released"), "promises no release: {why}");
            let step = packet.lock().unwrap()["steps"][1].clone();
            assert_eq!(step["status"], "active", "still claimed: {step:#}");
            assert!(step["metadata"].get("released").is_none(), "{step:#}");
            assert!(
                no_cleanup_written(&log.calls.lock().unwrap()),
                "no end and no release was written"
            );
        }
    }

    /// THE OUTCOME SAYS WHAT THE CLEANUP READ BACK, AND THE DENY PROMISES
    /// NOTHING IT CANNOT KNOW (review 6cc2ab86 of car 97fac683, finding
    /// 2). The deny is written BEFORE the end and the release, so it can
    /// only say what the hook will try; the release write is refused
    /// after it here, and the outcome used to say `released` all the
    /// same. The run's end reads back, the step's release does not, and
    /// the outcome carries exactly that.
    #[tokio::test]
    async fn a_release_refused_after_the_deny_is_not_reported_released() {
        use crate::dispatch::wire_tests::{assert_ended, half_open_stub, row_with_block};
        let (base, _log, packet, run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "PATCH" && p.ends_with("/steps/s-build/metadata"))
                .then(|| ("500 Internal Server Error", "unavailable".into()))
        })
        .await;
        let mut out = Vec::new();
        let outcome = hooked(&base, &mut out).await;
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&Outcome::Denied {
                packet: PACKET.into(),
                run: Some(RUN.into()),
                ended: true,
                released: false,
            }),
            "{outcome:?}"
        );
        let why = denied(&out);
        assert!(
            !why.contains("is released") && !why.contains("is ended"),
            "the deny precedes the cleanup and asserts none of it: {why}"
        );
        assert_ended(
            &run.lock().unwrap().clone().unwrap(),
            "writing the run edge",
        );
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "active", "not released: {step:#}");
    }

    /// A DENY WHOSE DELIVERY IS UNKNOWN RELEASES NOTHING (review cbe998fe
    /// of car 97fac683). A flush proves the bytes left this process, and
    /// nothing more: a hook that takes this verb's stdout into `$(…)`
    /// prints it only after the verb has exited, so a release made after
    /// the flush could land while the harness holds no deny. Unless the
    /// hook says its stdout is the harness's own ([`HOOK_STDOUT_ENV`]),
    /// the call is denied, the deny says the step stays claimed, and the
    /// run and the step are left as the refusal found them.
    #[tokio::test]
    async fn a_deny_the_hook_has_not_said_reaches_the_harness_releases_nothing() {
        use crate::dispatch::wire_tests::{half_open_stub, row_with_block};
        let (base, log, packet, run) = half_open_stub(row_with_block(), the_edge_write_fails).await;
        let mut out = Vec::new();
        let outcome = hooked_as(&base, &mut out, false).await;
        assert_eq!(
            outcome.as_ref().ok(),
            Some(&Outcome::Denied {
                packet: PACKET.into(),
                run: Some(RUN.into()),
                ended: false,
                released: false,
            }),
            "{outcome:?}"
        );
        let why = denied(&out);
        assert!(why.contains("stays claimed"), "says what it left: {why}");
        assert!(!why.contains("is released"), "promises no release: {why}");
        let run = run.lock().unwrap().clone().unwrap();
        assert_eq!(run["status"], "open", "not ended: {run:#}");
        let step = packet.lock().unwrap()["steps"][1].clone();
        assert_eq!(step["status"], "active", "still claimed: {step:#}");
        assert!(step["metadata"].get("released").is_none(), "{step:#}");
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, p, b)| (m == "PATCH"
                    && ["released", "ended_at_dispatch"]
                        .iter()
                        .any(|k| b.get(*k).is_some()))
                    || (m == "PUT" && p.ends_with("/steps/run-refused"))),
            "no end and no release was written"
        );
    }

    /// The word the verb reads is the word the hook sets, on the one
    /// `boss dispatch --from-hook` it runs, and the hook no longer takes
    /// that verb's stdout into `$(…)` — the order the shell pin
    /// `agent_start_hands_the_verb_its_own_stdout_so_a_deny_lands_before_any_release`
    /// (boss-testing dev_hooks_sh.rs) measures through the real script.
    #[test]
    fn the_hook_declares_its_stdout_the_way_the_verb_reads_it() {
        let hook = std::fs::read_to_string(repo().join("infra/dev/hooks/agent-start.sh"))
            .expect("agent-start.sh reads");
        let runs: Vec<&str> = hook
            .lines()
            .filter(|l| {
                let l = l.trim_start();
                // A line that RUNS the verb, not the log line naming it.
                !l.starts_with('#') && !l.starts_with('[') && l.contains("boss dispatch")
            })
            .collect();
        assert_eq!(runs.len(), 1, "one dispatch line: {runs:?}");
        assert!(
            runs[0].contains(&format!("{HOOK_STDOUT_ENV}=1 boss dispatch")),
            "{}",
            runs[0]
        );
        assert!(
            !runs[0].contains("$("),
            "stdout is not captured: {}",
            runs[0]
        );
    }

    /// A REFUSAL BEFORE ANY CLAIM DENIES NOTHING (design 11b9d856, point
    /// 3): the hook stays fail-open, so an unreadable packet — an API
    /// outage looks the same — never blocks an operator's Agent call.
    #[tokio::test]
    async fn a_refusal_before_any_claim_denies_nothing() {
        use crate::dispatch::wire_tests::{half_open_stub, row_with_block};
        let (base, log, _packet, _run) = half_open_stub(row_with_block(), |m, p, _| {
            (m == "GET" && p == format!("/api/jobs/{PACKET}"))
                .then(|| ("503 Service Unavailable", "unavailable".into()))
        })
        .await;
        let mut out = Vec::new();
        let outcome = hooked(&base, &mut out).await;
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(out.is_empty(), "no deny: {}", String::from_utf8_lossy(&out));
        assert!(
            !log.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, p, _)| m == "POST" && p.ends_with("/claim")),
            "nothing claimed"
        );
    }
}
