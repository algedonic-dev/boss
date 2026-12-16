//! A DECISION A JOB OWES A PERSON IS A FLAG ON THE JOB (design 59728673
//! car 1, answering backlog 274148b2).
//!
//! MEASURED 2026-12-08 on origin/main 4e59851b: a decision owed by a
//! person had no protocol home. `boss step ask-human` asks a person only
//! for a READY step that is theirs, and the four decisions the item links
//! (a4f981e4, bf04cfca, aeadabe5, 2ae53ee2) reached David only as
//! evidence text that no desk reads.
//!
//! So a flag is STATE on the job (D1): an entry in one reserved
//! job-metadata list, [`FLAGS_KEY`], carrying `{id, question, context_md,
//! proposal, why, flagged_by, at, station}`. Raising one also publishes
//! [`RAISED`], so a subscriber reacts without polling; the list, not the
//! event, is the record — a missed delivery loses nothing.
//!
//! - One door writes it: `POST /api/jobs/{id}/flags` (`boss flag`). It
//!   refuses a flag missing any of question, context_md or proposal BY
//!   NAME (D2: an approval that reaches a desk without its proposal
//!   leaves the person's form empty), and refuses a finished job.
//! - The generic metadata PATCH and a job create refuse the key, and the
//!   job PUT carries the stored list forward, so no other writer can
//!   forge, rewrite or erase a flag.
//! - `GET /api/flags?open=true` lists the open flags the caller may read.
//!
//! BOUNDED (builder rule 21.1): each text has a byte limit, a job holds
//! at most [`MAX_OPEN`] open flags, and the list holds at most
//! [`MAX_ENTRIES`] entries, open or cleared. A flag past any bound is
//! refused before the write, never truncated.
//!
//! Seats and the projection to a person's desk are car 2's
//! (`crate::flag_desk`).
//!
//! ANSWERING (car 3, D6). The person answers through one door, `POST
//! /api/jobs/{id}/flags/{flag}/answer`: approve the proposal, choose
//! another, or reply ([`AnswerKind`]). The answer is recorded on the job
//! as [`decision_key`] (`decision_<at>_<person>`), the flag is left in
//! the [`cleared`] shape, and [`CLEARED`] is published. The job's steps
//! are not touched: a flag never gates a step, so whoever raised it reads
//! the answer and acts through the ordinary steps. Only a person answers
//! (`crate::human_only::person_check`, the human-only steps' test): the
//! pod door's agent and every automation are refused. A decision key is
//! the answer door's alone: the metadata PATCH and a create refuse one
//! ([`is_decision_key`]) and the job PUT keeps the stored ones
//! ([`keep_stored_decisions`]).
//!
//! NOT YET BUILT (D8 car 4): the orient line, and the one-time move of
//! the four linked decisions into flags.
//!
//! Everything here is pure; the handlers in `http::flags` do the I/O.

use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The reserved job-metadata key. Written only through the flag door;
/// the generic metadata PATCH and a job create refuse it by this name.
pub const FLAGS_KEY: &str = "flags";

/// Published when a flag is raised, beside the state write.
pub const RAISED: &str = "jobs.flag.raised";

/// Published when a flag is cleared by an answer (car 3 writes it).
pub const CLEARED: &str = "jobs.flag.cleared";

/// The most OPEN flags one job may hold. A job owing a person more
/// decisions than this at once is a job to split, not a desk to fill.
pub const MAX_OPEN: usize = 8;

/// The most entries, open or cleared, the list may hold, so the record
/// a job carries stays bounded however long it lives.
pub const MAX_ENTRIES: usize = 64;

/// Byte limits on each text a flag carries.
pub const MAX_QUESTION_BYTES: usize = 2_000;
pub const MAX_PROPOSAL_BYTES: usize = 4_000;
pub const MAX_WHY_BYTES: usize = 2_000;
pub const MAX_CONTEXT_BYTES: usize = 16_384;

/// What the generic job metadata PATCH answers a patch naming the list.
pub const PATCH_REFUSAL: &str = "`flags` is a reserved list of the decisions a job owes a \
     person: it is written only by the flag door, POST /api/jobs/{id}/flags (`boss flag`), \
     which requires each flag's question, context_md and proposal. A metadata patch could \
     forge, rewrite or erase one";

/// What a job create answers a body naming the list.
pub const CREATE_REFUSAL: &str = "a packet is admitted with no flags: raise one after \
     admission through POST /api/jobs/{id}/flags (`boss flag`), which records who raised it";

/// What a caller sends to the door. Every key is optional in the wire
/// shape so a missing one is refused by NAME rather than by serde's
/// generic 422.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlagRequest {
    pub question: Option<String>,
    pub context_md: Option<String>,
    pub proposal: Option<String>,
    pub why: Option<String>,
}

/// Why the door refused. Each variant is one sentence a caller can act
/// on; [`Refusal::is_conflict`] says which answer the HTTP layer gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A required text is absent or blank (D2).
    Missing(&'static str),
    /// A text is over its byte limit.
    TooLong {
        field: &'static str,
        limit: usize,
        len: usize,
    },
    /// The job already holds [`MAX_OPEN`] open flags.
    TooManyOpen { open: usize },
    /// The list already holds [`MAX_ENTRIES`] entries.
    ListFull { entries: usize },
    /// The stored list is not a list of objects, so appending to it
    /// would be a guess about what it holds.
    Unreadable,
}

impl Refusal {
    /// A refusal about the job's STATE (409) rather than the body (422).
    pub fn is_conflict(&self) -> bool {
        matches!(
            self,
            Refusal::TooManyOpen { .. } | Refusal::ListFull { .. } | Refusal::Unreadable
        )
    }

    pub fn message(&self) -> String {
        match self {
            Refusal::Missing(field) => format!(
                "a flag needs its `{field}`: question, context_md and proposal are each \
                 required, because a decision that reaches a desk without them leaves the \
                 person's form empty (design 59728673 D2)"
            ),
            Refusal::TooLong { field, limit, len } => format!(
                "`{field}` is {len} bytes and a flag's {field} holds at most {limit}: say it \
                 shorter, or put the long part in context_md"
            ),
            Refusal::TooManyOpen { open } => format!(
                "this job already holds {open} open flags, the most one job may hold \
                 ({MAX_OPEN}): answer one before raising another"
            ),
            Refusal::ListFull { entries } => format!(
                "this job's flag list holds {entries} entries, the most it may hold \
                 ({MAX_ENTRIES}): the record stays bounded, so no further flag is written \
                 on this job"
            ),
            Refusal::Unreadable => format!(
                "this job's `{FLAGS_KEY}` is not a list of flags, so a new one cannot be \
                 appended to it without guessing what it holds"
            ),
        }
    }
}

/// The stored list, or nothing when the job holds none. `None` when the
/// key holds something that is not a list of objects.
pub fn stored(metadata: &Value) -> Option<Vec<Value>> {
    match metadata.get(FLAGS_KEY) {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(entries)) if entries.iter().all(Value::is_object) => {
            Some(entries.clone())
        }
        Some(_) => None,
    }
}

/// A flag is open until an answer clears it (car 3 writes `cleared_at`).
pub fn is_open(flag: &Value) -> bool {
    flag.get("cleared_at").is_none_or(Value::is_null)
}

/// The open flags a job holds, in the order they were raised. A key
/// that is not a list holds none this reader can name.
pub fn open(metadata: &Value) -> Vec<Value> {
    stored(metadata)
        .unwrap_or_default()
        .into_iter()
        .filter(is_open)
        .collect()
}

/// Who raises a flag, when, and where the job stood.
pub struct Raise<'a> {
    pub id: &'a str,
    pub by: &'a str,
    pub at: &'a str,
    /// The station the job's live step was queued at (`metadata.at`),
    /// when it had one (D3 walks up from here in car 2).
    pub station: Option<&'a str>,
}

fn required<'a>(
    field: &'static str,
    text: Option<&'a str>,
    limit: usize,
) -> Result<&'a str, Refusal> {
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    let text = text.ok_or(Refusal::Missing(field))?;
    if text.len() > limit {
        return Err(Refusal::TooLong {
            field,
            limit,
            len: text.len(),
        });
    }
    Ok(text)
}

/// The entry a request raises on a job whose metadata is `metadata`,
/// or why it is refused. Nothing is written here.
pub fn raised(metadata: &Value, req: &FlagRequest, who: &Raise<'_>) -> Result<Value, Refusal> {
    let question = required("question", req.question.as_deref(), MAX_QUESTION_BYTES)?;
    let context_md = required("context_md", req.context_md.as_deref(), MAX_CONTEXT_BYTES)?;
    let proposal = required("proposal", req.proposal.as_deref(), MAX_PROPOSAL_BYTES)?;
    let why = match req.why.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        Some(why) if why.len() > MAX_WHY_BYTES => {
            return Err(Refusal::TooLong {
                field: "why",
                limit: MAX_WHY_BYTES,
                len: why.len(),
            });
        }
        Some(why) => Value::String(why.to_string()),
        None => Value::Null,
    };
    let entries = stored(metadata).ok_or(Refusal::Unreadable)?;
    if entries.len() >= MAX_ENTRIES {
        return Err(Refusal::ListFull {
            entries: entries.len(),
        });
    }
    let open = entries.iter().filter(|f| is_open(f)).count();
    if open >= MAX_OPEN {
        return Err(Refusal::TooManyOpen { open });
    }
    Ok(json!({
        "id": who.id,
        "question": question,
        "context_md": context_md,
        "proposal": proposal,
        "why": why,
        "flagged_by": who.by,
        "at": who.at,
        "station": who.station,
    }))
}

/// The metadata patch that appends `entry` to the stored list: the one
/// key, so a merge touches nothing else on the job.
pub fn append_patch(metadata: &Value, entry: Value) -> Result<Map<String, Value>, Refusal> {
    let mut entries = stored(metadata).ok_or(Refusal::Unreadable)?;
    entries.push(entry);
    let mut patch = Map::new();
    patch.insert(FLAGS_KEY.to_string(), Value::Array(entries));
    Ok(patch)
}

/// The shape an answer leaves a flag in (car 3 writes it through the
/// person's own sign-in, D6): the flag as raised, plus who cleared it,
/// when, and the answer. [`is_open`] reads it as closed.
pub fn cleared(flag: &Value, by: &str, at: &str, answer: &Value) -> Value {
    let mut out = flag.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("cleared_by".into(), Value::String(by.to_string()));
        obj.insert("cleared_at".into(), Value::String(at.to_string()));
        obj.insert("answer".into(), answer.clone());
    }
    out
}

/// The prefix of every decision an answer records (D6). The rest of the
/// key is the answer's time and the person: `decision_<at>_<person>`.
pub const DECISION_PREFIX: &str = "decision_";

/// The byte limit on an answer's text (a choice or a reply), the same as
/// the proposal it answers.
pub const MAX_ANSWER_BYTES: usize = MAX_PROPOSAL_BYTES;

/// The one sentence every refusal of a non-person answer carries.
pub const ANSWER_RULE: &str = "a flag is answered only through the person's own sign-in: \
     an agent, an automation or the pod door is refused, because answering as a person is \
     the person's act (design 59728673 D6; BOSS §Doors, the forged actor)";

/// What the metadata PATCH and a job create answer a body naming a
/// decision key.
pub const DECISION_PATCH_REFUSAL: &str = "a `decision_` key records a person's answer to a \
     flag: it is written only by the answer door, POST /api/jobs/{id}/flags/{flag}/answer, \
     which a person signs as themselves (design 59728673 D6). A metadata write could record \
     a decision nobody made";

/// Is `key` a decision an answer recorded?
pub fn is_decision_key(key: &str) -> bool {
    key.starts_with(DECISION_PREFIX)
}

/// The job PUT's carry-forward of the decisions (the shape of the
/// `corrections::carry_forward_key` the reserved keys use, over a
/// prefix): every stored decision survives, and none the body adds or
/// rewrites is kept.
pub fn keep_stored_decisions(next: &mut Value, stored: &Value) {
    let Some(next) = next.as_object_mut() else {
        return;
    };
    next.retain(|k, _| !is_decision_key(k));
    if let Some(stored) = stored.as_object() {
        for (k, v) in stored.iter().filter(|(k, _)| is_decision_key(k)) {
            next.insert(k.clone(), v.clone());
        }
    }
}

/// `decision_<at>_<person>`, `at` to the second in UTC
/// (`20261213T200000Z`), so the key sorts by time and names who decided.
pub fn decision_key(at: chrono::DateTime<chrono::Utc>, person: &str) -> String {
    format!("{DECISION_PREFIX}{}_{person}", at.format("%Y%m%dT%H%M%SZ"))
}

/// The three answers D6 names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerKind {
    /// The proposal, as written, is the decision.
    Approve,
    /// Another choice, in the person's words, is the decision.
    Choose,
    /// A reply, which decides nothing; the flagger reads it and acts.
    Reply,
}

impl AnswerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AnswerKind::Approve => "approve",
            AnswerKind::Choose => "choose",
            AnswerKind::Reply => "reply",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        match word {
            "approve" => Some(AnswerKind::Approve),
            "choose" => Some(AnswerKind::Choose),
            "reply" => Some(AnswerKind::Reply),
            _ => None,
        }
    }
}

/// What the person sends. Optional in the wire shape so a missing key is
/// refused by name.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerRequest {
    pub kind: Option<String>,
    pub text: Option<String>,
}

/// Why an answer was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum AnswerRefusal {
    /// No `kind`.
    MissingKind,
    /// A `kind` that is not one of the three.
    UnknownKind(String),
    /// A choice or a reply with no text.
    MissingText(AnswerKind),
    /// Text beside an approval, which takes the proposal as written.
    TextOnApprove,
    /// The text is over [`MAX_ANSWER_BYTES`].
    TooLong { len: usize },
    /// The job holds no flag with this id.
    NoSuchFlag,
    /// The flag was answered already.
    AlreadyCleared { by: Value, at: Value },
    /// The stored list is not a list of flags.
    Unreadable,
    /// The job already carries this decision key (two answers by one
    /// person in one second).
    KeyTaken(String),
}

impl AnswerRefusal {
    pub fn status(&self) -> u16 {
        match self {
            AnswerRefusal::MissingKind
            | AnswerRefusal::UnknownKind(_)
            | AnswerRefusal::MissingText(_)
            | AnswerRefusal::TextOnApprove
            | AnswerRefusal::TooLong { .. } => 422,
            AnswerRefusal::NoSuchFlag => 404,
            AnswerRefusal::AlreadyCleared { .. }
            | AnswerRefusal::Unreadable
            | AnswerRefusal::KeyTaken(_) => 409,
        }
    }

    pub fn body(&self) -> Value {
        let error = match self {
            AnswerRefusal::MissingKind => "an answer names its `kind`: approve (the proposal \
                 as written), choose (another, with text) or reply (with text)"
                .to_string(),
            AnswerRefusal::UnknownKind(word) => {
                format!("`{word}` is not an answer: the kind is approve, choose or reply")
            }
            AnswerRefusal::MissingText(kind) => format!(
                "a `{}` answer carries its `text`: the choice or the reply in your words",
                kind.as_str()
            ),
            AnswerRefusal::TextOnApprove => "an approval takes the proposal as written and \
                 carries no text: to decide something else, choose (kind choose, with text); \
                 to say something, reply"
                .to_string(),
            AnswerRefusal::TooLong { len } => format!(
                "the answer's `text` is {len} bytes and holds at most {MAX_ANSWER_BYTES}: say \
                 it shorter"
            ),
            AnswerRefusal::NoSuchFlag => "this job holds no flag with that id".to_string(),
            AnswerRefusal::AlreadyCleared { .. } => {
                "this flag was answered already: a flag is answered once, and its answer \
                 stays on the job"
                    .to_string()
            }
            AnswerRefusal::Unreadable => format!(
                "this job's `{FLAGS_KEY}` is not a list of flags, so no flag on it can be \
                 answered without guessing what it holds"
            ),
            AnswerRefusal::KeyTaken(key) => {
                format!("the job already records `{key}`: send the answer again")
            }
        };
        let mut body = json!({ "error": error });
        if let AnswerRefusal::AlreadyCleared { by, at } = self {
            body["cleared_by"] = by.clone();
            body["cleared_at"] = at.clone();
        }
        body
    }
}

/// The answer judged: the metadata patch to merge (the flags list with
/// this flag cleared, and the decision key), the decision recorded, and
/// its key. Nothing is written here.
#[derive(Debug, Clone)]
pub struct Answered {
    pub patch: Map<String, Value>,
    pub key: String,
    pub decision: Value,
    pub flag: Value,
}

/// Judge `req`, an answer by `person` at `at` to flag `flag_id` on a job
/// whose metadata is `metadata`. The person rule is the door's to ask
/// first; this judges the body and the job.
pub fn answered(
    metadata: &Value,
    flag_id: &str,
    req: &AnswerRequest,
    person: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<Answered, AnswerRefusal> {
    let word = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or(AnswerRefusal::MissingKind)?;
    let kind = AnswerKind::parse(word).ok_or_else(|| AnswerRefusal::UnknownKind(word.into()))?;
    let text = req.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
    match (kind, text) {
        (AnswerKind::Approve, Some(_)) => return Err(AnswerRefusal::TextOnApprove),
        (AnswerKind::Choose | AnswerKind::Reply, None) => {
            return Err(AnswerRefusal::MissingText(kind));
        }
        (_, Some(t)) if t.len() > MAX_ANSWER_BYTES => {
            return Err(AnswerRefusal::TooLong { len: t.len() });
        }
        _ => {}
    }
    let mut entries = stored(metadata).ok_or(AnswerRefusal::Unreadable)?;
    let slot = entries
        .iter()
        .position(|f| f.get("id").and_then(Value::as_str) == Some(flag_id))
        .ok_or(AnswerRefusal::NoSuchFlag)?;
    let flag = entries[slot].clone();
    if !is_open(&flag) {
        return Err(AnswerRefusal::AlreadyCleared {
            by: flag.get("cleared_by").cloned().unwrap_or(Value::Null),
            at: flag.get("cleared_at").cloned().unwrap_or(Value::Null),
        });
    }
    let key = decision_key(at, person);
    if metadata.get(&key).is_some() {
        return Err(AnswerRefusal::KeyTaken(key));
    }
    let at_text = at.to_rfc3339();
    let chosen = match kind {
        AnswerKind::Approve => flag.get("proposal").cloned().unwrap_or(Value::Null),
        AnswerKind::Choose => Value::String(text.unwrap_or_default().to_string()),
        AnswerKind::Reply => Value::Null,
    };
    let decision = json!({
        "flag_id": flag_id,
        "kind": kind.as_str(),
        "chosen": chosen,
        "text": text,
        "question": flag.get("question"),
        "proposal": flag.get("proposal"),
        "flagged_by": flag.get("flagged_by"),
        "flagged_at": flag.get("at"),
        "by": person,
        "at": at_text,
    });
    let cleared_flag = cleared(
        &flag,
        person,
        &at_text,
        &json!({ "kind": kind.as_str(), "text": text, "decision_key": key }),
    );
    entries[slot] = cleared_flag.clone();
    let mut patch = Map::new();
    patch.insert(FLAGS_KEY.to_string(), Value::Array(entries));
    patch.insert(key.clone(), decision.clone());
    Ok(Answered {
        patch,
        key,
        decision,
        flag: cleared_flag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(question: &str, context_md: &str, proposal: &str) -> FlagRequest {
        FlagRequest {
            question: Some(question.into()),
            context_md: Some(context_md.into()),
            proposal: Some(proposal.into()),
            why: Some("the step cannot decide it".into()),
        }
    }

    fn who<'a>(id: &'a str) -> Raise<'a> {
        Raise {
            id,
            by: "agent-claude",
            at: "2026-12-08T03:40:00+00:00",
            station: Some("build"),
        }
    }

    // D1: a flag is durable state carrying every field the design names.
    #[test]
    fn a_raised_flag_carries_every_field_the_design_names() {
        let entry = raised(&json!({}), &ask("Q?", "ctx", "do X"), &who("f1")).unwrap();
        for key in [
            "id",
            "question",
            "context_md",
            "proposal",
            "why",
            "flagged_by",
            "at",
            "station",
        ] {
            assert!(entry.get(key).is_some(), "missing {key}: {entry}");
        }
        assert_eq!(entry["flagged_by"], "agent-claude");
        assert_eq!(entry["station"], "build");
        assert!(is_open(&entry), "a raised flag is open");
    }

    // D1: the patch appends to the list and names only that one key.
    #[test]
    fn the_patch_appends_and_keeps_every_earlier_flag() {
        let first = raised(&json!({}), &ask("Q1?", "c", "p"), &who("f1")).unwrap();
        let md = json!({ "description": "x", FLAGS_KEY: [first.clone()] });
        let second = raised(&md, &ask("Q2?", "c", "p"), &who("f2")).unwrap();
        let patch = append_patch(&md, second.clone()).unwrap();
        assert_eq!(patch.len(), 1, "the merge touches only the flags key");
        assert_eq!(patch[FLAGS_KEY], json!([first, second]));
    }

    // D2: each of question, context_md and proposal is refused by name
    // when absent or blank.
    #[test]
    fn a_flag_without_question_context_or_proposal_is_refused_by_name() {
        for (req, field) in [
            (
                FlagRequest {
                    question: None,
                    ..ask("q", "c", "p")
                },
                "question",
            ),
            (
                FlagRequest {
                    context_md: Some("  ".into()),
                    ..ask("q", "c", "p")
                },
                "context_md",
            ),
            (
                FlagRequest {
                    proposal: None,
                    ..ask("q", "c", "p")
                },
                "proposal",
            ),
        ] {
            let refusal = raised(&json!({}), &req, &who("f")).unwrap_err();
            assert_eq!(refusal, Refusal::Missing(field));
            assert!(!refusal.is_conflict(), "a body fault is a 422");
            assert!(refusal.message().contains(field));
        }
    }

    #[test]
    fn why_is_optional_and_stored_as_null_when_absent() {
        let req = FlagRequest {
            why: None,
            ..ask("q", "c", "p")
        };
        assert_eq!(
            raised(&json!({}), &req, &who("f")).unwrap()["why"],
            Value::Null
        );
    }

    #[test]
    fn an_over_long_text_is_refused_not_truncated() {
        let req = ask(&"q".repeat(MAX_QUESTION_BYTES + 1), "c", "p");
        assert_eq!(
            raised(&json!({}), &req, &who("f")).unwrap_err(),
            Refusal::TooLong {
                field: "question",
                limit: MAX_QUESTION_BYTES,
                len: MAX_QUESTION_BYTES + 1
            }
        );
    }

    #[test]
    fn the_open_flags_and_the_whole_list_are_bounded() {
        let open_flags: Vec<Value> = (0..MAX_OPEN)
            .map(|i| raised(&json!({}), &ask("q", "c", "p"), &who(&i.to_string())).unwrap())
            .collect();
        let refusal = raised(
            &json!({ FLAGS_KEY: open_flags }),
            &ask("q", "c", "p"),
            &who("x"),
        )
        .unwrap_err();
        assert_eq!(refusal, Refusal::TooManyOpen { open: MAX_OPEN });
        assert!(refusal.is_conflict());

        let closed = cleared(
            &raised(&json!({}), &ask("q", "c", "p"), &who("c")).unwrap(),
            "emp-david",
            "2026-12-08T04:00:00+00:00",
            &json!({"kind": "approve"}),
        );
        let full: Vec<Value> = std::iter::repeat_n(closed, MAX_ENTRIES).collect();
        assert_eq!(
            raised(&json!({ FLAGS_KEY: full }), &ask("q", "c", "p"), &who("x")).unwrap_err(),
            Refusal::ListFull {
                entries: MAX_ENTRIES
            }
        );
    }

    #[test]
    fn a_cleared_flag_is_not_open_and_keeps_what_was_raised() {
        let flag = raised(&json!({}), &ask("q", "c", "p"), &who("f")).unwrap();
        let done = cleared(
            &flag,
            "emp-david",
            "2026-12-08T04:00:00+00:00",
            &json!({"kind": "approve"}),
        );
        assert!(!is_open(&done));
        assert_eq!(done["question"], "q");
        assert_eq!(
            open(&json!({ FLAGS_KEY: [flag.clone(), done] })),
            vec![flag]
        );
    }

    fn answer(kind: &str, text: Option<&str>) -> AnswerRequest {
        AnswerRequest {
            kind: Some(kind.into()),
            text: text.map(str::to_string),
        }
    }

    fn noon() -> chrono::DateTime<chrono::Utc> {
        "2026-12-13T12:00:05Z".parse().unwrap()
    }

    // D6: the key is decision_<at>_<person>, at to the second in UTC.
    #[test]
    fn the_decision_key_names_the_time_and_the_person() {
        assert_eq!(
            decision_key(noon(), "emp-david"),
            "decision_20261213T120005Z_emp-david"
        );
        assert!(is_decision_key("decision_20261213T120005Z_emp-david"));
        assert!(!is_decision_key("decided_2026-12-08_59728673"));
    }

    // D6: one merge carries both the cleared flag and the decision, and
    // touches no other key; every other flag is kept as it was.
    #[test]
    fn an_answer_clears_only_its_flag_and_records_one_decision() {
        let one = raised(&json!({}), &ask("Q1?", "c", "do X"), &who("f1")).unwrap();
        let two = raised(&json!({}), &ask("Q2?", "c", "do Y"), &who("f2")).unwrap();
        let md = json!({ "description": "x", FLAGS_KEY: [one.clone(), two.clone()] });
        let done = answered(&md, "f1", &answer("approve", None), "emp-david", noon()).unwrap();
        assert_eq!(done.patch.len(), 2, "the flags list and the decision key");
        assert_eq!(done.key, "decision_20261213T120005Z_emp-david");
        assert_eq!(done.decision["chosen"], "do X");
        let list = done.patch[FLAGS_KEY].as_array().unwrap();
        assert!(!is_open(&list[0]));
        assert_eq!(list[0]["answer"]["decision_key"], done.key.as_str());
        assert_eq!(list[1], two, "the other flag is untouched");
    }

    #[test]
    fn a_reply_chooses_nothing_and_a_choice_is_the_persons_text() {
        let flag = raised(&json!({}), &ask("Q?", "c", "do X"), &who("f")).unwrap();
        let md = json!({ FLAGS_KEY: [flag] });
        let reply = answered(&md, "f", &answer("reply", Some("why?")), "emp-d", noon()).unwrap();
        assert_eq!(reply.decision["chosen"], Value::Null);
        assert_eq!(reply.decision["text"], "why?");
        let choice = answered(&md, "f", &answer("choose", Some("do Z")), "emp-d", noon()).unwrap();
        assert_eq!(choice.decision["chosen"], "do Z");
    }

    #[test]
    fn a_malformed_answer_is_refused_before_the_job_is_read() {
        let md = json!({ FLAGS_KEY: "not a list" });
        for (req, refusal) in [
            (AnswerRequest::default(), AnswerRefusal::MissingKind),
            (
                answer("veto", None),
                AnswerRefusal::UnknownKind("veto".into()),
            ),
            (
                answer("choose", Some(" ")),
                AnswerRefusal::MissingText(AnswerKind::Choose),
            ),
            (answer("approve", Some("x")), AnswerRefusal::TextOnApprove),
            (
                answer("reply", Some(&"r".repeat(MAX_ANSWER_BYTES + 1))),
                AnswerRefusal::TooLong {
                    len: MAX_ANSWER_BYTES + 1,
                },
            ),
        ] {
            let got = answered(&md, "f", &req, "emp-d", noon()).unwrap_err();
            assert_eq!(got, refusal);
            assert_eq!(got.status(), 422);
        }
        assert_eq!(
            answered(&md, "f", &answer("approve", None), "emp-d", noon()).unwrap_err(),
            AnswerRefusal::Unreadable
        );
    }

    #[test]
    fn a_flag_is_answered_once_and_a_taken_key_is_not_overwritten() {
        let flag = raised(&json!({}), &ask("Q?", "c", "p"), &who("f")).unwrap();
        let done = cleared(&flag, "emp-d", "t", &json!({"kind": "approve"}));
        let got = answered(
            &json!({ FLAGS_KEY: [done] }),
            "f",
            &answer("approve", None),
            "emp-d",
            noon(),
        )
        .unwrap_err();
        assert_eq!(got.status(), 409);
        assert_eq!(got.body()["cleared_by"], "emp-d");

        let key = decision_key(noon(), "emp-d");
        let mut md = json!({ FLAGS_KEY: [flag] });
        md[key.as_str()] = json!({});
        assert_eq!(
            answered(&md, "f", &answer("approve", None), "emp-d", noon()).unwrap_err(),
            AnswerRefusal::KeyTaken(key)
        );
        assert_eq!(
            answered(&md, "nope", &answer("approve", None), "emp-d", noon()).unwrap_err(),
            AnswerRefusal::NoSuchFlag
        );
    }

    #[test]
    fn the_put_keeps_the_stored_decisions_over_its_body() {
        let stored = json!({ "decision_a_emp-d": 1, "description": "old" });
        let mut next = json!({ "decision_b_emp-d": 2, "description": "new" });
        keep_stored_decisions(&mut next, &stored);
        assert_eq!(next, json!({ "decision_a_emp-d": 1, "description": "new" }));
    }

    #[test]
    fn a_key_that_is_not_a_list_of_flags_is_refused_not_overwritten() {
        let md = json!({ FLAGS_KEY: "yes" });
        assert_eq!(
            raised(&md, &ask("q", "c", "p"), &who("f")).unwrap_err(),
            Refusal::Unreadable
        );
        assert!(open(&md).is_empty());
    }
}
