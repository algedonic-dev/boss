//! `boss step ask-human <packet> --step <slug>` — put a READY step in
//! front of a PERSON at runtime, with the ask they will read (backlog
//! bf04cfca, car 1 of its plan).
//!
//! WHY. David, 2026-11-26 ~03:40Z: "I thought we had the ability to
//! request a human operator for any step and that is what would show up
//! in the Operator Panel?" Measured at origin/main: a workflow ROW can
//! carry a `human_presentation` {ask, why_person, action, after,
//! evidence} and My Day draws it, on a `human_only` step and, since
//! A163052, on any step that carries one (`apps/web/src/me/
//! humanPresentation.ts`). But only the row could put it there. A step
//! routed to a role — every design review, held by platform-admin under
//! the delegation — sat in the role lens, which nobody reads as David's,
//! behind ~1,400 agent task steps that fill any capped role read first.
//!
//! THIS DOOR COMPOSES THE DOORS THAT EXIST, AND ADDS NO NEW KEY. The
//! ask lands as `human_presentation` — the one shape the person's queue
//! already reads, judged here by the same `HumanPresentation::read` the
//! protocol lint uses — beside the `nomination_requested` record `boss
//! step nominate` writes, both in ONE merge-door write; then the step is
//! put in the person's own queue through the assignee-only PUT, and read
//! back. The PERSON IS TOLD ONCE by the rule that already tells an
//! assignee (`notify-assignee-on-step-assigned`, whose deterministic
//! `notify:{step}:{recipient}` id collapses a repeat), not by a second
//! sender here.
//!
//! AN AGENT MAY ASK; IT NEVER ANSWERS. The door writes no status, no
//! field the step declares, and nothing signed as anyone but the caller
//! (`by` is the caller's own id). It refuses to address an agent — a
//! person has no agents-registry row, and a registry it cannot read
//! whole is refused rather than read as "nobody is an agent". It never
//! touches `human_only`: the server refuses a runtime change to that
//! declaration (adac8fa4), and a step whose row declares it already
//! carries the protocol's own ask, so it is refused here and named to
//! `boss step nominate`. A step that already carries a different ask
//! keeps it: the door does not overwrite protocol data.
//!
//! THE SERVER KEEPS THE ANSWER THE PERSON'S (the item's second car).
//! While the ask stands — the step carries it, its nomination names the
//! person, and the person holds it — the jobs API refuses a non-person
//! completing or skipping it, moving it out of their queue, or writing
//! their record on it (`boss_jobs::human_only::asked_person`). It is the
//! roster half of the human-only rule: the passkey stays the protocol's,
//! because a runtime ask cannot raise a step to presence.
//!
//! NOT YET: a design carrying founder questions is not routed through
//! this door by itself.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{WAITING_STATUS, Wire, open_step, short, standing, status_of, step_after, step_id};

/// The key My Day reads the ask from — protocol data on a row, and the
/// same key this door writes onto a running step.
pub(crate) const PRESENTATION_KEY: &str = boss_jobs::human_only::PRESENTATION_KEY;

/// The record `boss step nominate` writes beside the assignee: who was
/// asked for, why, by whom, when — the key the server's guard reads.
pub(crate) const NOMINATION_KEY: &str = boss_jobs::human_only::NOMINATION_KEY;

/// One ask field's bound. The ask rides on a step every reader of the
/// packet loads, so it is bounded before the write rather than after
/// the packet has grown (builder rule 21.1).
pub(crate) const MAX_FIELD_BYTES: usize = 2048;

/// The label for opening the step when `--action` is not given. A label
/// for the existing step surface, never executable text.
pub(crate) const DEFAULT_ACTION: &str = "Open the step";

/// What happens after, when `--after` is not given.
pub(crate) const DEFAULT_AFTER: &str =
    "When you complete the step its packet moves on; nobody completes it for you.";

/// `boss step ask-human`'s arguments (backlog bf04cfca).
#[derive(clap::Args, Debug, Clone)]
pub struct AskHumanArgs {
    /// The packet: 8+ characters of its id, or the full uuid.
    pub packet: String,
    /// The READY step's slug, as the Workflow row titles it.
    #[arg(long)]
    pub step: String,
    /// The person asked for — an employee id (`emp-david`). Defaults to
    /// the packet's owner. An agent, or any spelling the agents registry
    /// ties to one, is refused.
    #[arg(long)]
    pub who: Option<String>,
    /// What the person is asked to do, in one or two sentences.
    /// SINGLE-quote it, or pass `--ask-file`: inside double quotes a
    /// backticked word is run by the shell (backlog 2376b89e).
    #[arg(
        long,
        required_unless_present = "ask_file",
        conflicts_with = "ask_file"
    )]
    pub ask: Option<String>,
    /// The ask, read from this file — no shell between the bytes and the record.
    #[arg(long)]
    pub ask_file: Option<PathBuf>,
    /// Why this needs a person and not an agent.
    #[arg(
        long,
        required_unless_present = "why_person_file",
        conflicts_with = "why_person_file"
    )]
    pub why_person: Option<String>,
    /// The why, read from this file.
    #[arg(long)]
    pub why_person_file: Option<PathBuf>,
    /// The label of the button that opens the step (default: "Open the step").
    #[arg(long)]
    pub action: Option<String>,
    /// What happens once the person has acted.
    #[arg(long, conflicts_with = "after_file")]
    pub after: Option<String>,
    /// What happens after, read from this file.
    #[arg(long)]
    pub after_file: Option<PathBuf>,
}

/// The four prose fields of one ask, as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ask {
    pub ask: String,
    pub why_person: String,
    pub action: String,
    pub after: String,
}

impl Ask {
    /// The ask from its flags and their `-file` twins.
    pub(crate) fn from_args(args: &AskHumanArgs) -> Result<Self> {
        let text = crate::prose::text_or_file;
        Ok(Self {
            ask: text(
                "--ask",
                "--ask-file",
                args.ask.clone(),
                args.ask_file.as_deref(),
            )?,
            why_person: text(
                "--why-person",
                "--why-person-file",
                args.why_person.clone(),
                args.why_person_file.as_deref(),
            )?,
            action: args
                .action
                .clone()
                .unwrap_or_else(|| DEFAULT_ACTION.to_string()),
            after: crate::prose::opt_text_or_file(
                "--after",
                "--after-file",
                args.after.clone(),
                args.after_file.as_deref(),
            )?
            .unwrap_or_else(|| DEFAULT_AFTER.to_string()),
        })
    }
}

/// The `human_presentation` value this ask writes, judged by the
/// protocol's own reader so the door can never write a shape My Day
/// draws as `missing`.
pub(crate) fn presentation(ask: &Ask) -> Result<Value, String> {
    for (flag, value) in [
        ("--ask", &ask.ask),
        ("--why-person", &ask.why_person),
        ("--action", &ask.action),
        ("--after", &ask.after),
    ] {
        if value.trim().is_empty() {
            return Err(format!("{flag} is empty — the person would read nothing"));
        }
        if value.len() > MAX_FIELD_BYTES {
            return Err(format!(
                "{flag} is {} bytes, over the {MAX_FIELD_BYTES}-byte bound an ask on a step \
                 carries — put the long body in a file or artifact and name it in the ask",
                value.len()
            ));
        }
    }
    let value = json!({
        "ask": ask.ask.trim(),
        "why_person": ask.why_person.trim(),
        "action": ask.action.trim(),
        "after": ask.after.trim(),
        "evidence": "current-step",
    });
    boss_jobs::human_presentation::HumanPresentation::read(&json!({ PRESENTATION_KEY: value }))?;
    Ok(value)
}

/// May this step be put in front of a person with `presentation`?
/// Judged before the first write.
pub(crate) fn judge(packet: &Value, step: &Value, presentation: &Value) -> Result<(), String> {
    if status_of(step) != WAITING_STATUS {
        return Err(format!(
            "only a READY step can be put in front of a person; {}",
            standing(packet)
        ));
    }
    let metadata = step.get("metadata").cloned().unwrap_or(Value::Null);
    if boss_jobs::human_only::declared(&metadata) {
        return Err(
            "this step's row declares it human_only, so it already carries the protocol's \
             own ask — put it in a person's queue with `boss step nominate`; this door \
             neither adds nor replaces a protocol declaration"
                .to_string(),
        );
    }
    match metadata.get(PRESENTATION_KEY) {
        None | Some(Value::Null) => Ok(()),
        Some(existing) if existing == presentation => Ok(()),
        Some(_) => Err(
            "this step already carries a different ask (`human_presentation`) — it stands; \
             to put the step in a person's queue as it is, use `boss step nominate`"
                .to_string(),
        ),
    }
}

/// Refuse an addressee who is not a person. A person has no row in the
/// agents registry; any id or alias there is an agent, and so is a
/// machine-shaped id the registry may not list. The registry must have
/// answered whole and non-empty — an empty or partial read cannot say
/// who is an agent, so it is refused rather than read as "nobody".
pub(crate) fn not_an_agent(agents: &Value, who: &str) -> Result<(), String> {
    match why_an_agent(agents, who)? {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// What makes `who` an agent, or `None` for a person. `Err` is a registry
/// that cannot say, which is neither (backlog d47d28d0: `boss design
/// --replaces` must tell the two apart).
pub(crate) fn why_an_agent(agents: &Value, who: &str) -> Result<Option<String>, String> {
    let rows = agents
        .get("data")
        .and_then(Value::as_array)
        .ok_or("the agents registry answered no rows, so it cannot say who is an agent")?;
    if rows.is_empty() {
        return Err(
            "the agents registry answered an empty roster — a read that cannot say who is \
             an agent is not evidence that the addressee is a person"
                .to_string(),
        );
    }
    if let Some(total) = agents.get("total").and_then(Value::as_u64)
        && total != rows.len() as u64
    {
        return Err(format!(
            "the agents registry answered {} of {total} rows — an incomplete roster cannot \
             say who is an agent",
            rows.len()
        ));
    }
    if let Some(spellings) = crate::factory::spellings(agents, who) {
        return Ok(Some(format!(
            "{who:?} is an agent (agents registry: {}) — this door asks a PERSON; an agent \
             is nominated with `boss step nominate`",
            spellings.join(", ")
        )));
    }
    // The jobs domain's ONE definition of machine-shaped (CLAUDE.md §9a),
    // never a prefix list of this door's own: that copy had drifted
    // narrower and let `system` and every `<mode>:<model>` id through as a
    // person (review e887fdc9 B1, 2026-11-28).
    if boss_jobs::owner_resolution::is_automation_shaped(who) {
        return Ok(Some(format!(
            "{who:?} is spelled as an agent or an automation, not a person"
        )));
    }
    Ok(None)
}

/// The addressee: `--who`, or the packet's owner.
pub(crate) fn addressee(packet: &Value, who: Option<&str>) -> Result<String, String> {
    match who {
        Some(who) if who.trim().is_empty() => Err("--who is blank".to_string()),
        Some(who) => Ok(who.trim().to_string()),
        None => packet
            .get("owner_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|owner| !owner.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "the packet names no owner — pass --who <employee id>".to_string()),
    }
}

/// The whole door: judge, write the ask and the nomination record in one
/// merge, put the step in the person's queue, read it back.
pub(crate) async fn ask_human(wire: &Wire, args: &AskHumanArgs) -> Result<()> {
    let ask = Ask::from_args(args)?;
    let presentation = presentation(&ask).map_err(|e| anyhow!("{e}"))?;
    let packet = wire.resolve(&args.packet, None).await?;
    let who = addressee(&packet, args.who.as_deref()).map_err(|e| anyhow!("{e}"))?;
    let step = open_step(&packet, &args.step).map_err(|e| anyhow!("{e}"))?;
    judge(&packet, step, &presentation).map_err(|e| anyhow!("{e}"))?;
    let agents = super::agents_registry(wire).await?;
    not_an_agent(&agents, &who).map_err(|e| anyhow!("{e}"))?;

    // A retry can follow a lost reply. Keep the first receipt when the
    // current assignment, ask, and caller's nomination all match.
    let metadata = &step["metadata"];
    if let (Some(caller), Some(nomination)) = (wire.caller_id(), metadata.get(NOMINATION_KEY))
        && step["assignee_id"].as_str() == Some(who.as_str())
        && metadata.get(PRESENTATION_KEY) == Some(&presentation)
        && nomination.get("assignee_id").and_then(Value::as_str) == Some(who.as_str())
        && nomination.get("by").and_then(Value::as_str) == Some(caller)
        && nomination.get("why").and_then(Value::as_str) == Some(ask.why_person.trim())
        && nomination
            .get("at")
            .and_then(Value::as_str)
            .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
    {
        println!(
            "boss step ask-human: an identical ask is already recorded for {who}\n  {}",
            standing(&packet)
        );
        return Ok(());
    }

    let jid = crate::envelope::job_id(&packet).context("the packet has no id")?;
    let sid = step_id(step)?;
    let requested = json!({
        "assignee_id": who, "why": ask.why_person.trim(),
        "by": wire.caller_id(), "at": boss_clock_client::wall_now().to_rfc3339(),
    });
    wire.patch_step_metadata(
        jid,
        sid,
        json!({ PRESENTATION_KEY: presentation, NOMINATION_KEY: requested }),
    )
    .await
    .context("the ask was refused at the step's merge door; nothing was written")?;
    wire.put_step(jid, sid, json!({ "assignee_id": who }))
        .await
        .with_context(|| {
            format!(
                "the ask landed on the step (`{PRESENTATION_KEY}` and `{NOMINATION_KEY}`), \
                 but the step was NOT put in {who}'s queue — re-run this verb, which keeps \
                 the same ask, or nominate the step"
            )
        })?;
    let after = wire.packet(jid).await?;
    let observed = step_after(&after, sid)?;
    if observed.get("assignee_id").and_then(Value::as_str) != Some(who.as_str())
        || observed.pointer("/metadata/human_presentation") != Some(&presentation)
        || observed.pointer("/metadata/nomination_requested") != Some(&requested)
    {
        bail!(
            "ask readback does not match: the step should stand in {who}'s queue carrying \
             the ask; {}",
            standing(&after)
        );
    }
    println!(
        "boss step ask-human: {} `{}` is in {who}'s own queue\n  ask: {}\n  why a person: {}\n  {}",
        short(&packet),
        args.step,
        ask.ask.trim(),
        ask.why_person.trim(),
        standing(&after)
    );
    Ok(())
}
