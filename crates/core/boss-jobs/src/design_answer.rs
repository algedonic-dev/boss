//! Was a design answered AS PROPOSED? (backlog 541db596)
//!
//! WHY. A design's review completes when every question carries a
//! decision, and the rule that completes the `design-review` of the item
//! it answers read that as approval: it wrote `the build goes ahead as it
//! proposes` whatever the decisions said. Twice on 2026-11-30 the decider
//! had answered in his own words. On eb004073 he directed a different
//! pathway than the one proposed, and b4964fa9's build opened; on
//! 83cd9401 he answered `None of the four, not yet`, and a second later
//! 4692cd2f's build opened, ready and unheld, for a pull to take.
//!
//! An answer that is not the proposal is not an approval of it. What it
//! means for the build is stated by the design's fold, so the reader of
//! this judgement holds the build until the fold is done.
//!
//! WHAT COUNTS AS THE PROPOSAL. The proposal verbatim, leading and
//! trailing whitespace apart ([`decision_record::accepted`], the one
//! definition of that comparison), or a copy of it that stops where its
//! `Alternative` begins: a proposal here may end `Alternative NO: ...`,
//! and two answers on the record (788a8963 Q1, ccdee4b3 Q1) are the
//! proposal cut exactly there, both folded as proposed. No other prefix
//! counts: `Yes` is the start of `Yes, but only ...`.
//!
//! A RESOLUTION THAT CANNOT BE READ IS NOT AN APPROVAL EITHER. It is
//! [`Answer::Otherwise`] with the reason in [`Otherwise::unreadable`].

use serde_json::Value;

use crate::decision_record;

/// The longest copy of one answer [`Otherwise::said`] carries, in
/// characters. An answer is a sentence or a few paragraphs; a longer one
/// stays whole on the design's own review step, and the copy says so.
pub const ANSWER_MAX_CHARS: usize = 2000;

/// The longest [`Otherwise::said`] in all, so a design of many questions
/// cannot grow the step it is written onto without bound.
pub const SAID_MAX_CHARS: usize = 8000;

/// How a design's review step was answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Every question was answered with its own proposal, or the design
    /// asked no question.
    AsProposed,
    Otherwise(Otherwise),
}

/// A design at least one of whose answers is not its proposal, or cannot
/// be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Otherwise {
    /// How many questions the review asked.
    pub asked: usize,
    /// The anchors answered in the decider's own words, with those words,
    /// in the order the questions were asked.
    pub own_words: Vec<(String, String)>,
    /// Why an answer could not be compared with its proposal.
    pub unreadable: Vec<String>,
}

impl Otherwise {
    /// What was said, as the item's design-review records it: each answer
    /// verbatim under its anchor, then every reason one could not be read.
    /// Bounded by [`ANSWER_MAX_CHARS`] and [`SAID_MAX_CHARS`].
    pub fn said(&self) -> String {
        let own = (!self.own_words.is_empty()).then(|| {
            let answers: Vec<String> = self
                .own_words
                .iter()
                .map(|(anchor, words)| format!("{anchor}: {}", cut(words, ANSWER_MAX_CHARS)))
                .collect();
            format!(
                "{} of {} answered in the decider's own words: {}",
                self.own_words.len(),
                self.asked,
                answers.join(" | ")
            )
        });
        let unread = (!self.unreadable.is_empty()).then(|| {
            format!(
                "not comparable with what was proposed: {}",
                self.unreadable.join("; ")
            )
        });
        let said: Vec<String> = own.into_iter().chain(unread).collect();
        cut(&said.join(". "), SAID_MAX_CHARS)
    }
}

/// `text` to at most `max` characters, saying so when it was cut.
fn cut(text: &str, max: usize) -> String {
    let all = text.chars().count();
    if all <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept} [cut at {max} of {all} characters; the design's review step holds the whole]")
}

/// Is `decision` the proposal: verbatim, or a copy of it that stops where
/// its `Alternative` begins?
pub fn as_proposed(decision: &str, proposal: &str) -> bool {
    decision_record::accepted(Some(decision), Some(proposal))
        || stops_at_the_alternative(decision.trim(), proposal.trim())
}

fn stops_at_the_alternative(decision: &str, proposal: &str) -> bool {
    if decision.is_empty() {
        return false;
    }
    let Some(rest) = proposal.strip_prefix(decision) else {
        return false;
    };
    // A copy stops between words; `rest` is the whitespace and the clause.
    rest.starts_with(char::is_whitespace)
        && rest
            .trim_start()
            .strip_prefix("Alternative")
            .is_some_and(|after| !after.starts_with(char::is_alphabetic))
}

/// PURE over the design packet: how its step `slug` (a `review-design`
/// step) was answered.
pub fn judge(design: &Value, slug: &str) -> Answer {
    let unread = |asked: usize, why: String| {
        Answer::Otherwise(Otherwise {
            asked,
            own_words: Vec::new(),
            unreadable: vec![why],
        })
    };
    let Some(step) = design
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))
    else {
        return unread(0, format!("the design carries no `{slug}` step"));
    };
    let questions = step.pointer("/metadata/questions");
    let asked = questions.and_then(Value::as_array).map_or(0, Vec::len);
    match step.get("status").and_then(Value::as_str) {
        Some("completed") => {}
        // It asked no one anything (ac141c99): the review that never
        // opened is skipped at the close and pending until then, and the
        // second is told from a review still to come by the design's own
        // `no_open_questions`, the fold's predicate for the same thing.
        Some("skipped") if asked == 0 => return Answer::AsProposed,
        Some(_) if asks_nothing(design) => return Answer::AsProposed,
        status => {
            return unread(
                asked,
                format!(
                    "the design's `{slug}` step is {} with {asked} question(s) on it",
                    status.unwrap_or("of no status")
                ),
            );
        }
    }
    let Some(questions) = questions.and_then(Value::as_array) else {
        return unread(0, format!("the `{slug}` step's questions are not a list"));
    };
    let resolutions: &[Value] = match step.pointer("/metadata/resolutions") {
        Some(Value::Array(list)) => list,
        None | Some(Value::Null) if questions.is_empty() => &[],
        _ => {
            return unread(
                asked,
                format!("the `{slug}` step's resolutions are not a list"),
            );
        }
    };

    let mut otherwise = Otherwise {
        asked,
        own_words: Vec::new(),
        unreadable: Vec::new(),
    };
    for (i, question) in questions.iter().enumerate() {
        let Some(anchor) = text(question, "anchor") else {
            otherwise
                .unreadable
                .push(format!("question {} has no anchor", i + 1));
            continue;
        };
        let named = cut(anchor, 80);
        let answers: Vec<&Value> = resolutions
            .iter()
            .filter(|r| text(r, "anchor") == Some(anchor))
            .collect();
        let [answer] = answers.as_slice() else {
            otherwise.unreadable.push(format!(
                "{named} carries {} resolutions, not one",
                answers.len()
            ));
            continue;
        };
        let Some(decision) = text(answer, "decision") else {
            otherwise
                .unreadable
                .push(format!("{named}'s decision is not text"));
            continue;
        };
        // No proposal to compare with: the answer is the decider's own.
        let proposal = question.get("proposal").and_then(Value::as_str);
        if !proposal.is_some_and(|p| as_proposed(decision, p)) {
            otherwise.own_words.push((named, decision.to_string()));
        }
    }
    let stray = resolutions
        .iter()
        .filter(|r| {
            text(r, "anchor")
                .is_none_or(|a| !questions.iter().any(|q| text(q, "anchor") == Some(a)))
        })
        .count();
    if stray > 0 {
        otherwise
            .unreadable
            .push(format!("{stray} resolution(s) name no question asked"));
    }
    if otherwise.own_words.is_empty() && otherwise.unreadable.is_empty() {
        Answer::AsProposed
    } else {
        Answer::Otherwise(otherwise)
    }
}

/// Was the design filed with no question?
fn asks_nothing(design: &Value) -> bool {
    let questions = design
        .pointer("/metadata/questions")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    questions == 0
        && design
            .pointer("/metadata/no_open_questions")
            .and_then(Value::as_str)
            == Some("true")
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Six designs' questions and answers, copied from the packets.
    fn recorded(design8: &str) -> Value {
        let all: Vec<Value> = serde_json::from_str(include_str!(
            "../tests/fixtures/designs-as-they-were-answered.json"
        ))
        .unwrap();
        all.into_iter()
            .find(|d| d["design"].as_str().unwrap().starts_with(design8))
            .unwrap_or_else(|| panic!("the fixture holds {design8}"))
    }

    fn design(status: &str, questions: Value, resolutions: Value) -> Value {
        json!({ "steps": [{ "spec_slug": "review", "status": status,
            "metadata": { "questions": questions, "resolutions": resolutions } }] })
    }

    fn packet(design8: &str) -> Value {
        let d = recorded(design8);
        design(
            d["review"].as_str().unwrap(),
            d["questions"].clone(),
            d["resolutions"].clone(),
        )
    }

    fn otherwise(design: &Value) -> Otherwise {
        match judge(design, "review") {
            Answer::Otherwise(o) => o,
            Answer::AsProposed => panic!("read as proposed: {design}"),
        }
    }

    /// The two of 2026-11-30, in their own text: both were read as
    /// approval, and neither is one.
    #[test]
    fn an_answer_in_the_deciders_own_words_is_not_as_proposed() {
        for design8 in ["83cd9401", "eb004073"] {
            let o = otherwise(&packet(design8));
            let words = recorded(design8)["resolutions"][0]["decision"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(o.own_words, [("Q1".to_string(), words.clone())]);
            assert!(o.unreadable.is_empty());
            assert!(o.said().contains(&words), "{}", o.said());
        }
    }

    /// Verbatim, and cut where the proposal's alternative begins (788a8963
    /// Q1, ccdee4b3 Q1): both are the proposal. A design that asked no
    /// question (d3671edb) was decided by nobody's words.
    #[test]
    fn the_proposal_and_a_copy_cut_at_its_alternative_are_as_proposed() {
        for design8 in ["31b3fb6e", "788a8963", "ccdee4b3", "d3671edb"] {
            assert_eq!(
                judge(&packet(design8), "review"),
                Answer::AsProposed,
                "{design8}"
            );
        }
        assert!(as_proposed("  Ship it\n", "Ship it"));
        // The same design before it closes: its review is still pending.
        let mut open = packet("d3671edb");
        open["steps"][0]["status"] = json!("pending");
        assert!(matches!(judge(&open, "review"), Answer::Otherwise(_)));
        open["metadata"] = json!({ "no_open_questions": "true", "questions": [] });
        assert_eq!(judge(&open, "review"), Answer::AsProposed);
    }

    #[test]
    fn no_other_prefix_of_the_proposal_is_the_proposal() {
        let p = "Yes, but only for the gate. Alternative NO: never.";
        assert!(as_proposed("Yes, but only for the gate.", p));
        for said in ["Yes", "Yes, but only", "", "   "] {
            assert!(!as_proposed(said, p), "{said:?}");
        }
        assert!(!as_proposed(
            "Yes.",
            "Yes. Alternatively the gate waits for both."
        ));
        assert!(!as_proposed("Yes, and more", "Yes"));
    }

    #[test]
    fn an_answer_that_cannot_be_read_is_not_as_proposed_and_says_why() {
        let q = json!([{ "anchor": "Q1", "proposal": "Yes" }]);
        let ok = json!({ "anchor": "Q1", "decision": "Yes" });
        for (design, why) in [
            (json!({ "steps": [] }), "carries no `review` step"),
            (design("ready", q.clone(), json!([ok])), "step is ready"),
            (design("skipped", q.clone(), json!([])), "step is skipped"),
            (
                design("completed", json!("{metadata.questions}"), json!([ok])),
                "questions are not a list",
            ),
            (
                design("completed", q.clone(), json!("yes")),
                "resolutions are not a list",
            ),
            (
                design("completed", q.clone(), json!([])),
                "carries 0 resolutions",
            ),
            (
                design("completed", q.clone(), json!([ok, ok])),
                "carries 2 resolutions",
            ),
            (
                design(
                    "completed",
                    q.clone(),
                    json!([{ "anchor": "Q1", "decision": { "verdict": "Yes" } }]),
                ),
                "decision is not text",
            ),
            (
                design(
                    "completed",
                    q.clone(),
                    json!([ok, { "anchor": "Q9", "decision": "Yes" }]),
                ),
                "name no question asked",
            ),
        ] {
            let o = otherwise(&design);
            assert!(
                o.unreadable.iter().any(|u| u.contains(why)),
                "{why}: {:?}",
                o.unreadable
            );
            assert!(o.said().contains(why), "{}", o.said());
        }
    }

    #[test]
    fn one_answer_of_several_is_enough() {
        let o = otherwise(&design(
            "completed",
            json!([{ "anchor": "Q1", "proposal": "A" }, { "anchor": "Q2", "proposal": "B" }]),
            json!([{ "anchor": "Q2", "decision": "C" }, { "anchor": "Q1", "decision": "A" }]),
        ));
        assert_eq!(o.asked, 2);
        assert_eq!(o.own_words, [("Q2".to_string(), "C".to_string())]);
        assert_eq!(
            o.said(),
            "1 of 2 answered in the decider's own words: Q2: C"
        );
    }

    #[test]
    fn what_was_said_is_bounded_and_says_when_it_was_cut() {
        let questions: Vec<Value> = (0..40)
            .map(|i| json!({ "anchor": format!("Q{i}"), "proposal": "p" }))
            .collect();
        let resolutions: Vec<Value> = (0..40)
            .map(|i| json!({ "anchor": format!("Q{i}"), "decision": "é".repeat(5000) }))
            .collect();
        let said = otherwise(&design("completed", json!(questions), json!(resolutions))).said();
        assert!(said.chars().count() < SAID_MAX_CHARS + 120);
        assert!(said.contains("[cut at 2000 of 5000 characters"), "{said}");
        assert!(said.contains("[cut at 8000 of "));
    }
}
