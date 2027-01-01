//! Structured findings on a CHANGES review (design eaf3be6a D1–D2).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub const KEY: &str = "findings_items";
pub const CLASSES_KEY: &str = "findings_classes";
/// What each class code means, as the review study counted them (backlog
/// e74b9161, `finding_classes`). Rule 21 of the builder's document numbers
/// its own classes, and no number there is a letter here.
pub const CLASS_MEANINGS: &str = "A interrupted between two writes, or two at once; \
     B a failed or partial read taken as a fact; C does not assemble with main or its base; \
     D departs from the decision or finish line; E a sentence a person reads is false or \
     missing; F the test or proof does not hold the claim; G a second reader or door judges \
     the same fact otherwise; H authority or evidence the caller can write; I an older reader, \
     a rollback or the rollout order; J no bound on size, memory, time or room; K a wrong \
     answer for one input; U not readable from the claim";
pub const PRIOR_KEY: &str = "findings_prior";
/// Marks a record written since a RELEASE must answer (#2265, 2026-12-10).
/// It says whether a record's ANSWERS count, never whether its findings
/// do: a CHANGES recorded between the structured findings (#2228) and the
/// marker holds the same [`KEY`] items, and the door that passed it over
/// refused the answer its own brief asked for (backlog 66646900). See
/// [`is_structured`].
pub const PROTOCOL_KEY: &str = "findings_protocol";
pub const PROTOCOL: &str = "carry-blockers-v1";
const MAX_PRIOR_BYTES: usize = 24 * 1024;
const MAX_ITEMS: usize = 30;
pub const MAX_TEXT_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub id: String,
    pub severity: Severity,
    /// Filing input only. Older readers require the field set of `findings_items`.
    #[serde(skip_serializing)]
    pub class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub claim: String,
    pub reproduce: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Blocking,
    Advisory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindingFile {
    #[serde(default)]
    finding: Vec<toml::Table>,
    #[serde(default)]
    prior: Vec<toml::Table>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorFinding {
    pub review_run: uuid::Uuid,
    pub id: String,
    pub status: PriorStatus,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PriorStatus {
    Resolved,
    Open,
}

/// Does a recorded review take part in the finding history? Its marker or
/// its items say so.
///
/// David decided that a RELEASE answers every earlier blocking finding,
/// from any review of the car, and that reviews already recorded are
/// unaffected (07bee75d Q5, 2026-11-30). The design gives the reason for
/// the second half: they "carry no items, so they have nothing to answer"
/// (eaf3be6a D3). That is true of prose, and prose stays out. It stopped
/// being true of the records the two cars' gap left, which carry items.
pub(crate) fn is_structured(review: &serde_json::Value) -> bool {
    review.get(PROTOCOL_KEY).is_some() || review.get(KEY).is_some()
}

/// The findings a RELEASE of a car answers, as the release door counts
/// them: the one reading the door, the review history and the re-review
/// brief share.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applicable {
    pub blockers: Vec<Blocker>,
    pub left_out: Vec<LeftOut>,
}

/// One blocking finding of the car's history. An answer may name any of
/// them; a RELEASE answers each one still `open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub review_run: uuid::Uuid,
    pub id: String,
    pub status: PriorStatus,
    pub claim: String,
}

/// A recorded review that gives the door nothing to answer, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub review_run: uuid::Uuid,
    pub why: String,
}

pub fn parse(source: &str) -> Result<Vec<Finding>> {
    let (items, prior) = parse_review(source)?;
    ensure!(prior.is_empty(), "expected only [[finding]] tables");
    validate(&items)?;
    Ok(items)
}

pub fn parse_review(source: &str) -> Result<(Vec<Finding>, Vec<PriorFinding>)> {
    let document: FindingFile = toml::from_str(source)?;
    check_count(document.finding.len())?;
    let items = document
        .finding
        .into_iter()
        .enumerate()
        .map(|(index, table)| {
            let label = match table.get("id").and_then(toml::Value::as_str) {
                Some(id) => format!("finding {} ({id:?})", index + 1),
                None => format!("finding {}", index + 1),
            };
            toml::Value::Table(table).try_into().with_context(|| label)
        })
        .collect::<Result<Vec<Finding>>>()?;
    let prior = document
        .prior
        .into_iter()
        .map(|table| {
            let label = format!(
                "prior finding {} from review run {}",
                table
                    .get("id")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("<missing id>"),
                table
                    .get("review_run")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("<missing run>")
            );
            toml::Value::Table(table).try_into().with_context(|| label)
        })
        .collect::<Result<Vec<PriorFinding>>>()?;
    validate_prior(&prior)?;
    Ok((items, prior))
}

fn check_count(count: usize) -> Result<()> {
    ensure!(
        count <= MAX_ITEMS,
        "found {count} findings, maximum is {MAX_ITEMS}"
    );
    Ok(())
}

pub fn validate(items: &[Finding]) -> Result<()> {
    check_count(items.len())?;
    let mut ids = HashSet::new();
    for item in items {
        let id = item.id.as_str();
        check_id(id)?;
        ensure!(ids.insert(id), "finding {id}: duplicate id");
        if let Some(class) = &item.class {
            // Codes from the measured review corpus on e74b9161. U means unclassified.
            ensure!(
                matches!(class.as_bytes(), [b'A'..=b'K' | b'U']),
                "finding {id}: class must be A–K or U. {CLASS_MEANINGS}."
            );
        }
        let check =
            |field, value| check_text(field, value).with_context(|| format!("finding {id}"));
        check("claim", &item.claim)?;
        check("reproduce", &item.reproduce)?;
        if let Some(fix) = &item.fix {
            check("fix", fix)?;
        }
        if let Some(file) = &item.file {
            check("file", file)?;
            let drive_prefix = file.as_bytes().get(1) == Some(&b':');
            ensure!(
                !drive_prefix
                    && !file.contains('\\')
                    && !file.chars().any(char::is_control)
                    && file.split('/').all(|part| !matches!(part, "" | "." | "..")),
                "finding {id}: file must be a repository-relative path"
            );
        }
        if let Some(line) = item.line {
            ensure!(item.file.is_some(), "finding {id}: line requires file");
            ensure!(line > 0, "finding {id}: line must be positive");
        }
    }
    ensure!(
        items.iter().any(|item| item.severity == Severity::Blocking),
        "CHANGES requires at least one blocking finding"
    );
    Ok(())
}

fn check_id(id: &str) -> Result<()> {
    check_text("id", id).context("finding id")?;
    ensure!(
        id.strip_prefix('F').is_some_and(|number| !number.is_empty()
            && !number.starts_with('0')
            && number.bytes().all(|digit| digit.is_ascii_digit())),
        "finding {id:?}: id must have the form F1, F2, …"
    );
    Ok(())
}

fn validate_prior(prior: &[PriorFinding]) -> Result<()> {
    let mut keys = HashSet::new();
    for item in prior {
        let label = || format!("finding {} from review run {}", item.id, item.review_run);
        check_id(&item.id).with_context(label)?;
        check_text("note", &item.note).with_context(label)?;
        ensure!(
            keys.insert((item.review_run, &item.id)),
            "{}: duplicate answer",
            label()
        );
    }
    ensure!(
        serde_json::to_vec(prior)?.len() <= MAX_PRIOR_BYTES,
        "prior finding answers exceed {MAX_PRIOR_BYTES} bytes; keep reasons concise and reference evidence by path and hash"
    );
    Ok(())
}

fn recorded_prior(review: &serde_json::Value) -> Result<Vec<PriorFinding>> {
    let Some(prior) = review.get(PRIOR_KEY) else {
        return Ok(Vec::new());
    };
    let prior = prior
        .as_array()
        .context("prior finding answers are not an array")?;
    let answers = prior
        .iter()
        .map(|value| {
            serde_json::from_value(value.clone()).with_context(|| {
                format!(
                    "finding {} from review run {}",
                    value["id"].as_str().unwrap_or("<missing id>"),
                    value["review_run"].as_str().unwrap_or("<missing run>")
                )
            })
        })
        .collect::<Result<Vec<PriorFinding>>>()?;
    validate_prior(&answers)?;
    Ok(answers)
}

pub(crate) type When = chrono::DateTime<chrono::Utc>;

pub(crate) fn judgment_at(review: &serde_json::Value) -> Result<When> {
    review["at"]
        .as_str()
        .and_then(|at| at.parse().ok())
        .context("the structured review has no readable judgment time")
}

/// The one finding an unreadable structured record stands as
/// ([`Blockers::unreadable`]). An answer names it as any other: review
/// run plus `F1`.
pub(crate) const UNREADABLE_ID: &str = "F1";
/// How much of the reason a record could not be read rides the refusal.
/// The reason can quote hand-filed text, so it is cut, not trusted.
const UNREADABLE_WHY_CHARS: usize = 300;

/// Every blocking finding of a car's review history, keyed review run +
/// finding id, with when it was recorded and whether it is still open.
///
/// AN ANSWER IS ABOUT THE FINDING, NOT THE HEAD (review eb532274 F4, a
/// conscious choice). A resolved answer an independent reviewer records at
/// head H1 discharges the blocker for every later head, including one that
/// reverts the repair. The design asks the reviewer to resolve each
/// finding (eaf3be6a), and the reviewer who records the RELEASE answers
/// for the whole diff at the head it releases, which is where a revert is
/// caught. Binding every answer to a head would make each new commit
/// re-open every finding the car ever had.
#[derive(Default)]
pub(crate) struct Blockers {
    findings: BTreeMap<(uuid::Uuid, String), Known>,
    /// Why each run's record could not be read, for the refusal.
    unreadable: BTreeMap<uuid::Uuid, String>,
    /// Why each recorded review that is not structured is not read.
    left_out: BTreeMap<uuid::Uuid, &'static str>,
}

struct Known {
    opened: When,
    open: bool,
    claim: String,
}

impl Blockers {
    /// A recorded review with no item and no marker gives the door nothing
    /// to answer. It is named with its reason, never dropped in silence.
    pub(crate) fn leave_out(&mut self, run: uuid::Uuid, review: &serde_json::Value) {
        let why = if review["verdict"] == crate::car_release::RELEASE {
            "a RELEASE recorded before findings were answered by id: its prose closes no finding"
        } else {
            "recorded in prose before findings were structured: it has no finding id to answer, \
             and reviews already recorded are unaffected (07bee75d Q5)"
        };
        self.left_out.insert(run, why);
    }

    pub(crate) fn applicable(&self) -> Applicable {
        Applicable {
            blockers: self
                .findings
                .iter()
                .map(|((run, id), known)| Blocker {
                    review_run: *run,
                    id: id.clone(),
                    status: if known.open {
                        PriorStatus::Open
                    } else {
                        PriorStatus::Resolved
                    },
                    claim: known.claim.clone(),
                })
                .collect(),
            left_out: self
                .left_out
                .iter()
                .map(|(run, why)| LeftOut {
                    review_run: *run,
                    why: (*why).to_string(),
                })
                .collect(),
        }
    }

    /// Read one historical record, then apply it. Every check runs before
    /// the first change. A record whose own findings cannot be read leaves
    /// the set as it was, and the caller judges it whole
    /// ([`Self::unreadable`]).
    ///
    /// ITS ANSWERS FAILING DOES NOT UNMAKE ITS FINDINGS (review ae3bd1e8
    /// F2). An answer set that does not check credits NONE of its answers,
    /// which fails closed, and the record's own blocking findings are still
    /// inserted. Failing the whole record on its answers collapsed it into
    /// the one blocker F1 of its run: when a re-record moved the run an
    /// answer named to a later time, a RELEASE answering F1 discharged
    /// F2..Fn without naming them.
    ///
    /// `at` is when the record judged, which its answers are checked
    /// against; `opened` is when its own blockers open. They are the same
    /// server time for a record with an immutable original. A record with
    /// none has only its filer's `at`, and its blockers open at the start
    /// of time, so no filer can date one after every answer (review
    /// bb8b447d F2).
    pub(crate) fn apply(
        &mut self,
        run: uuid::Uuid,
        review: &serde_json::Value,
        at: When,
        opened: When,
        credit_answers: bool,
    ) -> Result<()> {
        let answers = self.checked_answers(review, at).unwrap_or_default();
        let items = match review.get(KEY) {
            None => Vec::new(),
            Some(items) => {
                ensure!(
                    review["verdict"] == "changes",
                    "only CHANGES can record new findings"
                );
                let items: Vec<Finding> = serde_json::from_value(items.clone())?;
                validate(&items)?;
                items
            }
        };
        // A historical RELEASE that did not answer everything cannot
        // discharge part of the review obligation. CHANGES may do so.
        if review["verdict"] == crate::car_release::RELEASE && self.unanswered(&answers).is_some() {
            return Ok(());
        }
        for item in answers.into_iter().filter(|_| credit_answers) {
            if let Some(known) = self.findings.get_mut(&(item.review_run, item.id)) {
                known.open = item.status == PriorStatus::Open;
            }
        }
        for item in items
            .into_iter()
            .filter(|item| item.severity == Severity::Blocking)
        {
            self.findings.insert(
                (run, item.id),
                Known {
                    opened,
                    open: true,
                    claim: item.claim,
                },
            );
        }
        Ok(())
    }

    /// A member run whose record claims the findings protocol but cannot
    /// be read as it stands as ONE open blocking finding, [`UNREADABLE_ID`]
    /// of that run (review eb532274 F1). Refusing the judgment on it
    /// wedged the car for good, since no door takes a run out of a car's
    /// history, and anyone who may file an agent-run could do that to any
    /// car. Skipping it would drop whatever it was meant to carry, which
    /// is a silence. As a blocker it fails closed and stays answerable:
    /// an independent reviewer reads the run and records an answer with
    /// its reason, as for any finding.
    pub(crate) fn unreadable(&mut self, run: uuid::Uuid, at: When, why: &anyhow::Error) {
        let why: String = format!("{why:#}")
            .chars()
            .take(UNREADABLE_WHY_CHARS)
            .collect();
        self.findings.insert(
            (run, UNREADABLE_ID.to_string()),
            Known {
                opened: at,
                open: true,
                claim: format!("this review's record could not be read: {why}"),
            },
        );
        self.unreadable.insert(run, why);
    }

    pub(crate) fn judge(&self, review: &serde_json::Value, at: Option<When>) -> Result<()> {
        let answers = match review.get(PRIOR_KEY) {
            None => Vec::new(),
            Some(_) => self.checked_answers(
                review,
                at.context("the review judgment time is unavailable")?,
            )?,
        };
        if review["verdict"] == crate::car_release::RELEASE
            && let Some((run, id)) = self.unanswered(&answers)
        {
            let unread = self
                .unreadable
                .get(run)
                .map(|why| {
                    format!(
                        " (its record could not be read as {PROTOCOL}: {why}; the whole record counts as this one blocking finding)"
                    )
                })
                .unwrap_or_default();
            bail!(
                "blocking finding {id} from review run {run} is unresolved{unread}; record a resolved answer with its reason"
            );
        }
        Ok(())
    }

    fn checked_answers(&self, review: &serde_json::Value, at: When) -> Result<Vec<PriorFinding>> {
        let answers = recorded_prior(review)?;
        for item in &answers {
            ensure!(
                self.findings
                    .get(&(item.review_run, item.id.clone()))
                    // Equal instants do not establish an earlier finding.
                    .is_some_and(|known| known.opened < at),
                "finding {} from review run {} is not an earlier blocking finding of this car",
                item.id,
                item.review_run
            );
        }
        Ok(answers)
    }

    fn unanswered(&self, answers: &[PriorFinding]) -> Option<&(uuid::Uuid, String)> {
        let answers: BTreeMap<_, _> = answers
            .iter()
            .map(|item| ((item.review_run, &item.id), item.status))
            .collect();
        self.findings
            .iter()
            .find_map(|(key @ (run, id), known)| match answers.get(&(*run, id)) {
                Some(PriorStatus::Resolved) => None,
                Some(PriorStatus::Open) => Some(key),
                None => known.open.then_some(key),
            })
    }
}

fn check_text(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_TEXT_BYTES {
        bail!("{field} must contain nonblank text of at most {MAX_TEXT_BYTES} UTF-8 bytes");
    }
    Ok(())
}

/// Preserve order within each severity and print blocking work first.
pub fn render(items: &[Finding]) -> String {
    let mut output = String::new();
    for (severity, label) in [
        (Severity::Blocking, "blocking"),
        (Severity::Advisory, "advisory"),
    ] {
        for item in items.iter().filter(|item| item.severity == severity) {
            let _ = write!(output, "{} [{label}] ", item.id);
            if let Some(file) = &item.file {
                output.push_str(file);
                if let Some(line) = item.line {
                    let _ = write!(output, ":{line}");
                }
                output.push_str(" — ");
            }
            let _ = writeln!(output, "{}\n  Reproduce: {}", item.claim, item.reproduce);
            if let Some(fix) = &item.fix {
                let _ = writeln!(output, "  Fix: {fix}");
            }
            output.push('\n');
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKING: &str = "
[[finding]]
id = 'F1'
severity = 'blocking'
claim = 'A write skips validation'
reproduce = 'Read the write path'
";

    #[test]
    fn explicit_changes_needs_a_blocking_item() {
        assert_eq!(parse(BLOCKING).unwrap()[0].severity, Severity::Blocking);
        for source in ["".into(), BLOCKING.replace("'blocking'", "'advisory'")] {
            assert!(
                parse(&source)
                    .unwrap_err()
                    .to_string()
                    .contains("at least one blocking finding")
            );
        }
    }

    #[test]
    fn a_finding_class_is_optional_and_keeps_the_historical_item_shape() {
        let plain = parse(BLOCKING).unwrap();
        let classified = parse(&format!("{BLOCKING}\nclass = 'A'")).unwrap();
        assert_eq!(
            serde_json::to_value(classified).unwrap(),
            serde_json::to_value(plain).unwrap(),
        );

        let error = parse(&format!("{BLOCKING}\nclass = 'Z'"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("finding F1") && error.contains("A–K or U"));
        assert!(error.contains(CLASS_MEANINGS), "{error}");
    }

    /// Every code the check takes is explained, once, and no other is: a
    /// reviewer reads the letters here and nowhere else.
    #[test]
    fn every_class_code_the_check_takes_is_explained() {
        let explained: Vec<&str> = CLASS_MEANINGS
            .split("; ")
            .map(|part| part.split_once(' ').unwrap().0)
            .collect();
        let taken: Vec<String> = ('A'..='Z')
            .map(String::from)
            .filter(|code| parse(&format!("{BLOCKING}\nclass = '{code}'")).is_ok())
            .collect();
        assert_eq!(explained, taken);
    }

    #[test]
    fn malformed_changes_names_the_offending_item() {
        for (source, problem) in [
            (format!("{BLOCKING}\nline = 9"), "line requires file"),
            (
                format!("{BLOCKING}\nfile = '../lib.rs'"),
                "repository-relative",
            ),
            (
                format!("{BLOCKING}\nfile = 'lib.rs'\nline = 0"),
                "line must be positive",
            ),
            (format!("{BLOCKING}{BLOCKING}"), "duplicate id"),
            (format!("{BLOCKING}\nunrecognized = 'bad'"), "unknown field"),
            (
                format!("{BLOCKING}\nfix = '{}'", "é".repeat(1025)),
                "2048 UTF-8 bytes",
            ),
        ] {
            let error = format!("{:#}", parse(&source).unwrap_err());
            assert!(error.contains("F1") && error.contains(problem), "{error}");
        }
        let error = parse(&BLOCKING.repeat(31)).unwrap_err().to_string();
        assert!(error.contains("maximum is 30"), "{error}");
    }

    /// A blocker opens when `apply` says it opens, not when its record
    /// judged (review bb8b447d F2), and an equal server instant still
    /// proves no earlier finding: an answer must come strictly after.
    #[test]
    fn a_blocker_opens_at_its_opened_time_and_a_tie_is_not_earlier() {
        let run = uuid::Uuid::from_u128(7);
        let at = |s: &str| s.parse::<When>().unwrap();
        let changes = serde_json::json!({"verdict": "changes", KEY: [{
            "id": "F1", "severity": "blocking", "claim": "Fix the write",
            "reproduce": "Read the write path"}]});
        let release = serde_json::json!({"verdict": "release", PRIOR_KEY: [{
            "review_run": run, "id": "F1", "status": "resolved", "note": "Checked"}]});
        let judged = at("2099-01-01T00:00:00Z");
        let server = at("2026-12-01T00:00:00Z");
        for (opened, candidate, answered) in [
            (When::MIN_UTC, server, true),
            (server, server, false),
            (server, at("2026-12-01T00:00:01Z"), true),
        ] {
            let mut blockers = Blockers::default();
            blockers.apply(run, &changes, judged, opened, true).unwrap();
            let judged = blockers.judge(&release, Some(candidate));
            assert_eq!(judged.is_ok(), answered, "{opened} {candidate}: {judged:?}");
            if !answered {
                let why = judged.unwrap_err().to_string();
                assert!(why.contains("not an earlier blocking finding"), "{why}");
            }
        }
    }
}
