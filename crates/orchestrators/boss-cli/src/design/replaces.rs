//! `boss design --replaces 'Q1|<design>|<anchor>'` — a design that
//! replaces an answer another design recorded ASKS for the new one, of
//! someone with the authority of whoever gave the old one (backlog
//! d47d28d0).
//!
//! WHY. Design e7da3143 said in its own prose that it replaced two
//! answers emp-david had recorded on design 4c92860f. It was filed
//! `--no-questions` (2026-12-13), so nobody asked him, its fold opened at
//! once, and car f82fb82e was built from it. No field said a design
//! replaces an answer, so nothing could refuse.
//!
//! THE DECLARATION LIVES ON THE QUESTION that asks for the new answer,
//! as its `replaces` list: `[{design, anchor, answered_by, answered_at}]`,
//! the last two copied off the replaced review, never typed. A list
//! beside the questions would be a second copy someone must keep in step
//! with them; here a declaration without a question has no shape to take,
//! hand-filed or not, and a question is what design-doc's own row already
//! holds its `fold` step on, whatever the bypass flag says.
//!
//! WHO ANSWERS. Left alone, a review is any platform-admin's, and agents
//! hold that role. So when a PERSON gave the replaced answer the verb
//! nominates that person on the new review through the `boss step
//! nominate` door, and the server then refuses an agent the answer
//! (`boss_jobs::human_only::asked_person`).
//!
//! WHAT NO MACHINE CATCHES: prose that replaces an answer and does not
//! declare it. [`DECLARE_IT`] is the sentence an author reads.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::StepWrite;
use crate::steps::Wire;

/// The key a question carries its declaration under.
pub(crate) const KEY: &str = "replaces";

/// What an author is told, in the refusal they read while deciding
/// whether a design asks anything. `--no-questions`' help says it too.
pub(crate) const DECLARE_IT: &str = "If this design changes an answer already recorded on another \
     design, declare it with `--replaces 'Q1|<design id>|<question anchor>'` and ask for the new \
     answer as that question, whatever it is about: no check can find a replacement that only \
     the prose mentions (backlog d47d28d0).";

/// One `--replaces`, as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Given {
    pub question: String,
    pub design: String,
    pub anchor: String,
}

/// `question|design|anchor` — the question of THIS design that asks for
/// the new answer, then the design and the anchor the old one stands at.
pub(crate) fn parse(raw: &str) -> Result<Given> {
    let parts: Vec<&str> = raw.split('|').map(str::trim).collect();
    let [question, design, anchor] = parts[..] else {
        bail!("--replaces wants `question|design|anchor`, got {raw:?}");
    };
    if question.is_empty() || design.is_empty() || anchor.is_empty() {
        bail!("--replaces needs all three of question|design|anchor: {raw:?}");
    }
    Ok(Given {
        question: question.to_string(),
        design: design.to_string(),
        anchor: anchor.to_string(),
    })
}

/// A replacement nobody is asked about is the packet this module exists
/// to refuse. Judged before the general no-questions refusal, which
/// offers `--no-questions` as a way out.
pub(crate) fn refuse_unasked(
    replaces: &[String],
    questions: &[String],
    no_questions: bool,
) -> Result<()> {
    if !replaces.is_empty() && (no_questions || questions.is_empty()) {
        bail!(
            "a design that replaces a recorded answer asks for the new one: --replaces does \
             not go with --no-questions, and needs the question it names. Pass the new \
             answer as that question's proposal, `--question 'Q1|title|proposal'`, and name \
             it in `--replaces 'Q1|design|anchor'`; the fold then waits for the answer \
             (backlog d47d28d0)."
        );
    }
    Ok(())
}

/// The answer `design` records to `anchor`, as a question's `replaces`
/// list carries it — or why there is none to replace. Only a COMPLETED
/// review has answers on the record: one still open is changed there.
pub(crate) fn recorded_answer(design: &Value, anchor: &str) -> Result<Value, String> {
    let id = design.get("id").and_then(Value::as_str).unwrap_or("?");
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let review = crate::envelope::steps(design)
        .into_iter()
        .find(|s| text(s, "kind").as_deref() == Some("review-design"))
        .ok_or_else(|| format!("packet {id} carries no design review, so it records no answer"))?;
    let status = text(review, "status").unwrap_or_default();
    if status != "completed" {
        return Err(format!(
            "design {id} has no recorded answer to replace: its review is {status}. Until it \
             is answered, the question is decided there"
        ));
    }
    let answered: Vec<String> = review
        .pointer("/metadata/resolutions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| text(r, "decision").is_some())
        .filter_map(|r| text(r, "anchor"))
        .collect();
    if !answered.iter().any(|a| a == anchor) {
        return Err(format!(
            "design {id} records no answer to {anchor}; it records answers to: {}",
            if answered.is_empty() {
                "nothing".to_string()
            } else {
                answered.join(", ")
            }
        ));
    }
    let (Some(by), Some(at)) = (text(review, "completed_by"), text(review, "completed_at")) else {
        return Err(format!(
            "design {id}'s review does not record who answered {anchor} and when, so this \
             cannot tell whose answer is being replaced"
        ));
    };
    Ok(json!({ "design": id, "anchor": anchor, "answered_by": by, "answered_at": at }))
}

/// Put each replaced answer on the question that asks for the new one:
/// the structured entry, and one sentence at the end of its proposal,
/// because the proposal is what the review page shows the person.
pub(crate) fn declare(questions: &[Value], given: &[(Given, Value)]) -> Result<Vec<Value>> {
    let mut out = questions.to_vec();
    for (g, answer) in given {
        let question = out
            .iter_mut()
            .find(|q| q.get("anchor").and_then(Value::as_str) == Some(g.question.as_str()))
            .ok_or_else(|| {
                anyhow!(
                    "--replaces: this design asks no question {} — pass it with --question",
                    g.question
                )
            })?;
        let field = |key: &str| answer.get(key).and_then(Value::as_str).unwrap_or("?");
        let (design, at) = (field("design"), field("answered_at"));
        let proposal = question
            .get("proposal")
            .and_then(Value::as_str)
            .unwrap_or("");
        let proposal = format!(
            "{proposal} (This replaces the answer {} recorded on {} to {} of design {}, \
             /ux/jobs/{design}.)",
            field("answered_by"),
            at.get(..10).unwrap_or(at),
            g.anchor,
            design.get(..8).unwrap_or(design),
        );
        question["proposal"] = json!(proposal);
        match question.get_mut(KEY).and_then(Value::as_array_mut) {
            Some(list) => list.push(answer.clone()),
            None => question[KEY] = json!([answer]),
        }
    }
    Ok(out)
}

/// Every `--replaces` read off the record, before anything is filed: the
/// questions carrying their declarations, and the PERSON the new review
/// is to be asked of when one gave a replaced answer. Two people cannot
/// both hold one review, so answers by two are two designs.
pub(crate) async fn read(
    wire: &Wire,
    replaces: &[String],
    questions: &[Value],
) -> Result<(Vec<Value>, Option<String>)> {
    let mut given = Vec::with_capacity(replaces.len());
    let mut person: Option<String> = None;
    for raw in replaces {
        let g = parse(raw)?;
        let design = wire.resolve(&g.design, None).await?;
        let answer = recorded_answer(&design, &g.anchor).map_err(|e| anyhow!("--replaces: {e}"))?;
        let by = answer
            .get("answered_by")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if crate::steps::is_a_person(wire, by).await? {
            match &person {
                Some(first) if first != by => bail!(
                    "--replaces: {first} gave one of these answers and {by} another, and one \
                     review is asked of one person — file a design for each"
                ),
                _ => person = Some(by.to_string()),
            }
        }
        given.push((g, answer));
    }
    Ok((declare(questions, &given)?, person))
}

/// The filed design's review opens: the questions mirrored onto it, then,
/// when they replace a person's answer, the step nominated to that
/// person. In that order, because once it is theirs the server refuses an
/// agent the mirror write too.
pub(crate) async fn open_review(
    wire: &Wire,
    design: &str,
    mirror: StepWrite,
    person: Option<&str>,
) -> Result<()> {
    let (method, path, body) = mirror;
    wire.call(method, &path, Some(body))
        .await
        .context("writing the questions onto the review step")?;
    let Some(person) = person else {
        return Ok(());
    };
    let why = format!(
        "This design replaces an answer {person} recorded on another design, so the new answer \
         is theirs to give."
    );
    crate::steps::nominate_step(wire, design, "review", person, &why)
        .await
        .with_context(|| {
            format!(
                "design {design} is filed and its review carries the questions, but the review \
                 was not confirmed as asked of {person}, whose answer it replaces, so an agent \
                 could still answer it. Run: boss step nominate {design} --step review \
                 --assignee {person} --why '{why}'"
            )
        })
}

#[cfg(test)]
mod tests;
